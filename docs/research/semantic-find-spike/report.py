#!/usr/bin/env python3
"""Summarise results/ against the frozen protocol (queries.json). Prints and writes results/summary.json.

Recall is reported for positives only; negatives are reported as abstention (a method that returns nothing).
Noise floor = 1/sqrt(n_positive_queries * reps), as a proportion (reps = 1 here).
Verdict: GO only if every gate holds: cascade recall@5 - grep G1 recall@5 >= 20 pts; median cost <= $0.10;
p95 wall <= 20 s. Cost is the lower bound (nominal bytes/4) and the upper bound (bytes/3 + hidden allowance).
"""
import json
import math
from pathlib import Path

import spike

R = Path(__file__).resolve().parent / "results"


def pct(xs, p):
    if not xs:
        return None
    s = sorted(xs)
    k = max(0, min(len(s) - 1, math.ceil(p * len(s)) - 1))
    return s[k]


def main(fx):
    Q = {q["id"]: q for q in fx["queries"]}
    pos = [q for q in fx["queries"] if q["kind"] == "positive"]
    neg = [q for q in fx["queries"] if q["kind"] == "negative"]
    out = {"n_positive": len(pos), "n_negative": len(neg), "n_cascade_completed": 0}
    gp = R / "grep.jsonl"
    grep = [json.loads(l) for l in gp.read_text().splitlines()] if gp.exists() else []
    g1 = {r["query_id"]: r for r in grep if r["arm"] == "grep_G1"}
    g2 = {r["query_id"]: r for r in grep if r["arm"] == "grep_G2"}
    out["grep_G1_recall5"] = sum(1 for q in pos if g1.get(q["id"], {}).get("hit_at_5")) / len(pos)
    out["grep_G1_hits"] = sum(1 for q in pos if g1.get(q["id"], {}).get("hit_at_5"))
    out["grep_G2_recall5"] = sum(1 for q in pos if g2.get(q["id"], {}).get("hit_at_5")) / len(pos)
    out["grep_G1_negative_abstentions"] = sum(1 for q in neg if g1.get(q["id"], {}).get("abstained"))
    out["grep_G1_negative_false_positive_queries"] = sum(1 for q in neg if g1.get(q["id"], {}).get("top5"))
    cp = R / "cascade_slow.jsonl"
    rows = [json.loads(l) for l in cp.read_text().splitlines()] if cp.exists() else []
    done = [r for r in rows if r["status"] == "ok"]
    out["n_cascade_completed"] = len(done)
    out["cascade_completed_ids"] = [r["query_id"] for r in done]
    hits = []
    for r in done:
        q = Q[r["query_id"]]
        if q["kind"] != "positive":
            continue
        hits.append(spike.is_hit(spike.top5(r["file_scores"], spike.THRESHOLD_PRIMARY), q["expected"]))
    out["cascade_recall5_at_0_5"] = (sum(hits) / len(hits)) if hits else None
    out["cascade_n_scored"] = len(hits)
    costs_lo = [r["cost_lower_usd"] for r in done]
    costs_hi = [r["cost_upper_usd"] for r in done]
    walls = [r["wall_s"] for r in done]
    out["median_cost_lower_usd"] = pct(costs_lo, 0.5)
    out["median_cost_upper_usd"] = pct(costs_hi, 0.5)
    out["p95_wall_s"] = pct(walls, 0.95)
    out["p95_request_s"] = pct([r["t_end"] - r["t_start"] for x in done for r in x["requests_log"] if r.get("t_end") is not None], 0.95)
    out["ledger"] = json.loads((R / "ledger_slow.json").read_text()) if (R / "ledger_slow.json").exists() else None
    n = len(pos)
    out["noise_floor_recall_pts"] = round(100 / math.sqrt(n), 1)
    gates = {
        "recall_gain_ge_20pts": (len(hits) == n and out["cascade_recall5_at_0_5"] is not None
                                 and (out["cascade_recall5_at_0_5"] - out["grep_G1_recall5"]) * 100 >= 20),
        "median_cost_le_0_10": out["median_cost_lower_usd"] is not None and out["median_cost_lower_usd"] <= 0.10,
        "p95_wall_le_20s": out["p95_wall_s"] is not None and out["p95_wall_s"] <= 20,
    }
    out["gates"] = gates
    out["verdict"] = "GO" if all(gates.values()) and len(done) == n else "NO-GO"
    out["verdict_note"] = (f"NO-GO is decided by the cost and wall gates on the measured pilot (n=1). The run was stopped "
                           f"after the pilot with {n - len(done)} of {n} positive queries unrun; the recall gate cannot pass "
                           "on fewer than all positive queries, so recall is not established for the cascade.")
    (R / "summary.json").write_text(json.dumps(out, indent=1) + "\n")
    print(json.dumps(out, indent=1))
