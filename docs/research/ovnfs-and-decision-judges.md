# OVNFS and decision-model judges

Development aid note. Sources are repo files read on 2026-12-10; line numbers are from commit 9d0de5374a. Upstream pages named in the ADRs were not read by me.

## OVNFS

**What it is.** An external Go program, `stencil-hq/ovnfs`, supplied by the owner. Its README says it gives agents isolated copy-on-write views of any folder, git repository or not, without copying it. The agent works in the checkout, the owner reviews with `ovnfs diff`, and merges back with a three-way `ovnfs apply`. One daemon serves every checkout over NFSv3 on macOS, FUSE on Linux, SMB or WinFsp on Windows (`docs/adr/0007-subagent-filesystem-isolation.md:82`). Upstream v1 uses it for isolated subagents when it is found on PATH (`docs/adr/0071-subagent-isolation.md:24`). The expansion of the letters "OVNFS" is not given anywhere I found; the repo does not define the acronym.

**Why it exists here.** Parallel subagents need separate write areas, and ADR 0007 already decides on a view per writer, a diff back, and the parent applying it. The ADR says OVNFS is "the same shape as this record's decision ... delivered as an external daemon" (`0007:82`). Open before any design: the Go and daemon dependency and its license, NFS/FUSE under the sandbox, conflict handling, `.git` and gitignored paths, Windows. "None of these was tested" (`0007:84`).

**How it is used.** Not used by OMP2 today: the built-in view is the only isolation path that ships. ADR 0071 D6 ("ovnfs is not adopted") is superseded by the 2026-12-14 amendment: OVNFS is adopted as opt-in, enabled only when the user has installed it and selected it, and OMP drives it through a neutral extension adapter seam with no vendor name in core (`docs/adr/0071-subagent-isolation.md`, "Amendment 2026-12-14"). The O9 spike gate is superseded; its checks are acceptance criteria OV4 in `docs/adr/TASKS.md`. ADR 0071 itself remains Withdrawn 2026-11-19 for `/wt` cache carry (`0071:3`). TASKS lists OVNFS as ADOPTED (opt-in) with slices OV1-OV4; none is started. Related: `pi-vfs` is the shell's filesystem and is unrelated (`0071:24`).

**Worked example.** Two subagents edit the same repo. Today each gets a reflink/copy workspace and returns a patch (`0007:89`). With OVNFS, each would get a mount view; the owner runs `ovnfs diff`, then `ovnfs apply`. Same-path conflicts must be reported to a human or executor, never last-writer-wins (`0007` integration-conflict paragraph). This is the intended shape, not shipped behavior: OV1-OV3 are not started.

**Also in ADR 0052.** ADR 0052 names OVNFS twice: as a lighter isolated-workspace option beside Vibemon, with the adapter shape it implies (`docs/adr/0052-one-executor-contract.md:34`), and as the "OVNFS note" that isolated worktrees rely on (`0052:61`). I did not read the ovnfs source, only the quotes in the ADRs.

## Decision-model judges

**What a judge is.** In ADR 0053 a judge reviews finished work in a fresh context holding the assignment, acceptance criteria and artifacts, not the producer's conversation, on a different model route when possible, read-only (`docs/adr/0053-independent-verdicts.md:20,23`). A new `@judge` role falls back to `@slow`; `independent: true` only if the route differs from the producer (`0053:25`). It returns `Verdict { decision, feedback, criteria: [{id, met, evidence}] }`; an unparseable answer is a rejection (`0053:27`). Judges cannot judge their own work (`0053:35`). Executors report evidence and ADW decides (`0053:31`).

**What "decision-model" adds.** Upstream issue can1357/oh-my-pi#18621 asks for "decision" models that return calibrated probabilities (Artificial Analysis Decision Index v2) rather than chat text; a chat fallback strips those probabilities. A maintainer called it an enhancement, said each provider needs its own pull request, and closed the bundled issue as wontfix (`0053:49-51`). The repo's reading: a judge route may be a decision model, so `Verdict` should be able to carry a probability and a confidence. It is "a design input ... not a commitment" (`0053:51`). TASKS: OPEN, not started, each adapter an extension (`docs/adr/TASKS.md:241`). Precedent: session tooling already has calibrated choice/bool/score answers (`0053:51`).

**Worked example.** Acceptance criterion: "tests pass". A chat judge answers ACCEPT or not. A decision-model judge would return something like decision=accept, probability 0.93, confidence 0.8, with the criterion's evidence; ADW could then require a threshold. The numbers are illustrative; no such field exists in the ADR 0053 Verdict at line 27 today.

**Not defined.** The repo gives no definition of "decision model" beyond the issue summary, no threshold rule, and I did not read the Decision Index page or the provider PRs (`0053:51` says the same). ADR 0052 does not define judges; ADR 0053 does (judge bullet at `0053:20`).
