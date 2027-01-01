# 0035. Language choice is architecture; Rust for the engine

Status: accepted
Date: 2026-09-02
Area: stack

## Context

A large share of the implementation is produced by agents trained on the defaults and pathologies
of each ecosystem. Language choice therefore decides how much friction the codebase puts between
the architecture in 0001–0034 and the next "helpful" local exception.

The evidence is an experiment anyone can repeat: give Claude the same widget prompt targeting macOS
(Swift) and Linux (Qt/JS). The first returns a glassmorphic widget that looks native; the second
returns a rectangle with overlapping elements. Better prompting narrows the gap but never closes
it. The cause is not that Swift contains taste. Defaults, standard libraries, canonical project
shapes, compiler feedback, and ecosystem conventions act as a prior for generated code. A language
that permits twenty equally normal local styles asks the model to make twenty decisions before it
reaches the product problem.

TypeScript is the extreme case: it always ends up becoming *your* language. The unforced choices a
project has to make before writing anything include:

- `camelCase` or `snake_case`; `Buffer` or `Uint8Array`; `Array<T>` or `T[]`
- Zod or Typebox; TypeScript or JSDoc; ESM or CJS (`.js`, `.mjs`, `.cjs`, `.ejs`)
- classes, plain objects, or `new function()`; `private foo` or `#foo`
- default exports or named; star re-exports or enumerated
- `module/index.ts` or `module.ts`; `const x = () =>` or `function x()`
- `function x(args)` or `function x(...args)`, and then `any[]` or `unknown[]`
- `const X = 1`, `enum E { X = 1 }`, or `const enum E { X = 1 }`
- 200-line generics or none at all

Faced with these, a junior — or an agent — takes the shortest path: roll an `isRecord` instead
of choosing a schema library, union the types instead of writing a generic, specialize with a
`typeof` branch instead of making one path correct for both types, skip classes because "it's just
objects and prototypes". The same agent can find Linux 0-days; the problem is the prior, not the
capability, so waiting for *the right model* or *the right code-quality tool* is not a plan.

The author's general expectation is that Go wins this argument for most software (compile speed,
cross-compilation ease, and the WASM GC proposal), for the same reasons Swift wins at design. A
harness engine has systems requirements — in-process bash interpreter, embedded CPython, one-pass
renderer, journal replication — that demand a lower-level language, so the choice is Rust.

Rust has known steering costs with agents: they allocate copies rather than deal with intricate
borrows, and they pass errors as strings instead of using `thiserror`. Against that, `std` plus
the `serde` ecosystem covers most of what the engine needs, and the compiler provides a substantial
amount of safety for free.

## Decision

1. The engine — every crate under `crates/` — MUST be Rust. TypeScript is permitted only where
   frontend interop forces it (a browser or editor host that cannot be reached otherwise), and
   never as an engine, plugin, or extension runtime.
2. The known agent shortcuts MUST be codified as mechanical discipline, not left to model quality:
   - errors are `thiserror` enums with typed `#[source]`/`#[from]` inner errors; string-payload
     variants and formatted error messages inside libraries are rejected;
   - borrowing is the default; owned `String`/`Vec` on a hot path needs the workspace's
     small/shared replacements or a justification;
   - enum/string tables derive from `strum`, never hand-written `match`;
   - every public symbol is documented; `#[allow]` carries a reason.
   These rules live in `AGENTS.md` (loaded into every agent's context) and in
   `[workspace.lints]`, so a violation is a compiler warning or a reviewer-reject, not a hope.
3. Style choices the language leaves open (formatting, import order, module layout) MUST be fixed
   once at the workspace level. A second convention beside an existing one is prohibited (0002).
4. The toolchain is pinned. Nightly-dependent APIs are used deliberately and NEVER redesigned
   around stable.

## Consequences

- Agent-generated code lands with the same shape as human-written code: the prior is the
  compiler and the lint set, not the model's training distribution.
- Every crate inherits the same `deny` on `correctness`/`suspicious`, `warn` on
  `pedantic`/`nursery`/`perf`, and the synchronization `disallowed_*` policy; a crate cannot opt
  into a looser dialect.
- Prohibited: a JS/TS plugin runtime inside the engine (0036), stringly-typed errors, hand-rolled
  `Display` tables, ad-hoc copies where a borrow lifetime already permits.
- Cost accepted: Rust's borrow discipline makes agents slower on first attempt and requires
  steering; clippy `pedantic` produces warnings that must be addressed or explicitly allowed.
  Compile times are worse than Go's would be. Cross-compilation for sandboxes and remote workers
  is more work than a Go toolchain would need.
- Cost accepted: the small set of project-local agent tooling that must drive PTYs or WASM
  terminal emulators from a scripting runtime stays in TypeScript under Bun, outside `crates/`.

## Status in omp

**Status: Partially implemented.** The engine is Rust with workspace lints and a pinned toolchain. Error-type discipline is now enforced as a ratchet: it cannot grow, and the identifying-fact payload migrations have landed and the last counted site is migrated (see the 2026-12-21 amendment); `error-str-payload` now has no entry in the baseline, so every crate's ceiling is zero. Allocation discipline still depends on review. (Verified 2026-10-24 against `omp2` at `18632a3ebe`; ratchet ceilings re-read 2026-11-30 at `cd3e2ffd6e`.)

- Baseline: every crate under `crates/` is Rust; `[workspace.lints]` in `Cargo.toml` (`missing_docs`, `allow_attributes_without_reason`), `clippy.toml` disallow lists, `rustfmt.toml`, pinned `rust-toolchain.toml`; `tools/lintx` for path rules.
- Audit 2026-12-26 (by reading code, not run): `tools/lintx` was listed here as also checking model-name conditionals. It does not: those lints are scoped to `crates/inference/src` (`tools/lintx/src/lints/model_name.rs:41`), which does not exist.
- Rule 2, typed `#[source]` errors and no string-payload variants: the owner chose mechanical enforcement. `tools/lintx` now has two counted rules, `error-str-payload` (an `#[error]` variant or struct whose only field is a `Str`/`String`/`&str`, or a catch-all-named one such as `reason`) and `error-format` (`.to_string()` or `format!`/`sf!`/`fmts!` on a value bound as an error by `map_err`, `or_else`, `unwrap_or_else`, `inspect_err`, `map_or_else`, or an `Err(e)` arm or `if let`). Exact definitions, scope (test code excluded) and the `// lintx-allow: <rule> <reason>` escape for a genuine render-once boundary are in `tools/lintx/README.md`.
- Current counts: `tools/lintx/baselines/error-formatting.toml` is the authority; the figures in this section are dated snapshots, not live totals.
- The ratchet: `just lintx-ratchet` (also in `just lint`, and the CI job `Error-formatting ratchet (lintx)`) counts both rules per crate and fails when a crate's count is above `tools/lintx/baselines/error-formatting.toml`. `just lintx-ratchet-update` lowers the file after a migration and refuses to raise any count. New violations are blocked; old ones migrate when the code is touched.
- Numbers when the baseline was generated (2026-10-05): 245 `error-str-payload` sites (largest: `envd` 78, `shell-builtins` 35, `shell` 27, `tools` 27, `app` 14) and 1042 `error-format` sites (largest: `envd` 309, `shell-builtins` 184, `app` 86, `desktop` 86, `tools` 79, `chat` 69, `ai` 66). These are not comparable with the earlier estimate of about 175 variants and about 700 call sites, which was a text grep: the rules here also count record catch-alls, structs, and `format!`/`sf!` sites, and skip test code. Some tuple payloads are identifiers rather than stringified errors, so the first count is an upper bound.
- The 2026-10-24 burn-down (PRs #391–#401, starting from 244/1040 on `05318807a2`) migrated every classifiable payload site: `error-str-payload` fell to 119 and `error-format` to 1037, both verified by a full-crate ratchet on the merged tree. Identifying-fact tuple payloads became named record fields with Display text unchanged; two `app` variants gained typed `#[from]` sources outright. What remains in the payload count is (a) `tools`' serialized fault types (18 variants across 10 `Fault` types), which since 2026-11-30 carry a per-variant `// lintx-allow: error-str-payload` comment instead of waiting on a ruling: the owner asked to proceed, the exception stays visible at each site, and the rule still counts everything else, and (b) stringified-diagnostic variants whose honest fix is carrying typed `#[source]` errors (largest on 2026-10-24: `envd` 55, uutils-ported `Message` variants in `shell`/`shell-builtins`, serve's tonic `Status` conversions, rpc's fan-out strings, audio's `Result<_, String>` plumbing, and `env::ClientError::InvalidEnvPath`, whose constructors feed error text into a path-shaped slot).
- Ceilings on 2026-11-30 (`omp2` at `cd3e2ffd6e`), read from `tools/lintx/baselines/error-formatting.toml` and then counted: the CI job `Error-formatting ratchet (lintx)` (run 46553084652, `omp2` at `7667c71f95`) found `error-str-payload` open and `error-format` passing at its ceiling of zero: `error-str-payload` 59 (`envd` 46, `tools` 6, `grep` 3, `exec` 2, `core` 1, `tool` 1); `error-format` has no section, which `tools/lintx/README.md` defines as a ceiling of zero. The file listed only `tools = 10` for `error-format` by 2026-10-25 (`e0f50c4b7f`), so the 1037 quoted above for 2026-10-24 does not match it; the file is the authority.
- Closed 2026-12-21 (see the amendment below): the counted remainder is migrated to zero. Decision 2026-12-10 (PR #954): the six `tools` sites that `envd` constructs or matches (`WebError::{InvalidUrl, Request, Decode, Render}`, `EditRepairError::Completion`, `write::backends::Fault::Message`) and the `core` `ParseError::Custom` serde boundary are genuine boundaries. Each carries a `// lintx-allow: error-str-payload boundary: <reason>` marker and keeps its derives, so `envd` needs no change for them. The ratchet makes no claim that the other legacy sites are acceptable.
- Strum-derived enum/string tables and allocation replacements were not audited here.

## References

- The Harness Playbook, "The stack" — "Language choice is architecture", "TypeScript becomes your
  language"
- 0002 (one owner per hard problem; no second convention), 0036 (why the extension language is
  Python, not TypeScript), 0028 (in-process bash interpreter as a systems requirement)
- `Cargo.toml` `[workspace.lints]`, `rust-toolchain.toml`, `AGENTS.md` "Composition/errors/state",
  "Allocation Discipline"
- Prior art named by the post: Swift/macOS design consistency, EffectJS, Go and the WASM GC
  proposal, `thiserror`, `serde`

## Amendment (2026-12-16)

The `error-str-payload` ceilings quoted in "Status in omp" (59 on 2026-11-30: `envd` 46, `tools` 6, `grep` 3, `exec` 2, `core` 1, `tool` 1) are superseded. `tools/lintx/baselines/error-formatting.toml:6-8` now holds `envd = 35` and `grep = 1` (36 in total); `tools`, `exec`, `core` and `tool` have no entry, so their ceiling is zero. `error-format` still has no section (ceiling 0). Reductions after 2026-11-30: PR #954 (`1aae3801e9`, `exec` to 0, `grep` to 1, and the seven boundary sites below); PR #962 (`9a031f909f`) and PR #976 (`7d8f20b83b`), which lowered `envd`. The seven owner-allowed boundary sites each carry `// lintx-allow: error-str-payload boundary`: `crates/tools/src/write/backends.rs:31`, `crates/tools/src/read/web/types.rs:193`, `:197`, `:215`, `:219`, `crates/tools/src/edit/observer.rs:91` and `crates/core/src/slopjson/error.rs:56`. The 2026-12-10 owner decision text above is otherwise accurate. Status stays Partially implemented: 36 counted sites remain, 35 of them in `envd`.

## Amendment (2026-12-16): enum-table ratchet

- Council ruling (2026-12-16, under owner delegation). The strum-table rule ("enum/string tables derive from `strum`, never hand-written `match`"; line 59 above) gets the same mechanical enforcement as the error rules. The CI job `Error-formatting ratchet (lintx)` gains a second baseline, `tools/lintx/baselines/enum-tables.toml`, with the same can-only-lower semantics: per-crate counts, a rise fails, `just lintx-enum-tables-update` refuses to raise. The job keeps its name.
- Counted: hand-written enum↔string `match` tables, as `enum-str-table` (any table) and `enum-display-table` (a table in `fn fmt` of an `impl Display`). Allowed, not a strum migration: data keyed by an enum that is glyphs or SQL (class (b) in `docs/research/adr0035-enum-tables-audit.md`). A table that is not a strum candidate may carry `// lintx-allow: enum-str-table <reason>`.
- This supersedes "Strum-derived enum/string tables ... were not audited here" in "Status in omp": `docs/research/adr0035-enum-tables-audit.md` classifies the existing tables and `Display` impls at `origin/omp2@40925322f5` and records the expected baseline. Allocation replacements remain unaudited.
- The lint and baseline are written (`tools/lintx/src/lints/enum_table.rs`, `RuleSet` in `tools/lintx/src/ratchet.rs`), but lintx has not been built or run on them. Until the CI job has run once, `enum-tables.toml` is the audit's classification, not a counted ceiling.

## Implementation note (2026-12-31): Linux zbus executor exception

Source-checked at merged `omp2` commit `d369a95751e1f87a04fd0a3388c03f487dc122b9`, including merge `617de3d2a2`.
This records implementation evidence only. The decision, policy and Partially implemented status above are unchanged.

- **Compile-time exception, not another runtime choice.** The AT-SPI dependency family enables `zbus/async-io`;
  Cargo feature unification cannot subtract it. That compiles the fallback executor even though production
  connections use Tokio. Merely finding `async-io` in the Linux dependency graph is not evidence that it runs.
- **Bounded guard.** `scripts/check-async-executors.py` permits only `atspi`, `atspi-common`, `atspi-connection` and
  `atspi-proxies` to request that feature (or zbus defaults). It rejects new requesters, obsolete allowlist entries,
  disallowed executor dependencies and the named alternative runtimes, including zbus 6's `zruntime`.
  It checks both Linux target graphs and is wired into `justfile` and `.github/workflows/ci.yml`.
- **Production path.** `ActorAx::init` (`crates/desktop/src/linux/ax.rs:55-67`) constructs the accessibility
  connection inside its current-thread Tokio runtime. With both backends enabled, zbus selects Tokio when a
  Tokio runtime is active; building an async connection outside one can start its own driver thread.
- **Other caller.** Linux evidence-key storage uses the blocking API on a scoped thread
  (`crates/driver/src/adw/key_provider/secret_service.rs:44-64`). The workspace enables zbus's `blocking-api` and
  `tokio`, without defaults (`Cargo.toml`). In locked zbus 5.19.0, blocking `Builder::build` calls
  `utils::block_on`, which enters a shared Tokio runtime. The scoped thread alone is not the runtime guarantee.
- **Runtime proof scope.** `crates/desktop/tests/zbus_runtime.rs::a_connection_built_inside_tokio_starts_no_async_io_thread`
  builds Linux peer-to-peer connections under Tokio and checks `/proc/self/task` for fallback driver threads.
  Its outside-Tokio control must start such threads, so the detector is load-bearing. This is not a live AT-SPI
  session or Secret Service integration test, nor a proof about every possible connection caller.

Verification here: `python3 scripts/test_check_async_executors.py` exited 0 (9 tests);
`python3 scripts/check-async-executors.py` exited 0 for both Linux graphs. No Rust build, Linux runtime test or live
D-Bus integration test was rerun. The graph guard alone does not prove runtime executor selection.

## Amendment (2026-12-21): `error-str-payload` reaches zero
- **Result.** `tools/lintx/baselines/error-formatting.toml` has no `[error-str-payload]` section, so every crate's ceiling is zero; `just lintx-ratchet` exits 0 and prints no `error-str-payload` line. The counted history in `envd` was 29 (`36f29f4a0f`, 2026-12-16), 18 (`49673698b4`), 10 (`9c9a98252e`), 1 (`77448bddc8`, 2026-12-17), then 0 in this change. `grep` left the baseline at `77448bddc8`.
- **The last site.** `ExtHostError::Protocol(Str)` (`crates/envd/src/worker.rs`) was built at 41 literal `sf!` sites and at 28 sites that flattened a real error into text (25 through `.map_err(ExtHostError::protocol)` and 3 through direct calls; two further direct calls carried fixed FREEZE messages). The helper `ExtHostError::protocol(cause)` is removed.
- **What replaced it.**
  - `Protocol` now wraps a typed `ProtocolViolation`, which holds ten unit-only category enums (`ArgsCommittedViolation`, `InvocationViolation`, `AvailabilityViolation`, `HostCompositionViolation`, `RegisteredToolViolation`, `SealedEvidenceViolation`, `CompletionViolation`, `ServiceViolation`, `ResourceViolation`, `FreezeViolation`) plus three record variants whose fields are identifying facts (`ToolStreamsArgs { tool }`, `NoPythonSite { extension }`, `NoDataSocket { extension }`). No variant carries free text.
  - The 28 flattened real errors became thirteen `#[source]` variants, one per source type: `Spawn`, `Restart`, `ControlRuntime`, `ControlProtocol`, `ControlComposition`, `Quota`, `Service`, `Policy`, `SealedEvidenceInvalid`, `SchemeFold`, `Lifecycle`, `Blob` and `Json`.
  - Three boundary variants take text the worker or supervisor rendered in another process: `Completion { reason }` and `Aborted { kind, reason }` (each with `// lintx-allow: error-str-payload boundary:` and a reason) and the fixed-fact `DeviceProtocolRejected`. `Aborted` now carries the typed `ExtHostAbortKind` that the string form dropped.
- **Rendered text is unchanged.** Every `ProtocolViolation` message equals the string its call site produced before; `protocol_violations_render_their_original_text` checks all 42 cases against the pre-change inventory and was mutation-checked (a one-character change fails it).
- **One observable change.** A registry freeze that times out now returns `ExtHostError::ControlRuntime(ControlRuntimeError::Dispatch(DispatchError::Deadline))`, not `Protocol(..)`, because the typed deadline is no longer flattened. Only tests matched `Protocol(_)`; `freeze_deadline_is_the_configured_budget` and three sibling tests now assert the exact variant.
- **Evidence (local, 2026-12-21).** `just lintx-ratchet` exit 0; `cargo test -p omp-envd --lib` 1549 passed, 0 failed, 2 ignored; `omp-app`, `omp-driver` and `omp-e2e` test targets compile; `rustfmt --check` clean for the two changed Rust files. Not yet run: CI. The `Verified:` seal in `STATUS.md` still cites the 2026-11-30 run until CI re-checks the merged tree.
- **What this does not claim.** `error-format` was already at zero and is unchanged. The ratchet counts a shape, not quality: it cannot tell a useful variant from a renamed string, which is why the new variants carry no text. A zero ceiling is not a zero count of string-payload variants: `lintx-allow: error-str-payload` markers exempt a site from the count, and there were 57 in `crates` on 2026-12-21 (the seven PR #954 sites, the two added here, and others this change did not audit). They are exceptions, not typed redesigns, and a reviewer should read the markers, not only the ratchet.
