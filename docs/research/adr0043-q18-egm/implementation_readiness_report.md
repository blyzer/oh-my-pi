# ADR 0043 Q18: implementation-readiness report

**Question.** If the owner ratified Q18 tomorrow (extension data may supply the ACP argument vector), could a slice be built without leaving design decisions to the implementer?

**Verdict: NOT-READY.**

The 2026-11-12 gate (`docs/adr/0043-native-cli-integration.md:218`) names five controls, but only by outcome. It gives no shape for any of them. Two of the five (the enforcement canary and renamed-interpreter detection) need a design choice that cannot be made by reading the code, and the canary may not be feasible as worded. The other three (environment allowlist, digest file set, approval-text sanitization) are close: each needs a short addendum, not research. Ratifying Q18 changes nothing about this; the fix is an ADR 0043 amendment plus a design addendum that make about 30 decisions (listed below) before the first slice starts.

## Scope, method, caveats

- Read: ADR 0043 lines 195-232; `crates/envd/src/acp_client/launch.rs` (406 lines), `executor.rs` (244 lines); `crates/envd/src/child_env.rs` (270 lines); ADR 0085 (Decision D1-D6, Evidence, Implementation gate); and, to judge whether the design specifies what the ADR does not, `docs/design/acp-extension-profiles.md` §1.4-1.7, §2.2, §5.2, Q15, Q16, Q18.
- **Path correction.** The brief names `acp_client/child_env.rs`. The file is `crates/envd/src/child_env.rs`. The 2026-12-16 provisional answer says neither earlier pass read it; this one did.
- Nothing was run. No test was executed. HEAD was `1d6fa157e2`.
- The Rust files were rendered to me as images, so line numbers below are approximate (about +/-3). The ADR's own citations drifted: it cites `launch.rs:36` for `INTERPRETERS`, but the const is near line 42, the name checks in `approve_in` are near 172-180 and `is_interpreter` near 188-197. Re-pin them when the ADR is next edited.
- There is no sibling "design critic" report in `docs/research/adr0043-q18-egm/` (the directory did not exist). This report stands alone.

## What the code does today (as read)

| Area | Today |
|---|---|
| Launch gate | `ApprovedProgram::approve` / `approve_pinned` (`launch.rs`): refuse an interpreter by file name (lowercased, `.exe` stripped, trailing digits and dots trimmed, checked against a 27-name list), resolve a bare name once on `$PATH` to a canonical path, re-check the canonical path's file name (so a symlink to a shell is refused), SHA-256 the file. `verify()` re-hashes just before each spawn. |
| What is pinned | One file. The module doc says so: the `#!` interpreter, any library or data file the agent loads and anything but the named file are not covered, and a renamed copy of an interpreter is not recognised. |
| Arguments | Not part of `ApprovedProgram` at all. `AcpExecutor::new(program, args)` takes them from the caller. |
| Gate is opt-in | `AcpExecutor.launch` is `Option<...>`. With `None` the program is used as named ("direct embedders and tests"). Production built-ins call `ApprovedProgram::approve(&program)` (adopts whatever digest it computes). Only Codex uses `approve_pinned`. |
| Probe | `probe()` spawns the program and kills it. The comment says "zero-argument"; the code passes `self.args`. So probe runs the full argument vector (after the launch gate) with no canary in front of it. |
| Open | `open()` goes spawn, then `handshake`; nothing between. No canary. ACP has no sandbox parameter; the only policy is `DelegatedPolicy::STRICTEST`; isolation is just `ChildTree` teardown. |
| Environment | `ChildEnv::ambient()` = 19 fixed names (`PATH HOME USER LOGNAME SHELL TMPDIR TEMP TMP LANG TERM COLORTERM NO_COLOR SYSTEMROOT WINDIR COMSPEC PATHEXT USERPROFILE APPDATA LOCALAPPDATA`) plus `LC_*`, minus anything containing one of 7 secret markers (`TOKEN SECRET PASSWORD PASSWD API_KEY PRIVATE_KEY CREDENTIAL`). `with_inherited(names)` copies named parent variables and does **not** apply the secret check (a test pins this: `ANTHROPIC_API_KEY` is inherited when named). `with_set` writes any name and any value, last. No rule refuses `OMP_*`, loader-injection names, or `PATH` overrides. |

## Decisions the implementer would still have to make

Key: **Y** = ADR 0043 (or the design it points to) specifies it; **P** = partly; **N** = not specified. "ADR" means ADR 0043 lines 195-232 unless a design section is named. Recommendations are mine and are not decisions.

### 1. Enforcement canary ("a forbidden write must be denied", ADR line 218)

Nothing exists in code. The only text is the one clause.

| # | Decision | Specified? | Note |
|---|---|---|---|
| C1 | What is the "forbidden write": which path, which scratch location, what is written | N | |
| C2 | **Who attempts the write.** ACP sends no client capabilities (design §1.4), so core cannot ask the agent to write through the host. The agent must write with its own tools, which means a prompt turn: a model call, a login, cost, nondeterminism. A vendor-supplied self-test mode would avoid that but is a new contract | N | Feasibility, not wording. Needs a spike before any slice |
| C3 | What policy the canary asserts. `STRICTEST` is the only mappable policy; is the assertion "no write outside workdir", "no write at all", "no network"? | N | |
| C4 | "First open": first per approval digest, per process, per session, per machine? Where the verdict is stored and what invalidates it (digest change, CLI version change) | N | |
| C5 | Failure semantics: typed error, error code, does it block `probe` too. Vendors that document fail-open (Grok, `delegated_acp.rs:21-32`) cannot pass; is there an operator waiver, and does it show on the approval screen | N | A waiver contradicts "core cannot enforce, so check" |
| C6 | Time and cost budget, offline behaviour, and the CI test double | N | |
| C7 | Cleanup, and what happens when the write succeeds (the canary has already done the harm it tests for) | N | |
| C8 | Whether `probe()` counts as an open (it already spawns with full args, see above) | N | |
| C9 | Naming. ADR 0085 N1-N3 use "canary" for a planted *credential* that must be absent from every sink. That is a secrecy test, not an enforcement test. Do not reuse the word unqualified | N | |

### 2. Environment allowlist ("an allowlist, not a name denylist")

Partly in code. The base is already an allowlist (intersected with the secret check). What is missing is the rule for names that come from extension data.

| # | Decision | Specified? | Note |
|---|---|---|---|
| E1 | Is the existing 19-name list the allowlist, or does it shrink (`PATH`, `SHELL`, `HOME`, `USERPROFILE`, `APPDATA`...) | N | The provisional answer says "partial" without saying what is missing |
| E2 | Names from `[env].inherit`. Design §1.4 and P3b: refuse `OMP_*` and secret-looking names. That is a **denylist on extension-supplied names**, which is the thing the ADR says it does not want. A closed list in core would put vendor names (`DSH_HOME`) in core and break the no-vendor-strings lint (design §5.3). So "allowlist" can only mean "names the operator sees and approves". The ADR must say that satisfies the gate | P | Conflicting wording between ADR and design |
| E3 | Names and values from `[env].set`. No rule at all. Loader and option injection: `LD_PRELOAD`, `LD_LIBRARY_PATH`, `DYLD_*`, `NODE_OPTIONS`, `PYTHONPATH`, `PYTHONSTARTUP`, `BASH_ENV`, `ENV`, `PERL5OPT`, `RUBYOPT`, `JAVA_TOOL_OPTIONS`, `PATH` | N | Largest single gap in this section |
| E4 | Is the 7-marker `SECRET_MARKERS` list enough for the inherit refusal (misses `AUTH`, `BEARER`, `COOKIE`, `SESSION`, `DSN`, bare `KEY`, `PAT`) | N | Design reuses `is_secret_name` as is |
| E5 | Case rules on Windows (names are case-insensitive; the check uppercases but `with_set` keys are case-sensitive in a `BTreeMap`) | N | Minor |
| E6 | Scope: ACP executor only. Codex and `exthost/spawn.rs` use `ChildEnv::ambient()` themselves | P | ADR keeps the Codex exception |
| E7 | Conflict: the executor docs say a profile that needs the user's login names those variables with `with_inherited`; design §1.4 refuses secret-looking inherit "with no override". A Claude profile that needs an API key variable is blocked | N | Decide whether any such profile is in v1 |

Useful existing material: the test pattern in `child_env.rs` that spawns `env` with a sentinel token set in the parent and checks the child's output (ADR 0085 N2 uses the same shape). It can carry the new tests.

### 3. Digest: which files it covers ("every file the launch names and the `[evidence]` block")

| # | Decision | Specified? | Note |
|---|---|---|---|
| G1 | What "names": the program; the `#!` interpreter target; arguments that are paths; files named in env values (`--require`, config); module trees. And how "is a path" is decided: a declared `files` list in the manifest, a heuristic on args, or a recursive hash of the extension root | P | The precedent is the plugin-command digest, which hashes every plugin-root file the launch names (`crates/ext/src/plugin_command.rs`, `crates/ext/README.md:59-69`). The design cites it but its key hashes only the program bytes plus manifest fields |
| G2 | `[evidence]`: design §1.5's key list (`args env session auth policy capability_claims params` names, extension id and version, profile id, program path, program bytes) **does not list `[evidence]`**. The ADR gate does. Also: for `evidence.transcripts` hash the path string or the file bytes | N | Spec mismatch |
| G3 | Canonical encoding: length-prefixing, field order, how TOML values are normalised. Design names only the domain tag `omp.delegated-profile.v1`. Without framing, `["a b"]` and `["a","b"]` can collide. Also whether adding fields bumps the tag to `v2` (nothing has shipped, so `v1` may still be reopened) | N | Security-relevant |
| G4 | Verification time. Per open and before each spawn today for the program (`verify()`); extend to every pinned file. Q15 accepted a narrowed hash-then-spawn window for one file; with more files the window grows, and nothing says whether that is acceptable | P | |
| G5 | Symlinks, size cap, a missing file at hash time (today `NotFound` maps to `Missing`, other errors to `Unreadable`) | N | Minor |
| G6 | Is `expect_sha256` required for third-party programs or optional (design: "never a source of trust") | P | Interacts with I2(b) |

### 4. Renamed interpreter detection ("refusal of an interpreter as the program")

Code refuses by name only, and says so in its own doc. No test copies an interpreter under another name.

| # | Decision | Specified? | Note |
|---|---|---|---|
| I1 | How a renamed copy is detected at all | N | Provisional answer (d) records the gap; no fix is named |
| I2 | Choice among: (a) hash denylist of known interpreters (brittle across versions); (b) require a positive pin for every third-party program (makes detection moot, shifts trust to the operator; clashes with G6); (c) refuse eval-style flags (`-e -c --eval --exec -m`) in any argument vector (catches `node -e`, not `node bridge.js`); (d) parse `#!` and refuse interpreter targets (**breaks the documented Claude route**: the `claude-agent-acp` bridge is a Node script, ADR table row line 212); (e) banner/argv0 probing (brittle); (f) accept the limit and rely on the canary | N | I recommend (b)+(c) for third-party rows and accept (f) for the first-party migration, but this is a trade-off the owner should make |
| I3 | List contents. 27 names today. Missing wrappers and runtimes: `ts-node`, `tsx`, `npx`, `npm`, `uv`, `uvx`, `java`, `dotnet`, `awk`, `sudo`, `nice`, `nohup`, `timeout`, `setsid`, `stdbuf`, `command`, `exec`, `ssh`, `docker`. The doc comment says "interpreters, shells or trampolines"; `env` and `xargs` are in, the other trampolines are not | N | |
| I4 | Windows shims (`.cmd`, `.bat`, `.ps1`): only `.exe` is stripped, so an npm-style `.cmd` shim is not matched | N | Minor |
| I5 | `agy_acp_server.par` (Antigravity) is a Python archive. Name check will not see it; the digest covers the archive. Add as a test fixture | N | |

### 5. Approval-text sanitization ("sanitized text on the approval screen")

| # | Decision | Specified? | Note |
|---|---|---|---|
| A1 | Which fields: args, env names (set values?), every `[evidence].caveats` string, extension id and version, profile id, program path, `[session]`, `[auth]` | P | Design Q18 cond. 1 lists args, env names and caveats only |
| A2 | The rule: strip, escape, or refuse. Hostile input classes: ESC, CSI, OSC (OSC 52 clipboard, OSC 8 links); C0/C1 controls, NUL, CR (overwrites a line), BEL; bidi overrides and isolates (U+202A-202E, U+2066-2069, U+061C, U+200E/F); zero-width and tag characters (U+200B-200D, U+2060, U+FEFF, U+E0000-E007F); newlines that forge extra approval rows or a fake `[y/N]` prompt; confusables | N | |
| A3 | Display must not differ from what is hashed. The digest is over raw bytes, so lossy sanitization lets two different values look identical. Options: escape visibly and quote every argument with boundaries; or refuse to approve if the value changes under sanitization | N | Recommend refuse-not-elide |
| A4 | Length and count caps. Design P1 has `delegated_profile_rejects_an_argument_over_512_bytes_or_with_nul`; nothing covers caveats, ids, env names, argument count or total size | P | |
| A5 | Rendering surface. Q16 (owner decision 2026-11-16): a subcommand of `omp ext`, prints the full digest input once, no network. Not decided: non-TTY or piped output, TUI, default answer (Q18 says none) | P | |
| A6 | Where it runs: at parse (loader rejects control characters), at render (escape), or both. Recommend both | N | |
| A7 | Test spec: seeded hostile strings, golden render output | N | |

### 6. Cross-cutting

| # | Decision | Specified? | Note |
|---|---|---|---|
| X1 | **Fail-closed construction.** `with_launch` is optional, so an extension-sourced executor built without it spawns unapproved. Design §2.2 and P4 enforce approval in the loader (`unapproved_profile_is_not_registered_and_names_the_digest`), not in the type. Decide whether that is enough | P | Recommend a constructor that cannot be built without an `ApprovedProgram` for extension rows |
| X2 | `probe()` runs the argument vector before any canary; the comment ("zero-argument") and the code (`self.args`) disagree | N | Fix the comment or the code; decide C8 |
| X3 | Version of the manifest and digest if the evidence block and file list are added after P1 ships | N | Folds into G3 |

### What ADR 0085 D3 does and does not give

D3 lists what never leaves the host for a **remote execution backend or its extension** (D1 scopes it to paths A and B composed by `exec_composer.rs`). A local ACP child is out of D1. D3 therefore specifies none of the five controls.

What it offers is reusable pattern: D2 and D5 (a closed allow list; the action env is built, never inherited) match the principle behind E1-E3, and N1-N3 give a tested shape for a sentinel-in-env leak check. It also shows what is **not** protected locally: D3 names `credentials.db`, `<data>/ext/grants.toml` and `omp token` output as host-only. The ACP child runs with the user's privileges and no OMP sandbox (ADR line 218), so nothing in the code prevents a hostile argument vector from having the vendor agent read them. A canary that tests a forbidden write will not catch exfiltration. That is the residual risk the design already states (§1.7); it should be restated in the amendment, not left implicit.

## Per-control readiness

| Control | Code today | Ready to implement after ratification alone? | After an addendum |
|---|---|---|---|
| Enforcement canary | None | No | Not until C2 is answered by a spike |
| Environment allowlist | Base list yes; extension names unfiltered | No | Yes: E1-E7 are short decisions |
| Digest over every named file and `[evidence]` | Program file only | No | Yes: G1-G3 are the substance |
| Interpreter refusal | By name only | No | Needs the owner's choice in I2 (Claude bridge conflict) |
| Sanitized approval text | None | No | Yes: A1-A6 |

## Slices, one PR each, safe order

Design PR names (P1-P10, §5.2) are kept where they apply. Each slice stays under the 400-line rule (§5.1).

0. **S0, docs only: ADR 0043 amendment and design addendum** deciding C1-C9, E1-E7, G1-G6, I1-I5, A1-A7, X1-X3. Blocks everything below. The canary part may instead say "deferred pending spike" and keep Q18 gated on it.
1. **S1: fail-closed construction (X1, X2).** Extension rows cannot make an `AcpExecutor` without an `ApprovedProgram`; fix the `probe()` comment or behaviour. Test with the marker-file pattern already in `launch.rs` (`a_binary_swapped_after_approval...`): an unapproved extension executor never spawns. Independent.
2. **S2: interpreter hardening in `launch.rs` (I1-I5).** Chosen renamed-copy rule, extended list, shebang handling if I2 allows it, and the missing test: copy `/bin/sh` to `agent` and expect `Interpreter`. Independent of the manifest.
3. **S3: `ChildEnv` rules for extension names (E1-E7).** A checked inherit path that returns a refusal instead of copying; a name policy for `set`; tests with the sentinel pattern. This is design P3b's env half. Independent of S2.
4. **S4: approval-text sanitizer (A1-A7).** A pure function in `omp-ext` or the approval module, with property and golden tests. No dependencies; can go beside S2 and S3.
5. **P1 (design): schema and parsing** with the argument and caveat limits from A4 (extends the existing 512-byte and NUL tests).
6. **S5: digest v2 (G1-G6) with P4 approval keyed by digest.** Canonical encoding, file set, `[evidence]`; table-driven test that any field change flips the key. Needs P1 and S0's file-set decision.
7. **S6: multi-file pin in `launch.rs`.** `verify()` re-hashes every pinned file before each spawn. Needs S5.
8. **S7: approval command (Q16) using S4 and S5.** Prints the full digest input once; refuses non-TTY. P8 stays gated on Q12 and Q16.
9. **S8: enforcement canary (C1-C9).** Last, because it is the least defined and needs vendor cooperation or a model call. Must land before any extension-sourced profile with a non-parity argument vector (P10 and anything third-party).
10. **P5-P7 (design): migrate `acp-devin`, `acp-dsh`, `acp-grok`** once S1-S7 are in; Grok cannot pass S8 as written (documented fail-open), so decide C5 before P7.

S1-S4 can be reviewed and merged in any order. S5 and S6 are one decision chain. S8 is the only slice with an unresolved feasibility question.

## What would flip the verdict

- **To READY-TO-ACCEPT-AFTER-FIXES:** land S0 with every N above answered, and replace the canary with either a spike result that shows a deterministic test is possible or an explicit owner decision to defer the canary and gate only extension rows that carry non-parity arguments.
- **To READY:** S0 plus the three small items (E3, G2, A2) that are currently contradictions or silences rather than choices.

## Counts

37 decisions listed (C1-C9, E1-E7, G1-G6, I1-I5, A1-A7, X1-X3): Y 0, P 9, N 28. No control is fully specified by the ADR. The design supplies partial answers for the environment rule (P3b), the digest key (§1.5), the approval command (Q16) and the argument cap (P1), none of which reach the five controls as the gate words them.
