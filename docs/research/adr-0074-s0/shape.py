"""Records the response block shapes of one advisor request (strings clipped) so the S2 decoder is specified from a real response."""
import sys, os, json
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import run as R
def clip(o):
    if isinstance(o, str):
        return o if len(o) <= 48 else o[:24] + "...[%d chars]" % len(o)
    if isinstance(o, list):
        return [clip(x) for x in o]
    if isinstance(o, dict):
        return {k: clip(v) for k, v in o.items()}
    return o
net = R.Net(False)
ledger = R.Ledger("/tmp/adr0074-s0/out/spend.json", 3.0)
t = R.all_tasks()["D3"]
arm = "A1x_u1"
a = R.ARMS[arm]
worst = R.worst_case_usd(arm, 3000)
assert ledger.reserve(worst)
body = {"model": a["model"], "max_tokens": 4096, "system": R.STEER + R.HARD2, "messages": [{"role": "user", "content": R.task_prompt(t)}],
        "tools": [dict(type="advisor_20260301", name="advisor", **a["advisor"])]}
try:
    resp, dt = net.anthropic_messages(body, R.ADVISOR_BETA)
    u = resp["usage"]; c = 0.0
    for it in u["iterations"]:
        c += R.cost_of(it, it.get("model", a["model"]))
    ledger.add_actual(c)
    out = {"stop_reason": resp.get("stop_reason"), "model": resp.get("model"), "content": clip(resp["content"]), "usage": clip(u), "wall_s": round(dt, 1), "cost": round(c, 4)}
    json.dump(out, open("/tmp/adr0074-s0/out/response_shape.json", "w"), indent=1)
    print(json.dumps(out)[:3500])
except R.ApiError as e:
    print("ERR", e.status, e.etype, e.message)
finally:
    ledger.release(worst)
