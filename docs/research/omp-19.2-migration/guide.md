> Imported on 2026-12-25 from the local repository `~/repositories/omp-workbench` (no remote; commit `7ac7278`, file `migration-19.2/guide.md`), which was then deleted. Written on 2026-11-26 against omp 19.2.1 and omp-fabric 1.27.2. Not re-verified against current code. Paths under `~/repositories/omp-v19.2.1` point at an upstream clone of tag v19.2.1 that was also removed; re-clone it from that tag if needed.

# omp 19.2 extension migration guide (verified on 3 extensions, 2026-11-26)

## Facts
- Running host: omp 19.2.1 (binary `~/Library/Application Support/Tern/omp/versions/19.2.1`). Breaking commit 7784896434 "feat(tui)!: rebuilt the terminal ui as a reactive pi-tui".
- Official table: `~/repositories/omp-v19.2.1/docs/extensions.md` section "Migrating from pi-tui" (read it first).
- Reference sources: detached worktree `~/repositories/omp-v19.2.1` (tag v19.2.1, deps installed, natives linked). NEVER edit it.
- Extension API types: `~/repositories/omp-v19.2.1/packages/coding-agent/src/extensibility/extensions/types.ts`.
- `@earendil-works/pi-ai` and `@earendil-works/pi-coding-agent` imports still work (shims: `packages/coding-agent/src/extensibility/legacy-pi-ai-shim.ts`, `legacy-pi-coding-agent-shim.ts`). Any `@earendil-works/pi-tui` / `@mariozechner/pi-tui` import makes the extension fail to load.
- Also removed from roots in 19.2: pi-tui component classes (Text, Container, Box, Spacer, Markdown, Input, SelectList, SettingsList, …), `truncateToWidth`/`wrapTextWithAnsi` (now `truncate`/`wrap`/`visibleWidth` in `@oh-my-pi/pi-tui/text/width`), `matchesKey`/`Key`/`parseKey` (use KeyEvent `key.id` or `KeybindingsManager.matches(event, action)`), `keyHint` (use `formatKeyHint(key)` + `getKeybindings().keysFor(action)` from the coding-agent root), `FooterComponent`, `encodeKittyDeleteImage` (check `@oh-my-pi/pi-tui` terminal capabilities), `ctx.ui.setEditorComponent` (→ `ctx.ui.composer` hooks).
- Before editing, VERIFY every named import against the real 19.2.1 exports. Proven method: a bun script that `await import()`s `~/repositories/omp-v19.2.1/packages/<pkg>/src/index.ts` and checks `name in module` (run with cwd `~/repositories/omp-v19.2.1`). Shimmed earendil names must be checked against the shim files above.

## Patterns that worked
- Renderers (`renderCall`/`renderResult`, widgets, `ctx.ui.custom`): return a rows object `{ render(width): string[]; invalidate(): void }`. It is also a valid pi `Component`, so it keeps pi compatibility for free. The host TRUNCATES rows to width (`ui/extensions/render-output.tsx:111`), it does not wrap: wrap yourself with `wrap` from `@oh-my-pi/pi-tui/text/width`.
- Interactive views: pi-tui JSX nodes (`<col>`, `<row>`, `<text spans>`, `<md>`) or a rows object with `handleInput(data)`.
- Modules that only exist inside omp (`@oh-my-pi/pi-tui/...`, deep coding-agent subpaths): prefer NAMESPACE imports (`import * as x from ...`) and check `typeof x.fn === "function"`, or a lazy `import()` with a fallback, so a future rename degrades instead of killing omp's startup, and so Node/pi unit tests still import the module. A static named import of a missing export = load failure.
- Key handling: composer key handlers run AFTER omp's own bindings (registered earlier, insertion order, `ui/composer/composer.tsx:1542`). To see a key before omp, use `ctx.ui.onTerminalInput` (raw bytes; decode with `decodeInput` from `@oh-my-pi/pi-tui/driver/input/decoder`).
- Type-check against real sources: a `tsconfig.json` that extends `../omp-v19.2.1/tsconfig.base.json` with `paths` for `@oh-my-pi/pi-coding-agent(/*)` and `@oh-my-pi/pi-tui(/*)` → `../omp-v19.2.1/packages/{coding-agent,tui}/src/...` (example: `~/repositories/omp-confirm-interrupt/tsconfig.json`). Or, for repos with their own toolchain, a small ambient `declare module` for the few omp-only subpaths you use (example: `~/repositories/omp-claude-bridge/src/omp-pi-tui.d.ts`).
- Tests: keep logic in pure modules tested with the repo's runner; for host contracts, import the REAL omp module from the worktree (examples: `~/repositories/omp-plan-symlink/test/propose-contract.test.ts`, `~/repositories/omp-confirm-interrupt/test/keys.test.ts`).

## Pitfalls hit
- The `edit`/`write` tool may reformat the whole file on write (LSP format-on-write). After every edit run `git diff --stat`; if unrelated hunks appear, restore and apply only intended hunks (`git diff -U0` → keep your hunks → `git checkout -- f && git apply --unidiff-zero`). Never ship unrelated restyling.
- Bun installs `file:` dependencies by copying (runtime deps only); dev `node_modules` are not shadowing anything.
- Keep the upstream's tests green; compare against a baseline run on the untouched base branch.
