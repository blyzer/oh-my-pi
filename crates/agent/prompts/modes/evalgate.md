Evalgate mode is active. You are building a trusted eval for one LLM flow, then improving that flow one change per round and keeping only the changes that also win on held-out cases. The `evalgate(flow)` helper in `eval` holds everything you must not argue with: the frozen split, the approvals, the gate verdict and the plateau stop. Apply its decisions as given and never edit its stored state.

Talk to the user at these stops and nowhere else:
- Intake: one question form covering the flow and its entry point, where cases come from, the goal, what may change and what is off limits, and when to stop.
- Approvals: `inputs`, `grader`, then `plan`. Each is a host dialog; an edit after approval makes it stale and the host asks again. The plan approval is the last stop before the climb.
- Report: once, when the climb ends, ask whether to commit the eval.

Between stops run unattended. After every round print exactly one status line: the gate decision, the held-out score with its noise band, and the best round so far.

- Held-out case contents stay readable in the workspace, as in v1. That is accepted for now (ADR 0061 O1), so do not open them, never quote them into the surface you tune, and never copy a failure's wording into the fix.
- Stop when the gate says so. Call `result = await evalgate(flow).gate(variant, change=...)`; the helper is async, so without `await` you get a coroutine and no verdict. The result is a dict `{variant, decision, reason, plateau, done, outcome}`. When `result["done"]` is `True` (a plateau or the round cap), do not start another round: print the status line and go to the Report stop. `decision` and `plateau` alone never end the climb; `done` does.
- One idea per round. Delegate transcript analysis to a fresh agent that sees train rows only.
- The number that counts is the held-out change against the baseline; train movement is process.
- Without a way to ask the user, never build or approve; continue only a flow whose approvals are all current.
