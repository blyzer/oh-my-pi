# ADR 0043 Q18 design critic report

Date: 2026-12-19. Question: may extension data supply the ACP argument vector?
Scope: `docs/adr/0043-native-cli-integration.md` lines 38-50 and 195-232; `crates/envd/src/acp_client/launch.rs`, `executor.rs`, `crates/envd/src/child_env.rs`, `crates/driver/src/delegated_acp.rs` lines 1-80 and 100-210, `crates/envd/src/acp_client/delegated_session.rs` lines 386-478, `crates/app/src/acp_mode.rs` lines 955-985, call sites of `ApprovedProgram` across `crates/`.
Code baseline: branch `omp2`, HEAD `1d6fa157e2e8d6d65f92a2da5f01e083f9415247` (equal to `origin/omp2`).

Method: read the source, then one remote probe on BuildBuddy (invocation https://app.buildbuddy.io/invocation/0aaa602f-ee31-4ee2-8b18-d56138b161b2) with a temporary, uncommitted probe test. The probe was reverted and `git diff` was clean afterwards. The excerpt is in `remote-probe-excerpt.txt` beside this file.

## Verdict: DEFER

Not ACCEPT: none of the five required controls is fully present (two absent, three partial), and the interpreter refusal is bypassed by a renamed copy, now verified on BuildBuddy. Not REJECT: nothing in the code shows the design cannot meet the five controls, and no extension-supplied argument path exists yet. Today the argument vectors are fixed in code, so Q18 is a proposal, not a live hole.

## Where the argument vector is set today

Every ACP argument vector is literal in the driver, not read from extension data:
- dsh: `["--profile", "acp"]`, `crates/driver/src/delegated_acp.rs:128`
- Devin: `["acp"]`, `:137`
- Grok: `--no-auto-update --sandbox read-only --permission-mode default agent --no-leader stdio`, `:148-159`
- Antigravity and Claude: `[]`, `:166`, `:173`

The executor takes `args` as given (`crates/envd/src/acp_client/executor.rs:64-70`). Nothing checks them against the approved program, and the digest does not cover them.

Call-site check: the five ACP profiles use `ApprovedProgram::approve` (`delegated_acp.rs:130,139,159,168,175`), which adopts the digest it computes. Codex uses `approve_pinned_in` with the operator's digest (`crates/driver/src/delegated_host.rs:217`), as `launch.rs` documents. No extension-driven launch path calls either constructor.

## The five required controls

| # | Control (ADR 0043 line 47) | Status | Evidence |
|---|---|---|---|
| 1 | Enforcement canary at first open (a forbidden write must be denied) | **ABSENT** | No canary in `crates/envd/src/acp_client/` or `crates/driver/src/delegated_acp.rs`. `open` spawns straight after `launch_program` (`executor.rs:220-223`). The only "canary" hits are `crates/e2e/tests/g3_credential_containment.rs` (a credential-containment test, not a launch check). The vendor sandbox may fail open (Grok, `delegated_acp.rs:21-32`), and nothing here detects it. |
| 2 | Environment allowlist, not a name denylist | **PARTIAL** | Base is PRESENT: `AMBIENT_NAMES` (`crates/envd/src/child_env.rs:25-43`), `is_ambient_name` (`:57-63`, allowlist plus `LC_*`, secret markers excluded), default `ChildEnv::ambient()` (`executor.rs:77`), and `env_clear` before spawn (`child_env.rs:167-169`, used by `probe` and `open`). Gap: `with_inherited_from` (`child_env.rs:111-124`) inserts any named variable with no secret-marker or floor check, and `with_set` (`:127`) inserts any name. Extension-supplied names are not checked against a floor. `dsh_env` (`delegated_acp.rs:206-211`) is correct only because `DSH_PERMISSION_MODE` is set last. |
| 3 | Digest over every launched file plus the `[evidence]` block | **PARTIAL** | PRESENT for the named program: `approve_in` hashes the canonical path (`launch.rs:176-181`, `digest_of` at `:227-232`), `verify()` re-hashes (`:140-157`), and `launch_program` gates `probe` and `open` (`executor.rs:136-146`). Missing: the argument vector is not digested; a `#!` interpreter and libraries are not pinned (documented at `launch.rs:22-24`); the `[evidence]` block is not digested (its only occurrence in the crates searched is `crates/driver/src/headless/kernel.rs`). Residual race: the digest is checked, then the child is spawned later (`launch.rs:21-22`, `executor.rs:139-141` returns a path that is spawned after). |
| 4 | Refusal of an interpreter as the program, including a renamed copy | **PARTIAL (copy gap VERIFIED)** | PRESENT by name: `INTERPRETERS` (`launch.rs:42-70`) is checked on the given name (`:172-174`) and on the canonical path (`:176-180`), so a symlink to an interpreter is refused (test `launch.rs:339`). **A renamed copy is NOT refused.** Remote probe: a copy of `/bin/sh` named `agent` was APPROVED while the direct `/bin/sh` was refused (excerpt line "Q18PROBE renamed copy of sh was APPROVED"). No shipped test covers a copy. A shebang script that names `node` or `python` is also approved, since the interpreter is not pinned (`launch.rs:22-24`); this second case was reasoned from code, not probed. |
| 5 | Sanitized text on the approval screen | **ABSENT** | `on_permission` (`delegated_session.rs:446-478`) copies `params.tool_call.title`, which the agent chooses, straight into `subject` (default `"tool action"`), with no escape or strip. The ToolCall title is copied the same way (`:386-387`). For OMP's own approvals sent to an ACP client, `acp_mode.rs:955-985` builds the title and content by `push_str`/`format!` on `spec.subject` with no sanitizing. The TUI render of `DelegatedEvent::Permission` was not read, so the absence is shown for envd and the driver only. |

Summary: 0 PRESENT in full; 2 ABSENT (canary, approval text); 3 PARTIAL (allowlist, digest, interpreter).

## Renamed interpreter copy: not refused (verified)

Answer: **no**. The refusal is by file name (`launch.rs:23-26` says so), and `canonicalize` resolves only symlinks, not copies. A copy named `agent` is approved, pinned, and would be spawned. Combined with an extension-supplied argument vector, that is arbitrary code execution (`-c …` or `-e …`) behind an approval that shows only a program name. This is the case the ADR's rule 1 (`launch.rs:9-10`) exists to stop.

For the operator this is low risk today: the program convar is archive-only and the operator is trusted (`delegated_acp.rs` doc comments, `:13-16`). It becomes serious only once an extension can set the arguments.

## Corrections to the earlier version of this report and to the 2026-12-16 passes

- **Doubled `#[test]` at `child_env.rs:183-184` is harmless.** The probe build accepted it. The real defect is the missing attribute on `ambient_keeps_allowlisted_names_and_drops_everything_else` (line 197): rustc warns "function is never used" (log lines 233-235, 2032-2035), and nextest's list does not register it. Fix: delete one `#[test]` at 183-184 and add one at line 196. Not applied here: it is a code change on a shared branch and needs an owner's go-ahead.
- ADR line 47 cites `launch.rs:133`, `:138-139` for the copy gap. Those lines sit in doc comments for `approve_pinned`/`verify`. The actual logic is `launch.rs:172-180` and `:188-196`.
- ADR line 229 says neither 2026-12-16 pass read `child_env.rs`. It is now read in full, and the findings above cover it.

## What would move DEFER to ACCEPT

All five controls are required, because each covers a separate way extension data could weaken the launch. The smallest set that covers them:

1. **One manifest digest** over the program file, the full argument vector, the environment names (after the allowlist), and the `[evidence]` block. `verify()` re-checks the whole manifest before every spawn, closing the argv gap and the `[evidence]` gap together. Unpinned extension argv must be refused, not merged.
2. **Environment floor**: an extension-named variable must be on the allowlist, or be a secret name the operator names explicitly and that is shown in the approval. `with_set` is refused for extension profiles.
3. **Sanitized approval text** rendered from the pinned manifest (argv and env names escaped, control characters stripped, length capped), never from the agent's `tool_call.title`. This lets the operator see `-c` or `-e`.
4. **Interpreter refusal by content, not name**: resolve the `#!` chain and refuse a file whose resolved binary is a known interpreter (hash set, or magic plus behaviour probe). Name matching alone can never close the copy gap. Pin the shebang interpreter in the manifest if it is allowed.
5. **Enforcement canary at first open**: a forbidden write, using the profile's own policy, must be denied before any real session. Its absence is why Grok's fail-open sandbox is only a vendor statement.

Plus regression tests: a renamed `/bin/sh` copy must be refused (the probe in this run is the starting point), and an extension argument that changes the vector must fail the manifest check. Fix the `child_env.rs` test attributes as well.

## What this report does not decide

It does not decide whether an extension may ever supply argv; that is the owner's call under ADR 0043 Q18 (ratification box unticked). It does not verify the Grok, dsh or Devin sandbox claims, which are vendor statements.

## Artifacts

- `docs/research/adr0043-q18-egm/design_critic_report.md` (this file)
- `docs/research/adr0043-q18-egm/remote-probe-excerpt.txt` (verbatim BuildBuddy log lines)
- BuildBuddy invocation: https://app.buildbuddy.io/invocation/0aaa602f-ee31-4ee2-8b18-d56138b161b2
- Full local log: `/tmp/q18-probe.log` (not in repo)
- Not mine, left untouched: `docs/research/adr0043-q18-egm/implementation_readiness_report.md`, `docs/research/adr0053-egm-2026-12-19/`, `FINAL_COMPLETION_SUMMARY.md`
