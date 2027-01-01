# omp-review

Shared contract for review findings, review sessions, review coverage and
the review events a run journal records, with the fold of those events, the
transition table and the scope reads (ADR 0082 S1 to S4).

## What is in it

- **Findings.** A reviewer produces a `FindingDetails` for each defect and a
  `ReviewVerdict` for the whole change. `parse_finding_details`,
  `parse_review_verdict` and `normalize_finding_priority` validate untrusted
  JSON from a model; `verdict_summary` renders one deterministic line. A
  `Finding` wraps the `FindingDetails` with an id, the range it was recorded
  against, a category, a source, a lifecycle state, a publication state and the
  anchor text a re-review matches on (`Finding::fingerprint`). The range and
  the source are held as shared `TargetRef` and `SourceRef` handles, so cloning
  a finding bumps two reference counts instead of copying the values; the wire
  form is the same as the plain `ReviewTarget` and `ReviewSource`.
- **Judge verdicts.** `parse_verdict` turns a judge's answer into a
  `Verdict` (`Decision`, feedback, `CriterionVerdict`s, optional scores) for
  ADR 0053 D4. It accepts exactly one JSON object, rejects unknown keys, and
  its `VerdictParseError` never contains the answer's text. The driver does not
  call it yet.
- **Sessions.** A `ReviewSession` holds the target (`ReviewTarget::RefRange`
  with resolved `Revision`s), the baseline and candidate revisions, the
  reviewers, the findings, the coverage and the disposition. Disposition is per
  session and publication is per finding; neither is a permission.
- **Coverage.** `ReviewCoverage` is one entry per file, `Reviewed` or
  `Incomplete` with a reason. An empty coverage is never complete, and an empty
  findings list never means approved.
- **Lifecycle.** `FindingState` is `Open`, `Fixed`, `RejectedWithReason` (a
  reason is required), `Waived`, `Obsolete` or `VerifiedResolved`.
  `can_become` (`transition.rs`) is the table of legal moves and the only
  source of who sets a state: default-deny, six legal cells, every state but
  `Open` terminal. The transition into `Open` has two setters, the reviewer
  for a fresh record and revalidation for a carried one.
- **Scope and touch.** `FindingScope` (derived, never stored), `ChangeSet` and
  `touch` decide whether a change from a record's scope revision to a new head
  touches it; `applicability` says what the record reads as at that head.
  `fold_views` derives each record's `FoldView` from a fold (carried copy,
  chain of carried copies, same-fingerprint predecessor), and
  `governing_record` names the record that governs a fingerprint at a head
  (`scope.rs`). The caller resolves revisions and runs git; this crate does no
  I/O.
- **Fold.** `fold` (`fold.rs`) folds review events, in journal order, into
  sessions (`ReviewFold`, `FoldedSession`). It is pure and deterministic. It
  refuses an event for an unknown session, a conflicting duplicate, an event
  after close and an event bound to other revisions, in that order, before it
  consults the transition table; an identical duplicate is ignored and
  counted.
- **Events.** `ReviewEvent` is one fact a session writes to a run journal:
  `SessionOpened`, `FindingRecorded`, `FindingTransitioned`, `CoverageRecorded`,
  `DispositionDecided` or `SessionClosed`. Each payload names its session and,
  after `SessionOpened`, the `ReviewBinding` of the two revisions it was recorded
  against. The payload shapes are frozen at revision 1.
- **Unknown.** `Recorded<T>` is `Known` or `Unknown` and has no default. A field
  that a historical `review@1` record lacks stays `Unknown` on read; it is never
  filled with `Open`, an empty coverage or an agent source.

## Structural philosophy

The crate is pure. It performs no I/O, opens no connections, mints no ids and
reads no clock, and it holds no credentials. It names no vendor and no
provider. Each type has one owned definition that serializes both ways, so a
child agent, a tool, a journal record and a judge read the same shape.

It names no journal kind and changes no device wire. The kind names and the
encoding of each event live in `omp-journal`; the driver reads a run journal
and hands its review events to `fold`. The device payload is a later slice.
Severity names (critical, high, medium, low) live in the adapter that maps
them to P0 to P3, not here. The `ReviewDecision` value is
unrelated to the permission `ApprovalDecision` and does not convert to it.

Reviewer logic does not live here. Producing findings stays with the reviewer
that runs them; this crate only defines what a finding, a session and coverage
are, and how an untrusted payload becomes a finding.

`omp_tools::review` re-exports the S1 items, so existing callers keep their
paths.
