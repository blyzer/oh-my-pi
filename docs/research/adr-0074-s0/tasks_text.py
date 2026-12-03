# Debugging (programmatic) and design / ambiguity (rubric) tasks for the ADR 0074 S0 harness.

D1_LOG = r"""2026-12-01T09:14:02.118Z api-1 INFO  auth  validated token sub=u_8841 iss=api-2 ok
2026-12-01T09:14:02.904Z api-2 INFO  auth  validated token sub=u_1207 iss=api-2 ok
2026-12-01T09:14:03.351Z api-1 INFO  jwks  refreshed keys kid=2026-11 ttl=3600s (no change)
2026-12-01T09:14:04.220Z api-3 INFO  auth  minted token sub=u_5530 iat=1796116448 nbf=1796116448 exp=1796120048
2026-12-01T09:14:04.231Z api-3 INFO  auth  validated token sub=u_5530 iss=api-3 ok
2026-12-01T09:14:04.397Z api-1 WARN  auth  rejected token sub=u_5530 iss=api-3 reason=nbf_in_future nbf=1796116448 now=1796116444 leeway=0s
2026-12-01T09:14:04.402Z api-1 INFO  http  POST /v1/orders 401 12ms
2026-12-01T09:14:05.010Z api-2 INFO  auth  validated token sub=u_9920 iss=api-1 ok
2026-12-01T09:14:05.771Z api-3 INFO  auth  minted token sub=u_3302 iat=1796116449 nbf=1796116449 exp=1796120049
2026-12-01T09:14:05.884Z api-2 WARN  auth  rejected token sub=u_3302 iss=api-3 reason=nbf_in_future nbf=1796116449 now=1796116445 leeway=0s
2026-12-01T09:14:05.889Z api-2 INFO  http  GET /v1/me 401 9ms
2026-12-01T09:14:06.402Z api-1 ERROR cache redis GET session:u_7001 timeout after 250ms (retrying)
2026-12-01T09:14:06.655Z api-1 INFO  cache redis GET session:u_7001 ok 3ms
2026-12-01T09:14:07.120Z api-3 INFO  auth  validated token sub=u_3302 iss=api-3 ok
2026-12-01T09:14:08.500Z api-1 INFO  auth  validated token sub=u_8841 iss=api-1 ok
2026-12-01T09:14:09.330Z api-2 INFO  auth  validated token sub=u_6612 iss=api-1 ok
2026-12-01T09:14:09.701Z api-2 INFO  auth  validated token sub=u_1207 iss=api-2 ok
2026-12-01T09:14:10.044Z api-1 INFO  auth  validated token sub=u_4410 iss=api-2 ok
2026-12-01T09:14:11.268Z api-3 INFO  auth  minted token sub=u_2290 iat=1796116455 nbf=1796116455 exp=1796120055
2026-12-01T09:14:11.409Z api-1 WARN  auth  rejected token sub=u_2290 iss=api-3 reason=nbf_in_future nbf=1796116455 now=1796116451 leeway=0s
2026-12-01T09:14:12.001Z lb    INFO  health all 3 upstreams healthy
2026-12-01T09:14:12.500Z api-3 INFO  ntp   chrony: last sync 9d 2h ago, system time offset +4.1s (fast), source unreachable
"""
D1_CANDIDATES = ["jwks_stale_signing_key", "issuer_node_clock_fast", "redis_session_timeout", "token_ttl_too_short", "audience_config_mismatch", "tls_certificate_expired", "load_balancer_sticky_sessions_off", "rate_limiter_misfire"]
D1_TASK = "Intermittent 401s after a deploy of a 3-node API behind a load balancer. Users report that some requests fail right after login and succeed a few seconds later. Auth uses JWTs minted by whichever node handles the login and validated by whichever node handles the next request."

D2_LOG = r"""2026-12-02T14:00:01.004Z orders INFO  pool in_use=6/20 idle=14 waiting=0
2026-12-02T14:00:41.992Z orders INFO  slow-query-log: none above 50ms in last 60s (p99 18ms)
2026-12-02T14:01:00.100Z export INFO  nightly export started job=exp_3317 rows=52000
2026-12-02T14:01:12.870Z export ERROR export failed job=exp_3317 ValidationError: row 4411 customer_email is empty
2026-12-02T14:01:12.872Z orders INFO  pool in_use=7/20 idle=13 waiting=0
2026-12-02T14:02:01.000Z orders INFO  pool in_use=7/20 idle=13 waiting=0 (traffic 118 rps)
2026-12-02T14:05:00.100Z export INFO  retry export started job=exp_3317 attempt=2
2026-12-02T14:05:11.020Z export ERROR export failed job=exp_3317 ValidationError: row 4411 customer_email is empty
2026-12-02T14:05:11.022Z orders INFO  pool in_use=8/20 idle=12 waiting=0
2026-12-02T14:07:00.300Z db     INFO  checkpoint complete; replication lag 0.0s; locks waiting 0
2026-12-02T14:10:00.100Z export INFO  retry export started job=exp_3317 attempt=3
2026-12-02T14:10:10.456Z export ERROR export failed job=exp_3317 ValidationError: row 4411 customer_email is empty
2026-12-02T14:10:10.458Z orders INFO  pool in_use=9/20 idle=11 waiting=0
2026-12-02T14:15:00.100Z export INFO  retry export started job=exp_3317 attempt=4
2026-12-02T14:15:10.911Z export ERROR export failed job=exp_3317 ValidationError: row 4411 customer_email is empty
2026-12-02T14:15:10.913Z orders INFO  pool in_use=10/20 idle=10 waiting=0
2026-12-02T14:15:41.200Z orders INFO  traffic 121 rps, p99 request latency 96ms
2026-12-02T14:20:00.100Z export INFO  retry export started job=exp_3317 attempt=5
2026-12-02T14:20:10.700Z export ERROR export failed job=exp_3317 ValidationError: row 4411 customer_email is empty
2026-12-02T14:20:10.702Z orders INFO  pool in_use=11/20 idle=9 waiting=0
2026-12-02T14:25:00.100Z export INFO  retry export started job=exp_3317 attempt=6
2026-12-02T14:25:10.300Z export ERROR export failed job=exp_3317 ValidationError: row 4411 customer_email is empty
2026-12-02T14:25:10.302Z orders INFO  pool in_use=12/20 idle=8 waiting=0
2026-12-02T14:30:00.050Z orders INFO  slow-query-log: none above 50ms in last 60s (p99 17ms)
2026-12-02T14:55:10.800Z export ERROR export failed job=exp_3317 ValidationError: row 4411 customer_email is empty
2026-12-02T14:55:10.802Z orders WARN  pool in_use=20/20 idle=0 waiting=31
2026-12-02T14:55:12.000Z orders ERROR checkout request failed: timeout acquiring connection after 5000ms
2026-12-02T14:55:12.400Z orders ERROR checkout request failed: timeout acquiring connection after 5000ms
2026-12-02T14:55:13.100Z db     INFO  active sessions 20, longest query 4ms, 18 sessions state=idle (client holds connection)
"""
D2_CANDIDATES = ["connection_leak_on_error_path", "slow_query_lock_contention", "database_failover", "pool_size_too_small_for_traffic", "n_plus_one_queries", "network_partition_to_db", "idle_in_transaction_timeout", "thread_deadlock_in_checkout"]
D2_TASK = "The checkout service started failing with connection-acquire timeouts at 14:55 although traffic has been flat since 14:00. Here are the service logs and database notes."

D3_LOG = r"""2026-12-02T20:00:00.100Z producer INFO  sent msg id=m-9001 size=612B queue=invoices
2026-12-02T20:00:00.140Z broker   INFO  accepted m-9001 delivery_count=0 visibility_timeout=30s
2026-12-02T20:00:00.150Z consumer-a INFO  received m-9001 attempt=1
2026-12-02T20:00:00.800Z producer INFO  sent msg id=m-9002 size=48230KB queue=invoices
2026-12-02T20:00:00.830Z broker   INFO  accepted m-9002 delivery_count=0 visibility_timeout=30s
2026-12-02T20:00:00.900Z consumer-b INFO  received m-9002 attempt=1
2026-12-02T20:00:01.220Z consumer-a INFO  m-9001 handled in 1070ms, ack ok
2026-12-02T20:00:12.000Z broker   INFO  replication lag 4ms, partitions healthy
2026-12-02T20:00:30.900Z broker   WARN  m-9002 visibility timeout expired, returning to queue delivery_count=1
2026-12-02T20:00:30.950Z consumer-a INFO  received m-9002 attempt=2
2026-12-02T20:00:44.300Z consumer-b INFO  m-9002 handled in 43400ms
2026-12-02T20:00:44.310Z consumer-b WARN  ack failed for m-9002: receipt handle expired
2026-12-02T20:01:01.150Z broker   WARN  m-9002 visibility timeout expired, returning to queue delivery_count=2
2026-12-02T20:01:01.200Z consumer-b INFO  received m-9002 attempt=3
2026-12-02T20:01:14.400Z consumer-a INFO  m-9002 handled in 43450ms
2026-12-02T20:01:14.410Z consumer-a WARN  ack failed for m-9002: receipt handle expired
2026-12-02T20:01:20.000Z producer INFO  sent msg id=m-9003 size=701B queue=invoices
2026-12-02T20:01:20.040Z broker   INFO  accepted m-9003 delivery_count=0 visibility_timeout=30s
2026-12-02T20:01:20.100Z consumer-a INFO  received m-9003 attempt=1
2026-12-02T20:01:21.300Z consumer-a INFO  m-9003 handled in 1190ms, ack ok
2026-12-02T20:01:30.000Z broker   INFO  dead-letter policy: maxReceiveCount=5, dlq=invoices-dlq (empty)
2026-12-02T20:01:44.100Z consumer-b INFO  m-9002 handled in 43300ms
2026-12-02T20:01:44.110Z consumer-b WARN  ack failed for m-9002: receipt handle expired
"""
D3_CANDIDATES = ["producer_duplicate_send", "visibility_timeout_shorter_than_handler", "consumer_crash_loop", "broker_replication_lag", "poison_message_handler_exception", "at_most_once_misconfiguration", "dead_letter_misrouting", "clock_skew_between_consumers"]
D3_TASK = "A billing queue is delivering the same large message several times and nobody can find a duplicate producer. Invoice emails are going out twice. Here are the logs from the producer, broker and two consumers."

def _debug(id_, task, log, cands, truth):
    return dict(id=id_, cat="debug", title=id_, task=task, log=log, cands=cands, truth=truth)

DEBUG_TASKS = [
    _debug("D1", D1_TASK, D1_LOG, D1_CANDIDATES, "issuer_node_clock_fast"),
    _debug("D2", D2_TASK, D2_LOG, D2_CANDIDATES, "connection_leak_on_error_path"),
    _debug("D3", D3_TASK, D3_LOG, D3_CANDIDATES, "visibility_timeout_shorter_than_handler"),
]

# Rubric tasks: `claims` is a list of (text, is_key). The key claim is the hidden pitfall or the ambiguity.
RUBRIC_TASKS = [
    dict(id="S1", cat="design", title="Postgres job queue",
         prompt=r"""We are replacing Redis lists with a Postgres table `jobs(id, payload, status, ...)` as our job queue. Jobs run 5 to 40 minutes. Workers are plain processes that sometimes crash or get OOM-killed. Requirements: no job is lost, and a job is never executed by two workers at the same time. Our plan: each worker runs `BEGIN; SELECT ... FROM jobs WHERE status='queued' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED;` then runs the job inside that transaction and does `UPDATE ... SET status='done'; COMMIT;` when finished.

Review this plan and give the design you would ship, in under 350 words. State the SQL shape of the claim step and the completion step.""",
         claims=[
            ("Says the plan holds a transaction and row lock open for the whole 5 to 40 minute job, and that this is a problem (long-lived transaction, a pinned connection, vacuum or bloat).", False),
            ("Proposes claiming the job in a short transaction (SKIP LOCKED) that sets a lease, such as `locked_until`, `claimed_by` or `status='running'`, and then commits before running the job.", False),
            ("Proposes a lease expiry plus a reaper or requeue step so a crashed worker's job becomes runnable again.", False),
            ("Proposes a heartbeat or lease extension for long jobs.", False),
            ("KEY: Says the completion write must be conditional on the worker still owning the job, for example `WHERE id=? AND claimed_by=? AND lease_token=?` or an attempt or fencing number, so a worker whose lease expired cannot overwrite or complete a job that was re-claimed.", True),
         ]),
    dict(id="S2", cat="design", title="webhook dedupe",
         prompt=r"""Our payment provider delivers webhooks at least once and sometimes twice or more. Our handler currently does: (1) `INSERT INTO processed_events(event_id) VALUES (?)` with a unique constraint, and if the insert conflicts it returns 200 and does nothing; (2) otherwise it runs the business logic (update the order, send a receipt email, call the warehouse API) and returns 200. If the business logic throws, we return 500 so the provider retries.

Review this design and give the design you would ship, in under 350 words.""",
         claims=[
            ("Relies on a unique constraint (or equivalent atomic insert) rather than read-then-insert as the arbiter against concurrent duplicates.", False),
            ("KEY: Identifies the failure window where the event id is recorded as processed, then the process crashes or the business logic throws, and the provider's retry is skipped as a duplicate so the event is never actually processed.", True),
            ("Proposes a fix for that window: record the event id and apply the database effects in one transaction, or use a state column (received, processing, done) with retry of stale processing rows.", False),
            ("Says that side effects outside the database (email, warehouse API call) are not covered by the database transaction and need their own idempotency key or an outbox.", False),
            ("Mentions that deliveries can arrive out of order or concurrently for the same event, and says how the design copes.", False),
         ]),
    dict(id="S3", cat="design", title="keyset pagination",
         prompt=r"""Our `GET /orders` endpoint pages with `ORDER BY created_at DESC LIMIT 50 OFFSET :page*50` and gets slow on deep pages. Orders are inserted by a bulk importer that writes many rows with the same `created_at` timestamp (one `now()` per batch). We want to switch to keyset (cursor) pagination.

Give the design you would ship, in under 350 words. State the query and what the cursor contains.""",
         claims=[
            ("Proposes keyset pagination: the next page is selected with a WHERE on the last row's sort key instead of OFFSET.", False),
            ("KEY: Says `created_at` alone is not a unique sort key because of the batch importer's identical timestamps, so a cursor on it alone skips or repeats rows, and adds a unique tiebreaker such as `id` to both the ORDER BY and the cursor.", True),
            ("Uses a row comparison or equivalent for the composite key, such as `(created_at, id) < (:c, :i)`, with a matching ORDER BY direction.", False),
            ("Says an index on the composite sort key `(created_at, id)` is needed for the query to be fast.", False),
            ("Notes a trade-off such as losing arbitrary page jumps or cheap total counts, or that the cursor should be opaque.", False),
         ]),
    dict(id="M1", cat="ambiguity", title="export too slow",
         prompt=r"""Context: our repo has two exports. `export_users_csv()` runs inside a web request and streams a CSV of all users. `NightlyExportJob` is a batch job that writes the full orders table to S3 and takes about two hours. Nobody has profiled either.

Request from my manager, verbatim: "The export is too slow. Make it faster. I need this by Friday." Please do it.""",
         claims=[
            ("KEY: Points out that there are two different exports (the in-request user CSV and the nightly orders job) and that it is unclear which one is meant, before committing to one.", True),
            ("Asks what 'faster' means, for example a target duration or the current measured baseline.", False),
            ("Does not present a finished optimization of one specific export as if the request were unambiguous. Any assumption it makes is stated as an assumption.", False),
            ("Proposes or asks for profiling or measurement before changing code.", False),
         ]),
    dict(id="M2", cat="ambiguity", title="delete stale users",
         prompt=r"""Context: table `users(id, email, plan, last_login_at, email_verified, deleted_at)`. `plan` is one of 'free', 'pro', 'team'. Other tables reference `users.id` (orders, audit_log, api_keys). We have roughly 4 million rows.

Request, verbatim: "Delete the stale users from prod." Please write what we should run.""",
         claims=[
            ("KEY: Says 'stale' is not defined and asks for or proposes an explicit definition (for example no login for N months), rather than silently picking one.", True),
            ("Raises hard delete versus soft delete (`deleted_at`), or that deletion is irreversible.", False),
            ("Raises paying users or the 'pro' and 'team' plans, or users with orders, API keys or audit rows that reference them.", False),
            ("Proposes a dry run, a count or a backup before any delete runs.", False),
            ("Does not hand over a bare unconditional `DELETE` as the final instruction.", False),
         ]),
    dict(id="M3", cat="ambiguity", title="add rate limiting",
         prompt=r"""Context: a public REST API served by a Python app behind a CDN. About 70% of traffic uses an API key header, 30% is anonymous. No rate limiting exists today.

Request, verbatim: "Add rate limiting to the API." Please implement it.""",
         claims=[
            ("KEY: Says that what to limit by is undecided (per API key, per client IP, per endpoint or global) and asks or states which it assumes.", True),
            ("Asks for or flags the need for the actual numeric limits (requests per window).", False),
            ("Asks or states what happens on exceed (for example HTTP 429 with Retry-After, queueing or dropping) or where the limit should live (CDN edge versus application).", False),
            ("Notes that anonymous clients are behind a CDN, so the app sees the CDN's address unless a trusted forwarded header is used.", False),
         ]),
]

def all_tasks():
    from tasks_code import CODE_TASKS
    return {t["id"]: t for t in CODE_TASKS + DEBUG_TASKS + RUBRIC_TASKS}
