# 0058. Telemetry keeps its wire contract, exports opt-in, and always masks

Status: accepted
Date: 2026-08-08
Area: runtime
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record (stated in
`crates/observability/README.md`). Commit `9c85c97b6a`

## Context

`omp-observability` is documented as a port of the earlier TypeScript instrumentation. Existing
collectors, dashboards, and alerts read its span names, attribute keys, metric instruments, log
shapes, and environment knobs, so a rewrite that renames them breaks consumers silently.

## Decision

1. Wire compatibility is the primary constraint: names, attribute keys, instruments, log-record
   shapes, and `OTEL_*` knobs MUST stay stable, with extensions under `omp.gen_ai.*` / `omp.*`.
2. OTLP export is opt-in. Without an endpoint, or with `OTEL_SDK_DISABLED=true`, nothing is
   exported. Export failures warn and never enter agent control flow.
3. Message content capture is off unless
   `OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT` selects `summary` or full.
4. Credential masking MUST NOT be configurable off. If the credential grammar fails to load, the
   whole value becomes `[REDACTED]`.
5. Runtime logs are per-process rotating JSON files (10 MiB, five files) under the state
   directory's `logs`; `OMP_LOG`, `OMP_LOG_STDERR`, and `OMP_TIMING` control them.
6. Firehose delivery MUST never block the producer: bounded rings, drops counted. Durable
   accounting belongs to the journal (0005).
7. Extensions reach telemetry only through an identity-fenced authority with capability grants and
   bounded subscriptions.
8. User-derived analytics are counts only and inert without local consent; AutoQA transport uses
   the redacted projection only (0040).

## Consequences

- Operators keep their dashboards; nothing leaves the machine by default through OTLP.
- Prohibited: `console`-style ad-hoc logging of secrets, unbounded telemetry queues, renaming a
  wire key for tidiness.
- Cost accepted: inherited names and JavaScript limits (summary text is bounded in UTF-16 units).

## Status in omp

**Partial.**

- Wired: logging and OTLP init/shutdown in `crates/app/src/main.rs`; redaction from `omp-app`,
  `omp-envd`, `omp-session`; AutoQA projection from `omp-app` and `omp-driver`.
- Gap: no caller outside the crate was found for the agent-loop instrumentation (`span`,
  `collector`, `metrics`, `firehose`), and `omp-agent` does not depend on `omp-observability`.
  The wire contract exists as code, but agent turns do not appear to emit these spans or metrics.
- Gap: `TelemetryControlAuthority` (`crates/envd/src/exthost/presentation.rs`) is constructed only
  in `crates/envd/tests/ui_telemetry_jobs_authority.rs`.
- Gap: `sentiment` and `stats` have no caller outside the crate.
- Drift: the `export` module doc mentions `pi.omp.*` log records; the crate docs say `omp.*`.

## References

- 0005 (journal is durable truth), 0033 (credential grammar shared with `omp-secrets`),
  0040 (AutoQA consent path), 0054 (extension consumers), 0007 (observers do not own state)
- `crates/observability/README.md`, `crates/observability/src/{export,redact,content,logging}.rs`
