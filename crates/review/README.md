# omp-review

Shared contract for review findings, review verdicts and finding priority
(ADR 0082 S1).

A reviewer produces a `FindingDetails` for each defect and a `ReviewVerdict` for
the whole change. `parse_finding_details`, `parse_review_verdict` and
`normalize_finding_priority` validate untrusted JSON from a model and reject
incomplete or out-of-range payloads. `verdict_summary` renders one deterministic
line for logs and compact UI.

## Structural philosophy

The crate is pure. It performs no I/O, opens no connections, and holds no
credentials. It names no vendor and no provider. Each type has one owned
definition that serializes both ways, so a child agent, a tool, a journal
record and a judge read the same shape.

Reviewer logic does not live here. Producing findings stays with the reviewer
that runs them; this crate only defines what a finding and a verdict are and how
an untrusted payload becomes one.

`omp_tools::review` re-exports these items, so existing callers keep their
paths.
