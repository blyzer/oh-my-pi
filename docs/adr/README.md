# Architecture Decision Records

Owner decisions for the omp harness, one file per decision. Each record states the forces that
made the decision necessary, the decision itself, and what it commits the codebase to. Records are
append-only: a superseded decision gets a new record and a `Superseded by` line, never an edit that
rewrites history. The one exception is the renumbering of 2026-12-26 (see "Former numbers").

Source: most records distil "The Harness Playbook" (blog, 2026-09-02) and cross-reference the crates
that implement them. `AGENTS.md` "Locked Deviations from pi" is the enforcement summary; these
records are the reasoning behind it.

Records written on 2026-12-26 were reconstructed from code and history after the fact. Their
`Provenance` line says whether an owner rule backs them; `proposed` records are not decisions.

## Format

```
# NNNN. Title

Status: accepted | proposed | superseded by NNNN
Date: YYYY-MM-DD
Area: foundations | state | runtime | control-plane | inference | tools | interface | stack
Formerly: ADR NNNN (renumbered DATE) | none (new record, written DATE)
Provenance: (reconstructed records only) owner rule or history, with commit hashes

## Context      — the forces, with evidence (what broke in omp v1 / pi, measurements)
## Decision     — what we do, stated as rules; call sites / shapes where useful
## Consequences — what becomes easy, what becomes prohibited, costs accepted
## Status in omp — crates/files implementing it; gaps marked plainly
## References   — related records, code, external prior art
```

Rules: `Decision` is normative (MUST/NEVER); `Context` is evidence, not opinion; `Status in omp`
names real paths and says "not yet implemented" where true.

## Index

### Foundations
- [0001](0001-design-envelope.md) — Four operating modes are the architecture tests
- [0002](0002-complexity-has-one-owner.md) — Push hard problems down into the engine
- [0003](0003-clean-rewrite-of-pi.md) — A clean rewrite of pi: port behavior, not shape
- [0004](0004-one-production-composition.md) — One production composition: the driver composes, the app presents

### State
- [0005](0005-one-authoritative-session-tree.md) — One authoritative session tree; the journal is its patch stream
- [0006](0006-lifecycle-derives-from-the-tree.md) — Rewind, fork, resume, replication, and prompts derive from the tree
- [0007](0007-controller-actor-separation.md) — Controller owns state; views are projections
- [0008](0008-artifacts-and-blob-store.md) — Large payloads live in a content-addressed blob store, named `artifact://`
- [0009](0009-importing-earlier-sessions.md) — Foreign sessions are converted once into native journals
- [0010](0010-durable-memory-banks.md) — Durable memory is opt-in, project-banked SQLite with rebuildable indexes

### Runtime
- [0011](0011-host-policy-sandbox-stub.md) — Policy on the trusted host; an obedient bounded stub in the sandbox
- [0012](0012-subagent-filesystem-isolation.md) — Subagents get a copy-on-write view and return a diff
- [0013](0013-tool-execution-is-a-state-stream.md) — A tool call is one element whose state streams; no three-callback contract
- [0014](0014-bound-output-once.md) — Output is bounded centrally; full results become artifacts
- [0015](0015-one-job-primitive.md) — One job primitive for tools, subagents, daemons, and background work
- [0016](0016-cancellation-needs-a-kill-boundary.md) — Cancellation is a runtime guarantee, not cooperative etiquette
- [0017](0017-environment-daemon-owns-effects.md) — The environment host owns effects; clients only ask
- [0018](0018-document-authority.md) — Documents have one authority: revisioned leases and conflict-typed rebase
- [0019](0019-runtime-and-local-ml-dependencies.md) — One async runtime, one CPU pool, and Rust-native local ML

### Control plane
- [0020](0020-convars.md) — Settings are convars: policy declared with the variable
- [0021](0021-inheritance-by-seeding-and-cfg.md) — Children seed from the parent; cfg files, not per-setting inherit flags
- [0022](0022-command-stream-binds-and-aliases.md) — Binds, toggles, aliases, and profiles ride the command stream
- [0023](0023-directors.md) — Directors own candidate yields
- [0024](0024-semantic-requests-cross-layers.md) — Directors state intent; inference chooses how to satisfy it

### Inference
- [0025](0025-compatibility-as-structured-knowledge.md) — Model compatibility is compiled knowledge with explicit precedence
- [0026](0026-provider-is-more-than-stream.md) — A provider is shared infrastructure, not a `stream` function
- [0027](0027-forced-tool-call-escalation.md) — Forced tool calls escalate: soft prompt, free flag, then costly flag
- [0028](0028-charitable-argument-repair.md) — Validate the contract strictly, repair the model's dialect charitably
- [0029](0029-constrained-sampling-ownership.md) — Inference owns strict-schema budgets and grammar dialects
- [0030](0030-corrective-inference.md) — An adapter is complete when it yields one canonical turn
- [0031](0031-tiny-local-model.md) — An embedded tiny model handles harness chores
- [0032](0032-banded-prompts.md) — Prompts are compiled templates assembled in stability bands
- [0033](0033-credentials-and-secrets.md) — The engine holds credentials; secrets are masked at boundaries
- [0034](0034-served-gateway.md) — The served gateway is a gRPC projection of the engine, not a second one

### Tool surface
- [0035](0035-small-permanent-roster.md) — Every permanent tool taxes every turn; the roster stays small and fixed
- [0036](0036-long-tail-behind-stable-surfaces.md) — `dyn` and code surfaces carry the long tail
- [0037](0037-intent-and-versioned-tools.md) — Every tool carries `i`; every tool is versioned
- [0038](0038-read-materializes-resources.md) — `Read` materializes any resource; internal URL schemes
- [0039](0039-bash-is-an-in-process-interpreter.md) — `Bash` is a policy-aware in-process interpreter
- [0040](0040-autoqa-report-issue.md) — Agents get a bug-report path
- [0041](0041-multi-dialect-edit-engine.md) — One edit engine speaks several versioned dialects
- [0042](0042-mcp-owned-by-the-environment.md) — The environment layer owns MCP; capabilities ride `dyn`
- [0043](0043-desktop-and-browser-control.md) — Desktop and browser control are native, session-owned environment tools

### Interface
- [0044](0044-one-pass-rendering-pipeline.md) — RichText streams through one pass; no `string[]` render
- [0045](0045-typed-component-model.md) — Typed `(Element, Props, Children)` markup for every surface
- [0046](0046-presentation-policy-in-the-renderer.md) — Semantic colors, icons, charset, pacing belong to the renderer
- [0047](0047-verification-is-part-of-the-interface.md) — A debug protocol defines what the UI is
- [0048](0048-transcript-is-a-protocol.md) — Blocks, exactly-once history, append-only scrollback; TLA+-checked
- [0049](0049-native-gui-host.md) — The native GUI is a second host of the same retained UI
- [0050](0050-embedding-protocols.md) — Embedding surfaces are thin actors over one session: RPC, ACP, print, SDK
- [0051](0051-collaboration-rooms.md) — Collaboration rooms replicate a host-owned session over an encrypted relay
- [0052](0052-local-voice.md) — One audio boundary; local speech models are opt-in, live voice is remote

### Extensions and stack
- [0053](0053-rust-for-the-engine.md) — Language choice is architecture; Rust for the engine
- [0054](0054-python-for-extensions.md) — Embedded Python for extensions, `@remote`, and `Eval`
- [0055](0055-extension-trust.md) — Extensions are locked, signed, and admitted by operator grant
- [0056](0056-one-primitive-per-concern.md) — One primitive per concern
- [0057](0057-acceptance-proofs.md) — Joined-system acceptance proofs
- [0058](0058-observability.md) — Telemetry keeps its wire contract, exports opt-in, and always masks
- [0059](0059-licensing-and-notices.md) — MIT first-party, fail-closed dependencies, notices in the binary

### Proposed: omp v1 RPC parity
- [0060](0060-rpc-parity-with-omp-v1.md) — RPC parity with omp v1 is chosen per command and proven black-box *(proposed)*
- [0061](0061-queued-input-control.md) — Queued input is addressable and recoverable over RPC *(proposed)*
- [0062](0062-session-tree-over-rpc.md) — RPC reads and moves the session tree through projections of the journal *(proposed)*
- [0063](0063-session-lifecycle-over-rpc.md) — A host binds, clears and probes sessions over RPC *(proposed)*
- [0064](0064-subagent-control.md) — A host supervises subagents through the job primitive *(proposed)*
- [0065](0065-side-questions.md) — Side questions are cancellable, and history waits for a journal shape *(proposed)*
- [0066](0066-voice-and-dictation-over-rpc.md) — Voice over RPC waits until the audio owner is one shared service *(proposed)*
- [0067](0067-goal-and-model-controls.md) — Goal and model controls over RPC go through Directors and convars *(proposed)*
- [0068](0068-client-integration-commands.md) — Hosts may narrow the event stream; editor prediction stays in the client *(proposed)*
- [0069](0069-account-logout.md) — A host removes one stored account at a time *(proposed)*

## Former numbers

Records were renumbered once, on 2026-12-26, so that new records could sit beside related ones.
Use this table to resolve an older citation.

| Former | Now | Former | Now | Former | Now |
|---|---|---|---|---|---|
| 0001 | [0001](0001-design-envelope.md) | 0013 | [0021](0021-inheritance-by-seeding-and-cfg.md) | 0025 | [0036](0036-long-tail-behind-stable-surfaces.md) |
| 0002 | [0002](0002-complexity-has-one-owner.md) | 0014 | [0022](0022-command-stream-binds-and-aliases.md) | 0026 | [0037](0037-intent-and-versioned-tools.md) |
| 0003 | [0005](0005-one-authoritative-session-tree.md) | 0015 | [0023](0023-directors.md) | 0027 | [0038](0038-read-materializes-resources.md) |
| 0004 | [0006](0006-lifecycle-derives-from-the-tree.md) | 0016 | [0024](0024-semantic-requests-cross-layers.md) | 0028 | [0039](0039-bash-is-an-in-process-interpreter.md) |
| 0005 | [0007](0007-controller-actor-separation.md) | 0017 | [0025](0025-compatibility-as-structured-knowledge.md) | 0029 | [0040](0040-autoqa-report-issue.md) |
| 0006 | [0011](0011-host-policy-sandbox-stub.md) | 0018 | [0026](0026-provider-is-more-than-stream.md) | 0030 | [0044](0044-one-pass-rendering-pipeline.md) |
| 0007 | [0012](0012-subagent-filesystem-isolation.md) | 0019 | [0027](0027-forced-tool-call-escalation.md) | 0031 | [0045](0045-typed-component-model.md) |
| 0008 | [0013](0013-tool-execution-is-a-state-stream.md) | 0020 | [0028](0028-charitable-argument-repair.md) | 0032 | [0046](0046-presentation-policy-in-the-renderer.md) |
| 0009 | [0014](0014-bound-output-once.md) | 0021 | [0029](0029-constrained-sampling-ownership.md) | 0033 | [0047](0047-verification-is-part-of-the-interface.md) |
| 0010 | [0015](0015-one-job-primitive.md) | 0022 | [0030](0030-corrective-inference.md) | 0034 | [0048](0048-transcript-is-a-protocol.md) |
| 0011 | [0016](0016-cancellation-needs-a-kill-boundary.md) | 0023 | [0031](0031-tiny-local-model.md) | 0035 | [0053](0053-rust-for-the-engine.md) |
| 0012 | [0020](0020-convars.md) | 0024 | [0035](0035-small-permanent-roster.md) | 0036 | [0054](0054-python-for-extensions.md) |
