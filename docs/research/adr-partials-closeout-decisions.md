# ADR partials closeout: decisions and owner questions

Branch `docs/adr-partials-closeout-plan`, pinned to `origin/omp2` `a8a081e99c`. Dated 2026-12-06. This file records decisions received, council runs, and owner-reserved questions. Nothing here decides an owner-reserved question.

## Decisions received (from Main, Step 2 brief)

| Topic | Decision | Effect |
| --- | --- | --- |
| ADR 0040 | Owner decided not to measure. | No measurement, threshold or acceptance work. 0040-G8, G9, G10 stay parked. Status note only. |
| ADR 0041 phase 4 | Owned by agent `Adr0041Phase4` on `feat/adr0041-phase4`. | Not duplicated here (flow mode, `TERN_BLOB_DIR`, 0034 amendment). |
| ADR 0043 | Live handshakes and short bounded turns are allowed with agy, junie, claude, codex, grok, devin, cursor-agent. | Record redacted transcripts under `docs/research/acp-handshakes/`. Profiles stay disabled by default. Not run yet (see the step 2 report). |
| ADR 0075 | Diagnosis only. | Widening the sandbox is an owner decision. |
| Merge | The agent may squash-merge its own PR only when every required check is green and there are no unresolved threads or open comments. | No PR was opened, so nothing was merged. |

## Council runs (two model families)

None held. The design questions in scope (0038 decoder shape, 0043 profile shape) were not reached before the request budget ran out. Run them before the code slices; record each here with both families' answers and the reconciliation.

## Owner-reserved questions, recorded and not decided

ADR 0047 (accepted with conditions C1 to C4):
1. What counts as "C1 accepted" (credential containment, ADR 0047:162). Source: plan 0047-G2.
2. Whether `omp jobs attach` keeps refusing, and whether `remote_build` stays offered, while C1 is unaccepted (`crates/driver/src/exec_composer.rs:939`). Source: 0047-G3.
3. Reading of C2 and the `JobOwner::RemoteExecution` type decision (ADR 0040:2173, D4; 0040:2176, D7). Source: 0047-G4.
4. Remote-by-default placement: the ADW default stays `LocalOnly` (`crates/driver/src/adw/remote.rs:71`) until the relief threshold (parked with 0040) and the C1 ruling exist. Source: 0047-G5.

ADR 0075 (accepted with conditions):
5. Ratify `PlacementBinding.client` as a composition hook (`docs/adr/TASKS.md:469`). Source: 0075-G3.
6. PR #738: define the manifest request grammar now or later, and whether adding `url` to `omp-ext` is acceptable. Source: 0075-G5.
7. If the D12 negative proof fails on Linux, whether to widen the sandbox. Reserved to the owner. Source: 0075-G2.

ADR 0043 (proposed):
8. Ratify design Q18 (extension data supplying the argument vector). The ratification box is unticked (`docs/adr/0043-native-cli-integration.md:203-206`); the 2026-11-12 amendment lists the controls required first. Source: 0043-G6.
9. Antigravity bridge prerequisite and the Claude Code licence question. Source: 0043-G1, G2.


## Owner decision: ADR 0075 Linux boundary (2026-12-06)

Decision: option 1, INHERITED FILE DESCRIPTOR. The owner chose this on 2026-12-06. Docker and gVisor are not to be used for the Linux extension host.

Meaning: the Unix socket the sandboxed extension host needs is passed to it as an inherited fd, so Bubblewrap and Landlock do not need a Unix-socket path grant. Every other sandbox rule is unchanged. This is a proposed slice, not an accepted ADR change: ADR 0075 is not marked accepted by this decision.

Status: decision recorded. Implementation NOT started in this run. The required changes and their evidence are in docs/research/adr0075-diagnosis.md, section 5.
