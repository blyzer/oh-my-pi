"""Secondary grading of the rubric tasks with a different-family judge (Gemini), when its quota allows. Writes only verdict agreement."""
import sys, os, json
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import run as R
net = R.Net(False)
net.sleep = lambda s: None  # no long backoff: a quota error is final here
net.retrying = lambda fn, attempts=1: fn()
ledger = R.Ledger("/tmp/adr0074-s0/out/spend.json", 3.0)
judge = dict(backend="gemini", model="gemini-3.6-flash", **{"in": 0.75, "out": 3.75})
tasks = R.all_tasks()
rows = []
for p in ("/tmp/adr0074-s0/out/results.jsonl", "/tmp/adr0074-s0/out_m3/results.jsonl"):
    rows += [json.loads(l) for l in open(p)]
rows = [r for r in rows if r["cat"] in ("design", "ambiguity") and r["status"] in ("ok", "truncated")]
res = []; agree = 0; n = 0; errs = {}
for r in rows:
    g = R.grade_rubric(net, ledger, judge, tasks[r["task"]], r["text"])
    if g.get("passed") is None:
        errs[g["note"]] = errs.get(g["note"], 0) + 1
        if len(errs) and sum(errs.values()) >= 3 and n == 0:
            break
        continue
    n += 1; agree += int(g["passed"] == r["grade"]["passed"])
    res.append(dict(task=r["task"], arm=r["arm"], haiku_key=r["grade"]["passed"], gemini_key=g["passed"], haiku_score=r["grade"]["score"], gemini_score=g["score"]))
json.dump(dict(n=n, agree_key=agree, errors=errs, rows=res), open("/tmp/adr0074-s0/out/crosscheck_gemini.json", "w"), indent=1)
print("graded", n, "of", len(rows), "key-claim agreement", agree, "errors", errs, "spent=$%.4f" % ledger.spent)
