# 0052. One executor contract: native OMP2, delegated agents and external harnesses

Status: accepted 2026-12-16 (Owner ruling), narrowed to D1 to D7 and the owner's answer to O1; D8 is not part of the acceptance, and the MicroVM sections moved to ADR 0086 (owner approval 2026-12-16). Implementation partially implemented, see "Status in omp". Earlier status: proposed.
Date: 2026-11-12
Area: runtime

## Context

- The delegated boundary exists. `DelegatedExecutor` and `DelegatedSession` (`crates/contract/src/delegated/executor.rs:123,156`) open sessions, stream events, resolve permissions and interrupt. `Capabilities` names an executor, its mode, supported CLI versions, a feature set and "the exact policies this executor can enforce"; a requested policy is accepted only if listed verbatim, with no "closest stricter" fallback (`crates/contract/src/delegated/capability.rs:140-160`).
- It is not connected to normal work. `ExecutorRegistry` and `run_delegated_turn` are defined in `crates/driver/src/delegated_host.rs:131,338`; a search of `crates` finds no use of `ExecutorRegistry` outside that file and no caller of `run_delegated_turn` outside it. No scheduler, `task` dispatch or ADW phase reaches a delegated executor. Roadmap item P0 (owner, 2026-11-12) is exactly this wiring. **Stale as of 2026-12-16 (not a supersession):** `ExecutorRegistry` and `run_delegated_prompt` now have a production caller, `crates/driver/src/adw/production.rs` (an ADW prompt phase naming an `executor`); the definitions are now at `delegated_host.rs:159` (`ExecutorRegistry`), `:375` (`run_delegated_turn`) and `:479` (`run_delegated_prompt`). Whether `task` dispatch can name an executor is unverified (no hit in a search of `crates/tools` and `crates/driver`).
- ADW selects a model per phase but no executor. Every model phase uses the one selector the run resolved ("explicit `--model`, then `ai_model`, then `@smol`" per the doc comment on `model_phase_selector`, `crates/driver/src/adw/production.rs`). A phase always runs a native OMP2 child kernel (`run_child`).
- Vendor integration is already decided elsewhere: ADR 0043 (ACP client with launch profiles, amended 2026-10-20 and 2026-11-11), ADR 0049 (vendors are extensions; the Codex app-server adapter is a recorded exception) and `docs/design/acp-extension-profiles.md` (merged as PR #591), which covers the extension-declared profile manifest, A2A, MCP-server-as-agent and Agent SDK as shims. This record does not redo that. It adds the missing layer above it.
- OMP1 has a Vibemon integration at `packages/metaharness/src/tb/vmon.ts` that adapts Vibemon sandbox commands and guest processes to the OMP metaharness interface (owner-stated, 2026-11-12; read in upstream can1357/oh-my-pi, 349 lines, on 2026-11-12). It defines `TrialVm`, one persistent Vibemon microVM per Terminal-Bench trial: it boots an OCI image, runs captured commands (`exec` with timeout, env and cwd), copies files and directories in (`copyTo`, `copyDirectory`), reads a guest file (`readFile`), attaches a host gateway so the guest can reach a host-local HTTP target (`startGateway`, used for inference), builds an RPC transport that runs the agent in the guest over a streaming exec and adapts it to the OMP RPC client (`rpcTransport`), and removes the sandbox (`rm`). The rest of the metaharness (its adapters and runner) was not read. OMP2 has `omp-exec-local`, `omp-exec-ssh` and `omp-exec-reapi` plus `omp-sandbox`, and no Vibemon adapter (a search of crates, docs, extensions, scripts and the justfile finds no mention).
- Owner roadmap P2: run the same workload through two harnesses without rewriting the workflow.

## Decision

**D1. A phase does not name a vendor.** A phase declares what it needs: the capabilities (today's `Feature` variants: `Resume`, `Interrupt`, `Permissions`, `StreamingText`, `ToolEvents`, `UsageReporting`, `WorkingDirectoryInheritance`; additions such as subagents, filesystem isolation and model selection are proposed, and `FeatureSet` is a `u8` with room for one more bit, so adding them widens it, a change to the delegated contract the owner should see), the policy it requires (a `DelegatedPolicy`: sandbox, network, approval, matched verbatim), a budget and acceptance criteria. A router picks an executor that satisfies all of it.

**D2. The router refuses; it never weakens.** If no executor satisfies the required policy, the assignment is rejected or routed to another executor. It is never run with a weaker policy. This keeps the existing exact-match rule of `Capabilities`.

**D3. Assignment and outcome types (design sketch, owner's, adopted as a starting point).** A `WorkAssignment` carries work item, phase, attempt, executor, workspace reference, acceptance criteria, budget and policy. An executor is `NativeOmp` or `Delegated(ExecutorId)`. A `WorkOutcome` is `Accepted(EvidenceBundle)`, `Rejected(VerificationFailure)`, `NeedsHuman(ApprovalRequest)`, `Cancelled` or `Uncertain(RecoveryReference)`. Names are provisional; the existing `delegated` contract keeps its types and gains these as a layer, so only the `FeatureSet` widening in D1 changes an existing type.

**D4. The executor reports evidence; ADW decides.** An executor never marks its own work accepted. Acceptance is decided by ADW from deterministic checks and an independent verdict (ADR 0053).

**D5. Native OMP2 is an executor.** The existing child-kernel path (`run_child`) becomes the `NativeOmp` implementation behind the same interface, so a workflow can move a phase between native and delegated without edits.

**D6. Wire production first (P0).** Before any new vendor work: connect `ExecutorRegistry` and `run_delegated_turn` to one production path (the `task` dispatch and an ADW phase), and prove it with one real Codex task that streams, cancels, keeps its journal and enforces permissions.

**D7. Protocols are transports, not executors.** ACP (stdio) is the default transport for vendor agents, per ADR 0043. A2A, MCP-server-as-agent and Agent SDK bridges stay shims in v1, per the profile design §3. A native A2A or MCP executor is considered only when the three criteria in that design (§3.6) are met. The Codex app-server adapter stays a recorded exception with its two exits. Vendor profiles (Claude, Cursor, Devin, DeepSeek harness, Grok, Antigravity and others) are extension data under the design's `delegated-agents` manifest, not new Rust code in core.

**D8. External harness means two things, and both get an extension point.**
1. *Harness as executor:* a third-party agent harness OMP drives (D7).
2. *Harness as host:* an outside runner (a benchmark or evaluation harness, the OMP1 "metaharness") that drives OMP and supplies its sandbox. The OMP2 surface is the SDK and RPC (`omp-sdk`, `omp-rpc`, `omp-serve`) plus an execution-backend extension point (`omp-exec`). A sandbox provider such as Vibemon is an execution backend extension that maps sandbox commands and guest processes onto `omp-exec`, under ADR 0049; `vmon.ts` is its reference. Vibemon (`stencil-hq/vibemon`) is, per its README, a KVM and HVF microVM platform that speaks the E2B API, forks each sandbox copy-on-write from a template snapshot, and can pause a sandbox to disk and resume it on another node (external source, fit unverified). That makes it a candidate for the isolated-workspace and leased-worker needs of ADR 0007 and ADR 0039 as well as for evaluation hosts. A lighter option for the isolated workspace alone is `stencil-hq/ovnfs` (copy-on-write checkouts, diff and three-way apply; see the ADR 0007 amendment). From `vmon.ts` the shape of such an adapter is: a sandbox lifecycle (create, exec, copy in, read file, remove), a host gateway so the sandboxed OMP reaches inference on the host (this is the same idea as ADR 0039's K2, where the worker's kernel reaches inference through the coordinator's gateway), and an RPC stdio transport to the OMP inside it. In OMP2 these map to an `omp-exec` backend extension, the 0039 gateway, and `omp-rpc`. Reading the rest of the metaharness is still needed before fixing the interface.

**D9. Capability negotiation is advertised, then verified.** An advertised capability is not proof of confinement. The documented case: Grok's built-in sandbox may continue without enforcing the requested confinement. The router therefore treats a delegated executor's own sandbox as unverified unless OMP enforces confinement itself (for example by running the child inside `omp-sandbox`), and records which it relied on in the assignment.

**D10. Authority never escalates through delegation.** A child executor receives the parent's effective authority or less, and its budget is carved from the parent's (budgets are hierarchical across goals, workflows, subagents and external harnesses).

## MicroVM material moved to ADR 0086

The MicroVM implementation guide, the E2B-API adapter design and the two amendments that record the owner's MicroVM answers (2026-12-10: the MicroVM questions; 2026-12-11: vendor placement and host requirement) moved verbatim to [ADR 0086, MicroVM execution backend](0086-microvm-execution-backend.md) on 2026-12-16, with the owner's approval. This record keeps D1 to D8, including the D2 and D8 that the moved text cites. It no longer holds the MicroVM text, and the status of that text is recorded in ADR 0086.

## Consequences

- One workflow can run a phase on native OMP2, Codex or an ACP agent by changing assignment policy, not the workflow.
- Capability mismatches fail loudly at assignment time instead of degrading policy.
- Adds a router and an assignment layer; the executor contract itself is unchanged.
- A harness-as-host adapter (Vibemon, Terminal-Bench style) is possible without touching core.

## Open questions for the owner

- **O1. Answered 2026-11-16 (owner, RO1; `docs/adr/TASKS.md`, section 'ADRs 0051 to 0053'):** required policy is a hard filter by exact match; required features match by containment (an extra feature is not a miss); a confinement-bearing capability counts only when verified, not when advertised; cost and availability only order the executors that pass and never drop one; when only unavailable executors pass the filters the router refuses. Original question: Router inputs beyond capabilities and policy: cost and availability are named in the roadmap; are they hard filters or only tie-breakers? Recommendation: policy and capabilities are hard filters, cost and availability only order the survivors.
- **O2. Provisional answer recorded 2026-12-16 (see 'Provisional answers'); the owner has not answered.** Where does the router live: `omp-driver`, or a new capability crate beside `omp-adw`? Recommendation: a small module in `omp-driver` first; extract only when a second consumer exists.

## Provisional answers (2026-12-16)

Recorded by the coordinating agent under the delegation in AGENTS.md ('Autonomous runs'). These are not owner decisions; the owner may overturn them. This record stayed `proposed` and its STATUS.md row stayed 'not owner-reviewed' for these answers. The Owner ruling 2026-12-16 below accepts D1 to D7; the O2 answer here stays provisional.

Passes: (1) viewpoint pass, six-thinking-hats applied by one scout agent shared with ADR 0054 (the skill body did not load into the agent, only a 188-character fragment surfaced, so the hats were applied from the method's six names); (2) fresh-context pass, `egm-design` and `egm-codebase-details`, which read the draft and the source without this conversation. About $0.7 on the agents' own meters.

- **O2 (router location): a small module in `omp-driver` first; extract to a crate when the first consumer outside `omp-driver` exists.** Unanimous (hats, design critic). Shape: a pure function over plain inputs, `route(&Requirement, &[Candidate]) -> Result<Selection, Refusal>`, each candidate carrying its `ExecutorId`, `&Capabilities`, a verified-confinement flag, an availability flag and a cost; `pub(crate)`; it takes neither `ExecutorRegistry` nor `ExecutorKind`. Evidence: `omp-driver` depends on `omp-adw` and not the reverse (`crates/driver/Cargo.toml`, `crates/adw/Cargo.toml`); `omp-adw` cannot hold the router, because `omp-contract` already reaches `omp-adw` through `omp-exec` (the critic's `cargo tree`; not re-run by the coordinator) and `omp-adw` importing `omp-contract` would cycle; every caller of the executor machinery is in `omp-driver`. Strongest argument against: `omp-driver` sits above `omp-agent`, `omp-serve` and `omp-rpc`, so a lower-layer consumer (a `task` scheduler, an RPC assign method) cannot import it. Reversible: moving a module is cheap; persisted or public types are not, and D3 and 'Not yet specified' decide those, not placement.
- **Does 'Not yet specified' block accepting D1 to D3 in principle? No** (design critic, one voice). Every listed item is implementation detail. The critic's conditions: scope the acceptance as 'D1, D2, D3 intent; types and field lists provisional', exclude the D1 widening of `FeatureSet` (a `u8` with room for one more bit) and keep the header `proposed`. Not applied: acceptance is the owner's call.
- **RO1 against D1 to D9: no conflict, three refinements this record does not state** (code audit and design critic): required features match by containment; a confinement-bearing capability counts only when verified (agrees with acceptance test 4 and `PolicyNotEnforced`); a router that finds only unavailable survivors refuses, which D2 (a policy-only refusal) does not mention.

## Not yet specified (readiness review, 2026-11-12)

The reviewer found these undefined: the field lists of `WorkAssignment`, `WorkOutcome`, `EvidenceBundle`, `VerificationFailure`, `RecoveryReference`, `Budget` and `ApprovalRequest` (and how `ApprovalRequest` relates to `crates/contract/src/approvals.rs`); the router algorithm (what "satisfies" means, the reject-or-route rule, tie-breaking); how native OMP2 reports `Capabilities` and an `ExecutionMode` (`run_child` returns a string and no events today); the `PhaseSpec` and TOML fields for capabilities and policy; the exact insertion points of the P0 path in `task` dispatch and in an ADW phase; the field that records which sandbox the router relied on (D9); and a CI rule for the live-Codex test (needs credentials). The harness-as-host item (D8) has a concrete reference shape (`vmon.ts`) but no OMP2 interface: the sandbox backend trait, the gateway contract and the RPC transport are not specified.

## Acceptance tests

1. P0: one real Codex task through the production path: stream, cancel, journal preserved, a denied permission stays denied.
2. P2: the same acceptance workload on native OMP2 and on one delegated ACP agent with no workflow edit.
3. A required policy that no executor can enforce yields a rejected assignment, never a weaker run.
4. A fake "advertises sandbox but does not enforce" executor is not trusted for a phase that requires confinement.

## Owner ruling 2026-12-16

The owner accepted this record on 2026-12-16, narrowed to **D1 to D7** and the owner's answer to O1 (RO1, 2026-11-16): required policy is a hard filter, and the router refuses rather than weakening it (D2).

- **Not part of this acceptance:** D8 (external harness: harness as executor and harness as host). The MicroVM implementation guide, the E2B-API adapter design and the 2026-12-10 and 2026-12-11 amendments were outside it and kept the status they already recorded. The owner approved moving them out on 2026-12-16; they now live in ADR 0086 (MicroVM execution backend), unmoved in wording and unruled.
- **O2 (router location) is still a provisional answer** (see "Provisional answers"); the owner has not answered it.
- This ruling accepts the decision. It does not change the implementation status: see "Status in omp".

## Status in omp

**Status: Partially implemented.** Two axes, reconciled 2026-12-16 (code audit, read in the tree). **Decision status: accepted 2026-12-16 (Owner ruling), narrowed to D1 to D7 and the owner's O1 answer (RO1); D8 is outside the acceptance, and the MicroVM sections moved to ADR 0086 on 2026-12-16.** Before 2026-12-16 the record was proposed and RO1 was only a recorded owner answer on router filters. **Implementation status: partial**, covering only the first slice of D6/P0: an ADW prompt phase can name an `executor` and runs through `run_delegated_prompt` (`crates/driver/src/adw/production.rs`, `crates/driver/src/delegated_host.rs`) under `STRICTEST` and `DenyAll`; only `MockExecutor` runs are proven; 'native' is a string intercept to `run_child`, not an executor implementation (`ExecutorKind::Native` reports empty capabilities); ACP executors are refused with `PolicyNotEnforced`; no router or assignment layer exists; no MicroVM backend exists in core (no `microvm` hit in `crates`; `ExecutionBackend` and `BackendCapabilities` exist in `crates/exec/src/backend.rs`); `extensions/e2b/` holds the E2B-API adapter, proven only against a loopback fake (the audit's `pytest -q` run reported 49 passed; the 2026-12-10 note says 48); `docs/research/microvm-v0.md` is a partial record (X0 and a host probe ran; X1 to X9 not run). Earlier text follows. P0 is partly done: an ADW prompt phase can name an `executor` and is routed through `run_delegated_prompt` (`crates/driver/src/delegated_host.rs`), the first production caller of `run_delegated_turn`; delegated phases run read-only with no approver (`DelegatedPolicy::STRICTEST`, `DenyAll`) until the requirement-to-policy mapping is specified, and no real Codex run has been proven. The delegated contract, `Capabilities`, the ACP client and the Codex adapter exist (see ADR 0043 status). The router, the assignment layer, the native-as-executor path and the production wiring do not. Unverified: the OMP1 metaharness beyond `vmon.ts`; whether the `task` tool can name an executor today. **E2B-API adapter (2026-12-10):** design recorded in the section above; the adapter is in `extensions/e2b/` and is proven only against a loopback fake (48 tests). No live Vibemon or E2B run. ADR stays proposed.

MicroVM backend: moved to ADR 0086 on 2026-12-16; its status is recorded there. No code exists in core, and the V0 gate results are in `docs/research/microvm-v0.md`.

## References

ADR 0043; ADR 0049 D5, D6; ADR 0051; ADR 0053; `docs/design/acp-extension-profiles.md` §1, §3; `crates/contract/src/delegated/`; `crates/driver/src/delegated_host.rs`; `crates/driver/src/adw/production.rs`.
