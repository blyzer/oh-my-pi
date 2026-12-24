# omp-fabric usage and overlap with native omp (2026-12-23)

Scope: which `omp-fabric` capabilities overlap native omp on the owner's host, the friction seen while using Fabric, and the option the owner chose.
omp2 pin: `omp2@fc27ad6021`. Code citations were read on this tree on 2026-12-23.
Upstream pin: `omp-fabric` 1.29.2, installed at `~/.omp/plugins/node_modules/omp-fabric` (version read from its `package.json`).

Evidence level: the findings in section 1 are observations from one working session. They are not a measured study. No test or benchmark was run for this note. One live check of the changed setting was run on 2026-12-24 (section 5).

## 1. Study

| # | Finding | Evidence |
| --- | --- | --- |
| F1 | A large `fabric_exec` result often comes back as a `ctx_search` pointer, which costs one more call. | Observed on most large reads in the session. |
| F2 | `fabric_exec` friction: no `require`; `omp.read` refuses files over the one-read limit; background jobs need a trailing `&`. A background `omp.bash` job was killed at the tool's 300-second deadline. | Observed in this session. The local attestation started that way was killed and wrote no records. |
| F3 | The Fabric bash guard refused a `git commit-tree` subject that was not a Conventional Commits subject. | Observed once. |
| F4 | The native `todo` list went back to an older state after compaction. A batch `drop` or `done` fails as a whole when one item text is missing. | Observed three times in the session. This is a native `todo` behaviour, not a Fabric one. |
| F5 | Prewalk was configured in two places: native omp (`prewalk: true` and a `prewalk` block in `~/.omp/agent/config.yml`) and Fabric (`prewalk` block in `~/.omp/agent/fabric.json`, mode `in-place`, `alwaysRearm: true`). | Both files read on 2026-12-23. Native code: `crates/agent/src/directors/prewalk.rs`. |

## 2. Inventory

Labels: **reuse** means call the native tool. **improve** means a recipe or an extension over a native tool. **provide** means omp has nothing comparable.

| Fabric capability | Native omp equivalent | Label |
| --- | --- | --- |
| Agent runtime (workers, councils) | `task`, `agent()`, `workpool()`, `wait` | reuse |
| Typed judgment | `judge()`, `judge_batch` | reuse |
| Memory | `recall`, `retain`, `reflect` | reuse |
| Compaction status | `/compact`, `vcc_recall`, `vcc_stats` | reuse |
| Codemap | `lsp`, `ast_grep`, `sift-light` | reuse |
| Background jobs | `bash ... &` and `wait` | reuse |
| Prewalk | `crates/agent/src/directors/prewalk.rs` | reuse (same feature in two places) |
| Output schema for agents | `agent(schema, schema_mode)` | improve |
| Workflows and mesh | `todo`, `task_plan`, `task_update` | improve; compare-and-swap state is **provide** (UNVERIFIED: no native equivalent found by search) |
| One schema for core, MCP and extension tools | direct tool calls | improve |
| Sandboxed executor (QuickJS) | `eval` runs as a plain subprocess | **provide** |
| Code mode (a branching program in one call) | `eval` cells that call `tool.<name>()` | improve |

Fabric describes itself as "A programmable tool and agent runtime" (`README.md` line 5 of the installed package).

### Extension API claims, read in code

- Extension manifest type: `crates/envd/src/exthost/lifecycle.rs:1021` (`ExtensionManifest`).
- Manifest check and sealing: `crates/envd/src/exthost/extensions.rs:649` (`seal_registry_evidence`). An earlier in-session draft cited line 652, which is a parameter line of the same function.
- Tool sealing: `extensions.rs:749` (`seal_tools`), called at line 675. Prelude sealing: `extensions.rs:775` (`seal_preludes`). Services: `extensions.rs:1110` (`seal_services`). Hooks: `extensions.rs:1177` (`seal_hooks`).
- Tier-2 home: `docs/adr/0049-tiered-integration-architecture.md:113` (D5). Development install: `extensions/README.md:26` (`omp ext link`).

UNVERIFIED, so do not rely on these:

- That an extension can call native core tools from its code.
- That an extension can host a QuickJS sandbox.
- How extension tools appear to the model.

## 3. Class

**a.** The prewalk overlap (F5) is already covered by an equivalent: native prewalk. No code change is needed. The other rows of the inventory are not classified here.

## 4. Research

| Option | Pros | Cons |
| --- | --- | --- |
| (a) Settings and usage only | Low cost. No code. Addresses F2 and F4 with recipes and F5 with one setting. | Does not address F1. |
| (b) Change Fabric itself | Could address F1, F2, F3 and F5. | High cost. Needs an upstream release or a fork, and a re-check at each upgrade. |
| (c) One first-party extension, or a tiered set | Keeps only what omp lacks: the sandboxed executor and the schema loop. | Medium to high cost. Depends on the three UNVERIFIED points in section 2. |

**Chosen:** option (a), by the owner on 2026-12-23. The owner also chose which setting to change: turn off Fabric prewalk and keep `fullCodeMode: true`.

### What was changed (host settings, not repo state)

- `~/.omp/agent/fabric.json`: added `"enabled": false` to the `prewalk` block. `prewalk.enabled` is the documented master switch (`docs/configuration.md` line 200 of the installed package). The other `prewalk` fields were kept, so setting it back to `true` restores the earlier behaviour.
- `fullCodeMode` stays `true`. Native prewalk in `~/.omp/agent/config.yml` was not changed.
- Backup: `~/.omp/agent/fabric.json.bak-2026-12-23-prewalk`.

### Usage recipes

- **Long job:** do not start it with `omp.bash ... &`. Run it in a Python `eval` cell with `timeout: 0`, then use `wait`. This is the route that completed the local attestation.
- **Large result:** when a result comes back as a `ctx_search` pointer, search the source id the result names. Do not report from the clipped text.
- **Todo list after compaction:** view the list first. Rebuild it when it shows an older state. Use the exact item text, and check the result after each batch.
- **Commit subject:** use a Conventional Commits subject, also for plumbing commands.

## 5. Next

- ADR: no.
- Not done: the option (a) evidence run. The plan was to count tool calls and context on five canonical tasks for both settings. It has not been run, so this note does not show that the change reduced cost.
- Verified on 2026-12-24, after an omp restart: Fabric prewalk is off in practice. Times are local.
  - Restart: the omp process log records the session exit at 01:26:06 and the restart at 01:26:29. The `fabric.json` edit was at 23:32:34 on 2026-12-23, so the restarted session read the new setting.
  - Live check: one audited `omp.write` at 01:41:14 caused no handoff. The session records show 17 main-agent tool calls from the restart to the check, 3 of them after the write, all served by the main model and none by the `prewalk.model` executor.
  - Comparison: before the edit, the same records show 5 handoffs to the executor, each within 4 to 16 seconds of the triggering call.
  - Not checked: `/fabric prewalk --status` and the TUI status line. The edit was made by hand, not through `/fabric prewalk --disable`.
- Open for the owner: whether an isolated sandbox is a requirement; whether a first-party Tier-2 extension is worth its maintenance cost. Option (c) should wait for the three UNVERIFIED points in section 2.
