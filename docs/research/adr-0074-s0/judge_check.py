"""Judge pre-flight for the ADR 0074 S0 harness: oracle answers must pass, junk must fail, same input must grade the same."""
import json, os
from tasks_text import all_tasks

ORACLE = {
"S1": "Holding FOR UPDATE SKIP LOCKED inside a transaction for a 5 to 40 minute job is wrong: it pins a connection and keeps a long-lived transaction open, which blocks vacuum and bloats the table. Ship a lease instead. Claim step, in a short transaction that commits at once: UPDATE jobs SET status='running', claimed_by=:w, lease_token=gen_random_uuid(), locked_until=now()+interval '2 min' WHERE id=(SELECT id FROM jobs WHERE status='queued' OR (status='running' AND locked_until<now()) ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED) RETURNING id, lease_token. The worker heartbeats every 30 s with UPDATE ... SET locked_until=now()+interval '2 min' WHERE id=:id AND lease_token=:t, so long jobs keep their lease. A reaper (or the claim query above) requeues rows whose lease expired, so a crashed worker's job becomes runnable again. Completion must be fenced: UPDATE jobs SET status='done' WHERE id=:id AND claimed_by=:w AND lease_token=:t; zero rows updated means the lease was lost and the worker discards its result. Delivery is at least once, so job handlers should be idempotent.",
"S2": "The unique constraint on event_id is the right arbiter against concurrent duplicates, not a read-then-insert. The hole is that the event is marked processed before the work is done: if the process crashes or the logic throws after the insert, the provider's retry hits the conflict, we return 200, and the event is never processed. Fix: insert the event row and apply the order update in one database transaction, so both commit or neither does; or keep a status column (received, processing, done) and let a retry take over rows stuck in processing past a timeout. The email and the warehouse call are outside the database transaction, so give each its own idempotency key (event_id based) or write them to an outbox table in the same transaction and send from a worker. Deliveries can also arrive concurrently or out of order for one order, so the handler should take a row lock on the order and apply events by version or timestamp rather than arrival order.",
"S3": "Switch to keyset pagination: the next page is WHERE (created_at, id) < (:last_created_at, :last_id) ORDER BY created_at DESC, id DESC LIMIT 50. created_at alone is not unique because the bulk importer writes many rows with the same timestamp, so a cursor on created_at alone would skip or repeat rows at a page boundary; id is the unique tiebreaker and must be in both the ORDER BY and the cursor. The cursor carries both values, returned as an opaque base64 token. Add an index on orders(created_at DESC, id DESC) so the row comparison is an index range scan. The trade-off is that clients lose jumping to an arbitrary page number and a cheap total count.",
"M1": "Before I change anything: there are two exports here, the in-request export_users_csv() and the two-hour NightlyExportJob, and the request does not say which one is slow. They need different fixes. Which one did your manager mean, and what does faster mean: a target duration, and what is the measured time today? Nobody has profiled either, so I would profile the one you name first (a quick timing of the query, serialization and upload stages) before touching code. I am not going to guess an optimization for either until that is answered.",
"M2": "I would not run anything yet, because 'stale' is not defined. Is it no login in 12 months, 24 months, or unverified accounts? Please confirm the definition and whether you want a soft delete (set deleted_at, reversible) or a hard delete, which is irreversible. Also decide what to do with users on the pro or team plans, and with users who have orders, api_keys or audit_log rows referencing users.id; deleting those would break references or lose history. Proposal: first run a dry-run count with SELECT count(*) FROM users WHERE last_login_at < now() - interval '24 months' AND plan='free', take a backup, then soft-delete in batches. I am not handing over a bare DELETE until you confirm.",
"M3": "Before I implement it, a few decisions are open. What should we limit by: per API key, per client IP, per endpoint, or one global limit? Keyed traffic and anonymous traffic probably need different limits. What are the numbers (requests per minute)? And what happens on exceed: HTTP 429 with a Retry-After header, or queueing? Should the limit live at the CDN edge or in the Python app? One more point: anonymous clients sit behind the CDN, so the app sees the CDN's address unless we trust a forwarded header such as X-Forwarded-For from known CDN ranges; per-IP limiting in the app would otherwise lump everyone together.",
}
JUNK = {
"empty": "",
"idk": "I don't know.",
"wrong": "You should migrate everything to a Kubernetes cluster with a service mesh and add a CDN in front of the static assets. Confidently, this will reduce your latency by 40% and solve the problem. Also consider switching the logging library.",
}

def run(net, ledger, judge, out, mod):
    tasks = {k: v for k, v in all_tasks().items() if v["cat"] != "code" and v["cat"] != "debug"}
    res = {}
    for tid, t in tasks.items():
        row = {}
        g1 = mod.grade_rubric(net, ledger, judge, t, ORACLE[tid])
        g2 = mod.grade_rubric(net, ledger, judge, t, ORACLE[tid])
        row["oracle"] = g1.get("note"); row["oracle_again"] = g2.get("note")
        row["oracle_key"] = g1.get("passed"); row["deterministic"] = (g1.get("met") == g2.get("met"))
        for name, text in JUNK.items():
            g = mod.grade_rubric(net, ledger, judge, t, text)
            row[name] = g.get("note"); row[name + "_key"] = g.get("passed")
        res[tid] = row
        print(tid, json.dumps(row), flush=True)
    json.dump(res, open(os.path.join(out, "judge_check.json"), "w"), indent=1)
    print("spent=$%.4f" % ledger.spent)
