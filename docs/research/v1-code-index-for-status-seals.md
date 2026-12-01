# Can a code index re-check STATUS.md seals?

Scope: whether OMP v1 (TypeScript `can1357/oh-my-pi`) or omp2's own existing pieces can answer "is ADR X built?" from an index or IR, without a new crate, without breaking the build and without slowing it. Written 2026-12-01.
omp2 pin: `origin/omp2@09df9f785f` (worktree `/private/tmp/omp-v1-code-index-research`).
Upstream pin: `can1357/oh-my-pi@b55cd1bb66`, tag `v19.2.1` (2026-11-25), clone `/Users/enverfrancisco/repositories/omp-v19.2.1`. The second checkout `/Users/enverfrancisco/repositories/omp` is `2843591798` (`v19.0.1-345-g2843591798`, 2026-11-21): it IS an ancestor of `b55cd1bb66`, 1,368 commits behind it [measured: `git merge-base --is-ancestor`, `git rev-list --count`]. It does not matter here: every v1 citation below is read from v19.2.1; I did not diff the older checkout against it [not verified for the cited files].

Evidence labels: **[measured]** = a command I ran, output stated; **[read from source]** = read from source or docs at the cited `path:line`; **[not verified]** = not run, not cited, or rests on a missing grep hit. No Rust was compiled or run, no `rust-analyzer` was started, and the `omp-kb` binary was not built or run.

Path bases. Paths in section 2.1 are v1 paths: relative to `packages/coding-agent/src/` for `lsp/`, `tools/`, `prompts/` and `daemon/`, and to the v1 clone root for `crates/` and `docs/`. Where a path exists in both trees, the v1 file is meant, and `omp2` paths in that section are written `crates/...` and resolve to the omp2 worktree when v1 lacks them. Every other path is relative to the omp2 worktree root, and ADR and STATUS paths to `docs/adr/`.

## Answer in brief

- No mechanism that answers from an index can seal most rows by itself. Of 81 rows, 37 (46%) need only existence or wiring facts (classes a+b); 44 need a run, a test or an owner (c+d). The honest range is 24 to 46 rows once borderline calls are flipped [measured counts of a judgment classification, section 2.4].
- 62 of 81 rows name neither a repo path nor a qualified symbol in their Status or Gap text. Every class-a row and 10 of 14 class-b rows are in that group. Whatever the mechanism, the seal itself has to carry the key (`paths:` and, optionally, symbols). The index cannot supply it [measured, regex counts, approximate].
- The smallest thing that re-checks a seal without an agent reading code: add `paths:` to the seal and a stdlib-Python staleness check beside `scripts/check-adr-bookkeeping.py`. It runs `git diff --name-only <sha>..HEAD -- <paths>` (0.09 to 0.17 s per query [measured]). No crate, no cargo, cannot touch the compile.
- `omp kb` (exists, no new crate) is not a good seal re-check: any new commit flips its `stale` flag [read from source], a missing producer silently downgrades to a weaker index [read from source], and its SCIP path runs cargo metadata and build scripts [read from source]. The checked-in AST index is already 11.5% drifted [measured].

- **Is there a v1 equivalent of a knowledge base with SCIP? No, neither in v1 core nor in the v1 extensions installed on this machine, though Fabric's `codemap` gives a Tier-1-like symbol index on demand without a stored artifact.** v1 answers live and on demand (`lsp` through a per-project daemon that keeps servers warm, `ast_grep`). The closest installed things are Fabric's `codemap` (an on-demand, budgeted symbol index plus a git co-change ranking, nothing persisted) and pi-lens's lexical word index; neither is a symbol and reference graph [measured; section 2.5].

## 1. Study

STATUS.md has one row per ADR (81 rows, ADRs 0001 to 0081) saying how far it is built. A new seal ends a Gap cell with `Verified: <check>, <verdict>, <commit>, <date>; re-check: <commands>` [read from source: `docs/adr/STATUS.md:15`]. Only the ADR 0035 row is sealed [measured: `grep 'Verified:'` over the table finds 0035 only; row at `STATUS.md:56`]. Its re-check is a CI job log lookup. The ledger rule is `AGENTS.md:623-638` ("Docs Ledgers"). The table header is itself stale: it was verified 2026-10-04 at `083b38fe7d`, and 2,120 commits and 1,408 files changed under `crates/` have changed since [measured: `git rev-list --count 083b38fe7d..HEAD`, `git diff --name-only 083b38fe7d..HEAD -- crates`]. The owner wants to know whether a code index can supply the seal's re-check automatically.

## 2. Inventory

### 2.1 OMP v1 (v19.2.1) capabilities relevant to code facts

- **`lsp` tool.** Actions: diagnostics, definition, references, hover, symbols, rename, rename_file, code_actions, type_definition, implementation, status, reload, capabilities, request [read from source: `packages/coding-agent/src/lsp/types.ts:9-24`]. LSP method map: definition, implementation, references and documentSymbol at `lsp/tool.ts:193-199`; workspace symbol search via `workspace/symbol` at `lsp/tool.ts:1232-1272`; `references` case at `lsp/tool.ts:1573`. References are positional: `file` is required, `symbol` narrows the position [read from source: `docs/tools/lsp.md:128-134`].
- **How servers start and warm.** `lsp.lazy` (default true: start on first use), `lsp.shared` (default true: start through the per-project daemon broker; a released server stays warm only "while another omp instance in the project is running"), `lsp.requestTimeout` (default 10 s) [read from source: `lsp/settings.ts`]. Client cache key is command, cwd, args, init options, settings, language id; only shared servers that finish the handshake stay warm [read from source: `docs/tools/lsp.md:60-61`]. Daemon module: one unit per server process, scoped to the project cwd, handed to a new client only while no session is attached [read from source: `daemon/modules/lsp.ts:1-14`].
- **Timeouts.** Call default 20 s, min 5, max 300 [read from source: `tools/tool-timeouts.ts:17`]. rust-analyzer workspace-ready poll 5 s (`lsp/client.ts:1354`), project-load fallback 15 s (`lsp/client.ts:1436`), warmup initialize 5 s (`lsp/client.ts:1351`), default request 30 s (`lsp/client.ts:2657`), idle open-document close 5 min (`lsp/client.ts:1897`), init-failure backoff 3 min (`lsp/client.ts:108`). On timeout the tool errors with "The server may still be indexing" [read from source: `lsp/tool.ts:374`]. It does not return an empty result.
- **rust-analyzer config.** `lsp/defaults.json:2-20`: `checkOnSave: false`, root markers `Cargo.toml` and `rust-analyzer.toml`.
- **Persistent index?** None found. Strict greps at `b55cd1bb66` over `packages`, `crates`, `docs` (excluding node_modules and CHANGELOG) for `\bscip\b` (0 hits), `ctags` (unrelated shell and watch files only), `symbolIndex|symbol index`, `codeIndex|code index` [measured, absence only; not proof]. SQLite stores exist but hold other data: autoresearch, commit cache, predict, daemon store, judgment cache, MCP host store, memories, mnemopi, startup cache [read from source: `grep -l 'bun:sqlite'`]. So every v1 reference query is answered by a language server holding its index in memory: **cold = spawn plus workspace load, warm = same process kept alive by the broker**. Cold and warm latency on omp2's workspace is [not verified]; see section 5.
- **`ast_grep` / `ast_edit`.** Per-call, path-scoped structural search; reports `parseErrors` and `limitReached` [read from source: `tools/ast-grep.ts:85-138`]; the prompt says the loosest existence check is `pat: "<name>"` on a narrow path [read from source: `prompts/tools/ast-grep.md`]. Native side `crates/ast` (`omp-ast`): an in-process, content-addressed LRU tree cache "never leaves the process" (`parse_cache.rs:1-45`; its quoted 13.5 ms for an 81 KB TS file is upstream's measurement, not mine), `outline.rs` (symbol outlines), `crates/ast/src/summary.rs`. Nothing is persisted.
- **grep / find / search.** `tools/grep.ts`, `tools/glob.ts`, `find` under `tools/` [read from source: directory listing]. Text tools; no index.
- **Other natives.** `packages/natives/native` exposes clipboard, desktop, file-poll, path, sqlite-locks, vcs; `crates/` has ast, builtins, diff, edit, iso, natives, predict, shell, vcs, vendor, vfs, voice, xfs [read from source]. `crates/predict` is word completion. No symbol or reference index crate.
- **`hashline` (the open question).** In v1 it is an edit and read anchoring format: files are shown with a header `[path#TAG]` carrying a 4-hex-character content tag (`tools/hashline-format.ts:1-18`, imported by `tools/read.ts`). It is not an index. Whether the edit side refuses a stale tag is [not verified]. I read only the format header.
- **omp2 already ports all of this** [read from source]: `crates/tools/src/lsp/` (actions, navigation, refactor, symbol), `crates/tools/src/ast_grep.rs`, `crates/tools/src/ast_edit.rs`, `crates/tools/src/grep.rs`; and omp2's `crates/ast` has `crates/ast/src/symbol.rs` where v1 has `outline.rs`.

### 2.2 What `omp kb` / `omp-kb` actually answers (omp2@09df9f785f)

- **Surface.** `omp kb update | query <symbol> [--live] | refresh <paths>` (`crates/app/src/kb_cmd.rs:12-82`; registered `crates/app/src/cli.rs:1231,3362`) and a standalone `omp-kb` bin (`crates/kb/src/main.rs`). Only dependent crate is `crates/app` (`crates/app/Cargo.toml:96`; confirmed by ADR 0060:30). ADR 0079 (a query surface for agents) is Proposed, not built [read from source: `docs/adr/0079-shared-code-index-and-query-result.md:3,20`]. So the re-check today is a shell call to a built `omp` binary, and a cold `cargo run --bin omp` build time is a gate [read from source: `AGENTS.md:582`].
- **What `query` returns.** One JSON object: `{source, stale, revision, fingerprint, query, miss, results[]}`, each result `{symbol, name, resolution, definitions, references, implementations, callers, callees}` [read from source: `crates/kb/src/graph.rs:102-123`]. So: definitions, references, implementations, callers and callees. Matching is exact on display name or exact SCIP id, no qualification, so `update` or `run` returns every symbol with that name (`graph.rs:587-589`; ADR 0060:30). Locations are `{path, line, column}` only (`graph.rs:24-29`): no test versus non-test marker, so "has a non-test caller" can only be approximated by path filtering and misses inline `#[cfg(test)]` modules.
- **Producers.** `rust-analyzer scip <root> --exclude-vendored-libraries --num-threads 2` (when `Cargo.toml` or `rust-project.json` is at the root; env `RUST_ANALYZER`), `scip-typescript`, `scip-python` (`crates/kb/src/producer.rs:55-80`). Files no producer covered get a tree-sitter "syntactic" pass: function and type declarations, `call_expression|call` edges, impls; files over 1 MiB are skipped silently (`crates/kb/src/graph/syntax.rs:10-30,174-199`).
- **Freshness.** Snapshot is `{revision, fingerprint, files}` with derived `PartialEq` (`crates/kb/src/store.rs:19-24`); fingerprint is SHA-256 (`crates/core/src/hash32.rs:15,239`) over a path-to-file-hash map for `git ls-files --cached --others --exclude-standard` (`crates/kb/src/store.rs:110-135`). `stale` = `refresh.pending` exists OR a fresh snapshot differs (`crates/kb/src/store.rs:137-140`), so **a new commit changes `revision` and makes the index stale even when no file changed**, and so does any untracked non-ignored file. [read from source; not run.] A stale or missing-symbol query is not an error: it exits 0 with `stale: true` or `miss: true` (`graph.rs:658-666`). A missing index is an error: "run omp-kb update first" (`crates/kb/src/store.rs:142-147`).
- **Fails closed?** Partly. Closed: producer exits non-zero → `Error::Producer` (`producer.rs:105`); HEAD or a file moves during a build → errors (`crates/kb/src/store.rs:199-215,227-229`); zero definitions → `NoDefinitions` (`crates/kb/src/store.rs:224-226`); `update` publishes only after `build()` succeeds, keeping the last good bytes (`crates/kb/src/store.rs:277-297`; tests `failed_producer_keeps_previous_bytes` and `failed_refresh_marks_the_last_good_index_stale`, `crates/kb/tests/languages.rs:67,99`). **Open: producer not on PATH → `Run::Absent` (Ok) → `continue` (`producer.rs:106`, `crates/kb/src/store.rs:187-189`) → every file falls to the syntactic pass.** That is labelled `resolution: syntactic`, and `source: "syntactic"` only when ALL results are syntactic (`graph.rs:648-657`); a mixed result still says `indexed`. `refresh` spawns a detached `update` and returns `scheduled: true` without waiting; failures go to `refresh.log` (`crates/kb/src/store.rs:330-354`).
- **Cost.** Per query: one full re-hash of the tree. [measured] this checkout lists 5,096 paths (90.2 MB); read plus SHA-256 of all of them took 2.11, 1.98, 1.89 s in Python (warm page cache), a proxy for the Rust cost [estimate]. A build runs the snapshot three times (`crates/kb/src/store.rs:171,197,227`). SCIP: "tens of minutes / can fail on unclean analysis" [read from source: `docs/knowledge-base/README.md:11,43`; `scripts/knowledge-base/gen-scip.sh` "expect tens of minutes on omp"]; the repo's own kb tests record one SCIP run blocked 58 s in cargo metadata and 84 s in build scripts for ~3 s of analysis, on a shared self-hosted Mac [read from source: `crates/kb/tests/cli.rs:52-60`; a fixture, not omp2, not re-measured]. The tests sandbox `CARGO_HOME` and `CARGO_TARGET_DIR` into `.git` to avoid cargo's package-cache lock and stray `target/` files (`crates/kb/tests/cli.rs:62-72`); production `Producer::run` sets neither (`producer.rs:95-109`).
- **Used by CI?** No. No workflow, `justfile` recipe or script outside `scripts/knowledge-base/` mentions `omp kb`, `omp-kb`, `scip` or `ast-lookup` [measured: `grep` over `.github`, `scripts`, `tools`, `justfile`].
- **Checked-in AST index (tier 1).** `docs/knowledge-base/ast-lookup.json.gz`, 2,503,060 bytes, last regenerated 2026-11-13 (`78cc927b8f`), built by `scripts/knowledge-base/gen-ast-symbols.py` (one `rust-analyzer symbols` per file, thread pool; README claims ~15 to 20 s [read from source; not measured]). [measured] against this worktree: 97,759 keys, 125,746 entries, 1,998 paths; **14,481 entries (11.5%) record a line that no longer holds the symbol name**, in 481 of 1,998 files; 0 indexed paths are gone; 363 of 2,361 tracked `.rs` files under `crates/` are not in it. Example: `Store::update` is recorded at `crates/kb/src/store.rs:263` and is at `crates/kb/src/store.rs:268`. Method is a heuristic (last key segment appears in the recorded line); read the percentage as approximate. The earlier figure of 259 commits and 229 Rust files since that date reproduces under its own definition (measured at HEAD `09df9f785f`): `git rev-list --count 78cc927b8f..HEAD -- ':(glob)crates/**/*.rs'` gives 259 commits and `git diff --name-only 78cc927b8f HEAD -- ':(glob)crates/**/*.rs'` gives 229 files. The 735 commits (every commit since, whatever it touches) and 233 `.rs` files (anywhere in the tree) are different quantities, not a correction. The drift above is measured directly and does not depend on that figure. Nothing in CI or `just lint` checks the index. The dangling anchor is confirmed: `crates/kb/README.md:5` links `#query-the-code-index`; the README's headings are at lines 1, 5, 16, 31 ("Query examples"), 47, none matching [read from source].
- Earlier research (`docs/research/gateway-capabilities/11-code-intelligence-and-scip-assessment.md:5,64`; `evidence/omp2-code-intelligence.md:39`) labels the same costs "not measured"; I add only the numbers above.

### 2.3 omp2 pieces that already answer class-a questions without an index

- `omp_ast::symbol::find_symbols`: "where is `Type.method` declared in this source?" with tree-sitter alone: "no index, no LSP, no I/O", qualified selectors, exact match (`crates/ast/src/symbol.rs:1-14,276`). Exposed as `read path:@Type.method` (`crates/tools/src/read/symbol.rs:1-9`) and as `file` + dotted `symbol` for `lsp` (`crates/tools/src/lsp/symbol.rs:1-8`). Zero or several matches are typed errors, ambiguity is never guessed [read from source]. This fails closed and costs one file parse, but it is an agent tool call, not a shell command a seal can list.
- `git grep -F` for existence or absence of a named literal: [measured] 0.59 s for `StaleSessionBuiltins` (3 files) and 0.46 s for `fn update` (70 files) over `crates`.
- `scripts/check-adr-bookkeeping.py`: 87 lines, stdlib, shells out to git, with a 120-line test, run by `just lint` (`justfile:248-252`) and by the CI `Rust format` job (`.github/workflows/ci.yml:98-146`, timeout 10 minutes, no cargo step in the bookkeeping part) [read from source]. That is the existing home for a seal check. Note its step fetches `--depth=100` (`.github/workflows/ci.yml:143-146`).

### 2.4 Claim taxonomy of the 81 rows [measured counts of a judgment classification]

**Rule.** Row number = ADR number (0001 to 0081; the 0053 row has 4 cells, its Gap is merged into Status). The operative claim is the Gap cell, or the Status text where there is no Gap, or the title when the Gap says "None found." (14 rows, listed below; 0027 is one: its Gap has amendment text, so I classified it from that). The class is the **strongest evidence kind that claim needs**, order d > c > b > a, and d only where no code-checkable artifact is operative:
- **a** symbol existence or absence of a named type, fn, field, tool, crate, convar, file, feature;
- **b** wiring: a caller, registration, routing or dependency edge exists or is missing;
- **c** behavior or acceptance: a test, CI run, e2e or measurement is the evidence, or the row says unproved, not live-verified, not run;
- **d** owner decision, approval or review state, entitlement, withdrawn, a cross-ADR amendment list, or a process rule.
A row marked ! is borderline (a defensible reader would pick the adjacent class).

**Counts: a = 23, b = 14, c = 35, d = 9 (total 81). 22 rows are flagged (a 7, b 6, c 9).**
- a: 0001, 0005, 0008, 0012, 0014, 0025, 0026, 0029, 0031, 0033, 0037, 0051, 0057, 0058, 0059, 0060, 0061, 0064, 0065, 0066, 0067, 0069, 0074
- b: 0004, 0010, 0013, 0015, 0016, 0023, 0027, 0032, 0039, 0043, 0045, 0052, 0062, 0068
- c: 0003, 0006, 0007, 0009, 0011, 0017, 0018, 0019, 0020, 0021, 0022, 0024, 0028, 0030, 0034, 0035, 0036, 0038, 0040, 0041, 0046, 0047, 0048, 0049, 0050, 0053, 0054, 0055, 0056, 0063, 0072, 0073, 0075, 0076, 0081
- d: 0002, 0042, 0044, 0070, 0071, 0077, 0078, 0079, 0080
- "None found." rows: 0008, 0010, 0011, 0013, 0015, 0016, 0017, 0019, 0020, 0022, 0026, 0027, 0032, 0033

**Sensitivity.** Index-answerable rows (a+b): 37 strict. Dropping the 13 flagged a/b rows gives 24; moving the 9 flagged c rows to a/b gives 46. Either way a majority of rows are not index-answerable (35 to 57 of 81 need c or d). The prior guess "most rows are c/d" holds on the strict count (44 of 81) and is not safe at the 46 bound.

**Cross-tab with Status.** Implemented 25 (a 6, b 7, c 11, d 1); Partially implemented 26 (a 5, b 5, c 16); Proposed 26 (a 12, b 2, c 7, d 5); Not started 2 (d 2); Accepted with slices done 1 (c 1); Withdrawn 1 (d 1). The a-class is mostly Proposed or not-started rows: "X does not exist" claims, which `git grep` answers as well as any index.

**Objective supplements** (regex over Status+Gap, approximate): 15 rows cite a repo path, 13 a qualified symbol, 9 both, **62 neither**; class a: 0 of 23 cite a path or symbol; class b: 3 cite a path, 1 a symbol, 10 neither. 23 rows mention test, e2e, proof, CI, golden or similar words; 8 mark themselves unverified or not reassessed; 46 have a non-"-" Owner decision cell (24 "Open").

**Per row** (class, ! = borderline, reason):

| ADR | Cls | Reason |
| --- | --- | --- |
| 0001 | a! | names absent features (network attach, fleet, ADW journal); modes are acceptance, so c is arguable |
| 0002 | d | review-enforced discipline |
| 0003 | c! | invariant is deterministic replay |
| 0004 | b | readers call Journal::scan directly |
| 0005 | a | no web client exists |
| 0006 | c | nested-call deny and approval enforcement |
| 0007 | c | gitignored files not copied (copy behavior) |
| 0008 | a! | element type, no callbacks (None found) |
| 0009 | c | results reached the model empty (behavior fix) |
| 0010 | b | all job kinds route through one primitive (None found) |
| 0011 | c | cancellation guarantee (None found) |
| 0012 | a | per-variable flags absent |
| 0013 | b! | children seeded via the parent path (None found) |
| 0014 | a | no remote console channel |
| 0015 | b | Directors own yields (None found) |
| 0016 | b! | Directors emit intent, inference resolves (None found) |
| 0017 | c! | explicit precedence (None found) |
| 0018 | c | rows re-encrypted before first request |
| 0019 | c | escalation order (None found) |
| 0020 | c | strict validate plus repair (None found) |
| 0021 | c | cites `crates/tool/tests/contracts.rs` |
| 0022 | c! | adapter yields one canonical turn: conformance (None found) |
| 0023 | b | only speech rewriting has a caller |
| 0024 | c | latched roster, dispatch refusal |
| 0025 | a | no Eval dyn binding |
| 0026 | a! | every tool carries `i` (None found) |
| 0027 | b | numbered reads route through the Delegated router |
| 0028 | c | approval, rerun, sandbox flow |
| 0029 | a | filter and gate not found |
| 0030 | c! | diff-truncation gap not reproduced |
| 0031 | a | named markup constructs absent |
| 0032 | b! | renderer owns colors, icons (None found) |
| 0033 | a! | debug protocol exists (None found) |
| 0034 | c | TLC not run in CI |
| 0035 | c! | counted lintx run (static ratchet, not an index lookup) |
| 0036 | c | placement unproved, conformance CI not started |
| 0037 | a! | moves, deletes, notebooks not written back |
| 0038 | c! | tool args matched only at call_ready (timing) |
| 0039 | b! | RPC handlers served; resume and fork unimplemented |
| 0040 | c | live kill-and-resume not done |
| 0041 | c | each proven in P7 except `effort` |
| 0042 | d | blocked on entitlement; code not re-verified |
| 0043 | b | registered only when a convar is set |
| 0044 | d | owner review gate; evidence not assessed |
| 0045 | b! | cap-* gates and module splits |
| 0046 | c | exit proof `crates/roster-probe` |
| 0047 | c | remote envd attempt did not pass |
| 0048 | c | golden-journal replay test |
| 0049 | c! | feature-unification closure counts (cargo tree) |
| 0050 | c | named exit test |
| 0051 | a! | Run is in memory only (Proposed) |
| 0052 | b | executor routes through run_child |
| 0053 | c | Linux joined proof |
| 0054 | c | Linux and Windows runs not done |
| 0055 | c! | readers give wrong output |
| 0056 | c! | palette, usage, answer behaviors |
| 0057 | a | session tools do not exist |
| 0058 | a | no URL schemes beyond built-ins |
| 0059 | a! | catalog entries absent; fixture-tested only |
| 0060 | a | no semantic search |
| 0061 | a | no paired-delta gate |
| 0062 | b | nothing calls retention |
| 0063 | c | held button or modifier behaviors |
| 0064 | a | no automatic effort |
| 0065 | a | sources not read (no loader) |
| 0066 | a | no live job output |
| 0067 | a | no React or a11y helpers |
| 0068 | b! | nothing writes the `memory` property |
| 0069 | a | no generated clients |
| 0070 | d | decision not to build; fallbacks stand |
| 0071 | d | withdrawn |
| 0072 | c | config root still writable (behavior) |
| 0073 | c | views drop symlinks (behavior) |
| 0074 | a | no hosted advisor tool |
| 0075 | c | re-decides every redirect hop; e2e proof |
| 0076 | c | executed on a manifest |
| 0077 | d | cross-ADR amendment list |
| 0078 | d | cross-ADR amendment list |
| 0079 | d | cross-ADR amendment list |
| 0080 | d | cross-ADR amendment list |
| 0081 | c | named pin `p9_delegated_route` |

### 2.5 What the installed v1 setup adds (this machine, 2026-12-01)
Checked because the question is about v1 as installed, not only the `can1357/oh-my-pi` source.
- **v1 core.** A broad grep of v19.2.1 (`.ts .rs .md .json .toml`; no `node_modules`, `target`, lockfiles or changelogs) for `scip`, `lsif`, `ctags`, `repo map`, `symbol index/graph/table`, `code index/graph/map` and `knowledge base` hits only unrelated files: shell-completion tags, the `sed` and `perl` builtins, tokenizer data, and the security scan's `knowledge_base_paths`, which are review documents and not a code index [measured]. Three `packages/coding-agent/src` modules that sound relevant are not: `auto-graph` draws charts from tables, `sharpshooter` is a memory backend, `workspace-tree.ts` renders the directory tree in the system prompt [read from source: the first lines of each].
- **Fabric `codemap`.** It exists and works; an earlier version of this note said there was nothing to call, which was wrong (I inspected `Object.keys(codemap)` and `tools.describe`, which do not list it, instead of calling it). `codemap.map({path, focus, seeds, glob, maxTokens, refresh})` returns a symbol index under a token budget, and `codemap.cascade({path, seeds})` ranks files by git co-change; both are read-only [read from source: Fabric's `codemap.md`, supplied by the owner]. Called on a worktree at `06d3dcb4de` (omp2 `09df9f785f` plus the seal detector of #800): `map` indexed 2,729 files (2,381 Rust, 262 Python, 51 proto) in 6.6 s and, at the default `maxSymbols` of 40,000, answered `truncated: true`, so at that setting it covers only part of the repository; with `focus: 'STATUS seal paths staleness'` and `maxTokens: 1200` it returned 2 files and did not surface `scripts/check-adr-seals.py` [measured]. `cascade` with the seed `scripts/check-adr-bookkeeping.py` returned its test, the PR template, ADR 0035, the `omp-pre-pr` skill, `test_ci_scope.py`, `ci-job-paths.json`, `justfile`, `AGENTS.md` and `ci.yml`, the same wiring set found by hand with `grep` when the seal check was added; every edge rests on one commit [measured]. It is an on-demand index with a 30-second cache and nothing persisted, so nothing can go stale. It deliberately does not follow call edges: the document sends that question to `lsp references` [read from source]. With the owner's `codemap.maxSymbols` set to 400,000 the same call (`refresh: true`) indexed the same 2,729 files as 74,626 symbols with `indexed.truncated: false` in 4.5 s, so the whole tree fits; the answer's own `truncated: true` then refers only to the output budget (1,500 tokens showed 7 files and 282 symbols and omitted 2,613 files). `scripts/check-adr-seals.py` and its test appear in the full output, but the first ranked file for `focus: 'STATUS seal paths staleness check-adr-seals'` was an unrelated file of `STATUS` constants, so `focus` is a weak way to ask whether a symbol exists. The index also lists local variables (`found`, `row`, `cell`), so part of the 74,626 is noise for an existence check [measured].
- **`sift-light` 1.1.2-2.** Modes by language: outline, structure, roles, imports and tests for JavaScript and TypeScript; structure and roles for Go; outline and roles for Python; `concept` and `hybrid` search with a local vector model. The inventory for this repository lists no Rust provider [measured: `mode=capabilities`]. Its README describes a cached local model, not a persisted symbol index [read from source: README lines 31 to 37].
- **pi-lens.** Bundles `hadolint marksman opengrep rust-analyzer shfmt swiftlint taplo typos-lsp zizmor` and logs the subsystems `tool-cwd`, `dispatch`, `lsp`, `project-trust`, `tools` and `safe-spawn` [measured: `~/.pi-lens/bin`, `extension.log`]. It also keeps a lexical `word-index` (log phases `full_rebuild` and incremental, with `indexedFileCount` and `tokens`) and runs tree-sitter diagnostic queries for Rust [measured: `word-index.log`, `tree-sitter.log`]. Neither is a symbol or reference graph. Its source was not found on this machine, so what the word index can answer, and whether it is exposed as a tool, is [not verified].
- **context-mode (`ctx_index`).** A full-text index of documents and tool output, not of code symbols [not verified beyond its tool descriptions].
- **Consequence.** The v1 counterpart of omp2's `omp kb` is Tier 3 plus Fabric's on-demand `codemap` (a Tier-1-like outline that is rebuilt on request, so it cannot be stale; omp2 needs `maxSymbols` above the 40,000 default, and 400,000 covers it): a warm language server (`lsp.shared`, the per-project daemon) answers definition, references and implementation on demand, and nothing is persisted, so nothing can go stale. `codemap.cascade` is also a candidate aid for authoring a seal's `paths:`: 62 of 81 rows name no path, and a seed file's co-change neighbours are a starting list a human can prune (suggestion, not tested beyond the one seed above). A persisted SCIP index in v1 would have to come from running `rust-analyzer scip` outside v1 (pi-lens ships a `rust-analyzer` binary), not from a v1 feature.

## 3. Class

**d.** Propose something better suited to omp2. The v1 capabilities themselves are class **a**: omp2 already ports `lsp`, `ast_grep`, `ast_edit` and has a tree-sitter symbol lookup (`2.1, `2.3). What is missing is not an index. It is a key (`paths:`) in the seal and a cheap staleness check. v1 has no persistent code index to port (`2.1).

## 4. Research

Staleness-by-path, [measured] on this worktree with plain git (each query 0.09 to 0.17 s). `407067af4e` (2026-11-26) is a stand-in baseline, because no row except 0035 has a real seal SHA:

| Paths | Since | Files changed | Commits |
| --- | --- | --- | --- |
| `tools/lintx` (0035 seal) | `7667c71f95` | 0 | 0 |
| `crates/ext/src/credential_grant.rs crates/driver/src/discovery/native.rs` (0075, narrow) | `407067af4e` | 1 | 1 |
| `crates/ext crates/driver` (0075, mid) | `407067af4e` | 6 | 8 |
| `crates/envd crates/driver crates/ext` (0075, broad) | `407067af4e` | 27 | 14 |
| `crates/agent/src/directors/stream_rules.rs` (0038, narrow) | `407067af4e` | 0 | 0 |
| `crates/agent` (0038, mid) | `407067af4e` | 1 | 3 |

Churn since 2026-11-13: 739 commits on HEAD; `crates/envd` 63, `crates/agent` 8, `crates/kb` 3, `crates/exec` 2, `tools/lintx` 3, `crates/session` 2, `docs/adr` 219 [measured]. Narrow paths flip rarely and flip for real changes; broad crate sets flip constantly.

| Option | Claim classes it can answer | Build / CI cost | Local cost | Failure mode | New crate? | Can slow or break the compile? |
| --- | --- | --- | --- | --- | --- | --- |
| v1 `lsp` live (omp2 has the port) | a (definition, symbols); b by position (references, implementation), no test filter; not c, d | none in CI; agent-time only | spawn plus workspace load (cold) or broker-kept server (warm); cold time on omp2 [not verified]; v1 waits 5 s / 15 s for readiness, 20 s call default | timeout error, not an empty result [read from source]; stale server after edits handled by reload [read from source] | no | rust-analyzer runs cargo metadata and build scripts [read from source: kb tests]; may contend on cargo locks; conflicts with the remote-only rule. Estimate |
| v1 `ast_grep` (omp2 has the port) | a (declaration exists); b only as a syntactic call-shape in a named path, unresolved | none | one parse per file, no persistence | parse errors reported [read from source]; per-call agent tool, so a seal cannot list it as a shell command | no | no |
| `omp kb`, tree-sitter only (`RUST_ANALYZER` absent) | a, b (name-based, collisions) | needs a built `omp` (cold-build gate); parse cost unmeasured | one snapshot pass per query (~2 s proxy [measured]) plus parse | stale after every commit [read from source]; silent downgrade labelled syntactic [read from source]; 1 MiB files skipped silently [read from source] | no | no new compile deps; running it does not compile unless the binary must be built |
| `omp kb` with SCIP from rust-analyzer | a, b with resolution; callers/refs/impls; no test split | tens of minutes (doc claim [read from source]); needs rust-analyzer in the CI image [not verified] | same, plus 58 s + 84 s of cargo overhead seen on a fixture [read from source] | "can fail on unclean analysis" (Cranelift/pyo3 graph) [read from source]; absent producer downgrades silently [read from source] | no | yes: cargo metadata, build scripts, package-cache lock, `target/` files [read from source]; repo rule forbids local runs |
| Checked-in AST index regenerated in CI | a only (name to path:line); no references | ~15 to 20 s regen per README [read, not measured]; needs rust-analyzer; a 2.5 MB gz blob rewritten per regen [measured] | none | already 11.5% of entries drifted and 363 files missing because nothing checks it [measured]; a regen job means commit churn or a check that fails every Rust PR | no | no |
| Named test or lintx rule as the re-check | **c** (and structure via lintx); the only option that reaches class c | runs in existing CI or `just remote-test-pkg <pkg>` (`AGENTS.md:103-107`); already paid | a remote run | rename or delete breaks it: it must fail loudly on zero matches, nextest behavior [not verified]; only 0021, 0048, 0050, 0081 already cite one [read from source] | no | tests already compile in CI; no added compile |
| Git-path staleness (`git diff <sha>..HEAD -- <paths>`) | none of a, b, c, d by itself; answers "is the sealed verdict still on the same code?" for any class with known paths | 0 cargo; a stdlib script in the `Rust format` job | 0.09 to 0.17 s [measured] | false STALE on hot paths (0075 broad: 27 files / 14 commits); false FRESH when the relevant change is outside the listed paths (a new caller elsewhere flips a class-b claim); seal SHA must be reachable: CI fetches `--depth=100` (`.github/workflows/ci.yml:143-146`) and 2,120 commits sit between the table header and HEAD, so deeper or blobless fetch is needed [not verified how long] | no | cannot: no cargo |

**Chosen (verdicts).**
- Git-path staleness: **adopt.** Add `paths:` to the seal format (`STATUS.md:15`) and a check beside `scripts/check-adr-bookkeeping.py`, with its own test, in `just lint` and the `Rust format` job. It prints STALE for any sealed row whose paths changed since its SHA. Keep paths narrow (named files), not crate roots.
- Named test or lintx rule as re-check: **adopt with limits.** Use it for class-c rows that already name a test or pin; do not invent tests for the rest. A re-check that matches zero tests must fail.
- omp2's `read path:@Type.method` and `git grep -F` for class a: **adopt with limits** (existence or absence of a named artifact; both fail closed on zero or ambiguous matches; `git grep` is a shell command a seal can list, `read` is agent-time).
- `omp kb` tree-sitter: **adopt with limits.** An on-demand, agent-time class-b helper, never a CI gate or a seal's sole re-check: it reports stale after any commit and downgrades silently. A consumer must check `stale`, `miss` and `source`.
- `omp kb` SCIP: **reject** for seals (cost, compile contention, silent downgrade, repo rule).
- Checked-in AST index: **reject** as a seal mechanism. Decide its fate separately: fix the dangling link, then either regenerate it or mark it historical.
- v1 `lsp` live and v1 `ast_grep`: **adopt with limits** as agent-time class a/b checks (already in omp2); not shell-reproducible, so not a seal's re-check.

**What no mechanism here can verify:** owner decisions and review state (9 rows, class d); behavior with no test behind it (35 class-c rows minus the few that name one); whether a caller is production versus test-only (kb has no test marker, and path filters miss inline `#[cfg(test)]` modules); the absence of something a row does not name (62 of 81 rows name no path or symbol); and whether code realizes the ADR's intent as written. A path-staleness check also cannot tell a harmless change from one that breaks the verdict: it only says "re-check this."

## 5. Next

- ADR: no. This is a ledger-tooling change under `AGENTS.md` "Docs Ledgers"; it needs a seal-format sentence in `STATUS.md` and the script, not a decision record. Owner question: accept `paths:` as a required seal field.
- Slices (defer detail to `omp-slice-plan`): (1) seal format gains `paths:`; (2) staleness script plus test, wired into `just lint` and `Rust format`; (3) re-seal rows that already name a test (0021, 0048, 0050, 0081) with that test as the re-check; (4) separately, fix the `#query-the-code-index` link and decide the AST index.

**Not verified, and the remote command that would measure it** (no local Rust run is allowed):
- `omp kb` runtime on omp2: tree-sitter-only build time, index size, query latency, and the stale-after-commit behavior. Measure remotely with a one-off `just remote` recipe that runs `RUST_ANALYZER=/nonexistent omp kb --repo . update` then `query` under `time`, then repeats after a docs-only commit.
- `rust-analyzer scip` wall time and memory on omp2: remotely, `time rust-analyzer scip . --exclude-vendored-libraries` on a runner.
- Whether rust-analyzer's headless modes run build scripts and where they write (I cite only the repo's own test comment, not rust-analyzer docs).
- v1 `lsp` cold and warm latency on omp2's workspace; whether the 5 s and 15 s readiness windows suffice.
- Whether the older v1 checkout `2843591798` differs in the cited files; whether v1's edit side refuses a stale hashline tag.
- Deep-fetch cost for old seal SHAs in CI; nextest behavior when a named-test filter matches nothing.
- The README's "~15 to 20 s" AST regen time and "tens of minutes" SCIP time; the 58 s + 84 s figure is the repo's, from a fixture.
- Row classification is judgment, flagged where borderline. Also: `docs/adr` holds 83 files matching `^[0-9]{4}-` against 81 table rows (`ls | grep -c`); I did not diff them.
- ADR 0079 is Proposed, so a shared index or agent query surface is not available today.
