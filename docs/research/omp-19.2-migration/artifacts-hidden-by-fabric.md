> Imported on 2026-12-25 from the local repository `~/repositories/omp-workbench` (no remote; commit `7ac7278`, file `migration-19.2/artifacts-hidden-by-fabric.md`), which was then deleted. Written on 2026-11-26 against omp 19.2.1 and omp-fabric 1.27.2. Not re-verified against current code. Paths under `~/repositories/omp-v19.2.1` point at an upstream clone of tag v19.2.1 that was also removed; re-clone it from that tag if needed.

# show_artifact missing from the model's tool surface in the omp 19.2.1 TUI — ROOT CAUSE

**Verdict: not an omp core bug.** `show_artifact` is hidden from the model's top-level tool schema by the **omp-fabric 1.27.2** plugin ("tool capture" + "full code mode"), which is switched on by the user's `~/.omp/agent/fabric.json` → `"fullCodeMode": true` (and by fabric's own defaults `capture.enabled=true`, `capture.hideFromModel=true`, `capture.keepVisible=["fabric_exec"]`). Fabric captures every registered tool (core + other plugins'), removes it from the ACTIVE set via `setActiveTools`, and exposes it only through `fabric_exec` (`omp.show_artifact(...)`). It ignores `loadMode: "essential"`. omp's own presentation code (tool-commands, essential-tools, sdk) does not demote the tool.

## 1. Mechanism (file:line)

Plugin (`~/.omp/plugins/node_modules/omp-fabric/dist/…`):
- `dist/chunks/chunk-CNCRWY4Q.js:606` `fullCodeMode: true` (default) and `:674-679` `capture: { enabled: true, hideFromModel: true, keepVisible: ["fabric_exec"], includeTools: [], excludeTools: [] }`.
- `~/.omp/agent/fabric.json`: `"fullCodeMode": true` (explicit).
- `dist/index.js:5670-5675` `hiddenCapturedToolNames()` = every captured tool not in `keepVisible ∪ includeTools ∪ excludeTools` while `policy.hideFromModel`.
- `dist/index.js:2100-2145` `FabricToolOwnership.apply()`: with `fullCodeMode` it hides `FABRIC_OWNED_HOST_TOOLS` (read, bash, edit, write, glob, grep…), and also removes `hiddenCapturedToolNames()` (extension tools) from the active list; `#setIfChanged` (`:2176-2180`) calls `host.setActiveTools(next)`.
- `dist/index.js:5688-5689,5776` `createToolOwnershipReassertion`: re-applies on every catalog refresh, so tools registered late (show_artifact, omniroute_*, task_*…) are caught too.
- Env override: `dist/chunks/chunk-CNCRWY4Q.js:1611-1613` `OMP_FABRIC_FULL_CODE_MODE=true|false`.

omp core (verified NOT the cause): `src/tools/essential-tools.ts:45-48` (declared loadMode wins), `src/extensibility/extensions/wrapper.ts:92` (plumbs `loadMode`), `src/tools/tool-commands.ts:93-97` (only `discoverable` mounts; the 10_000/48_000 docs caps at `:160-162,312-313,365` only choose inline help vs catalog line in the prompt), `src/sdk.ts:4755-4792` (extension tools are always in the initial set), `src/sdk.ts:4844-4859` (mounting only when `bash` is in the initial set). No per-model tool-count cap or hasUI filter exists.

## 2. Evidence (deterministic, via probe)

Probe: scratch extension `/tmp/probe/probe.ts` (extra `-e`) logging `pi.getActiveTools()`, `pi.getAllTools()` and the raw `before_provider_request` payload `tools`. Runners `/tmp/omp_probe_run.py`, `_run2.py`, `_run3.py`; output `/tmp/omp_probe_<tag>.jsonl`. Nothing under ~/.omp was edited (project override only in scratch `/tmp/omp-tui-keep/.omp/fabric.json`).

1. Registered ≠ active: full plugin set, TUI: `show_artifact ∈ getAllTools()` (90 tools) but `∉ getActiveTools()` (44→53) and `∉` request `tools` (54 tools, no `_show_artifact`); `read bash edit write glob grep` are also inactive; request has `fabric_exec`.
2. Bisect (artifacts + probe + subset, `--no-extensions`, show_artifact active?): control artifacts-only YES; bs1 (7 plugins) YES; bs0 (14 plugins) YES; second-half 17 entries NO; second-half **minus omp-fabric YES**; **omp-fabric alone NO** (also hides the six core tools); sift-light, pi-tasks, claude-bridge alone YES; all 37 entries NO. => omp-fabric is necessary and sufficient; it is not a count/ordering effect.
3. Discriminating toggles on the FULL default plugin set, TUI (cwd scratch):
   | run | active has show_artifact | request tools |
   |---|---|---|
   | E1 control (fabric.json fullCodeMode=true) | no, six core missing | n=36, `_show_artifact` absent, `fabric_exec` present |
   | E2 `OMP_FABRIC_FULL_CODE_MODE=false` | **yes**, core back (80 active) | n=17 (essentials top-level, rest mounted as bash commands), show_artifact present |
   | E3 project `.omp/fabric.json` `{"capture":{"keepVisible":["fabric_exec","show_artifact"]}}` | **yes** (core still hidden by design) | n=42, `_show_artifact` present + `fabric_exec` |
4. Print mode (`-p`, same set, probe): active=34, show_artifact ∉ active, request n=35 with `fabric_exec` — i.e. the SAME hidden schema as the TUI.

## 3. Discrepancies with the brief (honest caveats)
- The brief says print mode offers show_artifact and that the 14-extension subset fails while 7 passes. At the schema level I reproduce neither: print mode hides it exactly like the TUI, bs0 (14) keeps it visible, and any set containing omp-fabric hides it. The earlier model-level observations were most likely the model sometimes reaching the tool through `fabric_exec` (`omp.show_artifact`; fabric also injects a "proxy contract" reminder, `dist/index.js:6195-6215`) and sometimes not — i.e. model behavior, not schema. Not re-tested at model level.
- Not tested: `capture.includeTools` as an alternative to `keepVisible`; `capture.hideFromModel=false`.

## 4. Recommended fix (least invasive first)
1. **Config only (proven by E3):** in `~/.omp/agent/fabric.json` add `"capture": { "keepVisible": ["fabric_exec", "show_artifact"] }`. Keeps full code mode for everything else; show_artifact is top-level again (and so is its kitty card tool). Per-project alternative: `<project>/.omp/fabric.json`.
2. If code mode is not wanted at all: `"fullCodeMode": false` (E2 proves it restores the normal omp surface incl. read/bash/edit/write/glob/grep) or `OMP_FABRIC_FULL_CODE_MODE=false` for one session.
3. No change in omp-artifacts needed (its `loadMode:"essential"` is correct; its `before_agent_start` re-add at `src/index.ts:1258-1260` is only for `vibe_spawn`, and fabric's reassertion would undo it anyway).
4. Upstream (omp-fabric, not omp core): see draft below.

## 5. Upstream issue — filed as https://github.com/tickernelz/omp-fabric/issues/25 (2026-11-26)
**Title:** Capture hides extension tools that declare `loadMode: "essential"` in full code mode

**Body:** With `fullCodeMode: true` (default) and `capture.hideFromModel: true`, `hiddenCapturedToolNames()` (dist/index.js ~5670) hides every captured tool that is not in `keepVisible`/`includeTools`, regardless of the host's `loadMode`. Third-party extensions that register tools with `loadMode: "essential"` (e.g. omp-artifacts `show_artifact`) therefore disappear from the model's function list and can only be reached through `fabric_exec`/`omp.<tool>`; models frequently report that the tool "does not exist". Repro: omp 19.2.1 + omp-fabric 1.27.2 + omp-artifacts 0.9.0, `fullCodeMode: true`; `pi.getAllTools()` contains `show_artifact`, `pi.getActiveTools()` and the provider payload `tools` do not. `OMP_FABRIC_FULL_CODE_MODE=false` or `capture.keepVisible: ["fabric_exec","show_artifact"]` restores it. Suggested: treat captured tools whose definition has `loadMode === "essential"` as implicitly `keepVisible` (or add a `capture.respectEssential` option defaulting to true), and surface hidden-tool names in the system prompt catalog for models that never call `fabric_exec`.
