# 0049. The native GUI is a second host of the same retained UI

Status: accepted
Date: 2026-08-13
Area: interface
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code, history, and `crates/gui/README.md`; `AGENTS.md` states that
the GUI and chat crates own no agent or provider policy. Commit `1ae7c4378b`.

## Context

A desktop window can do what a terminal cannot: smooth scrolling, soft shadows, translucency, real
emoji, embedded pixel surfaces. The two expensive ways to get there are a second UI written for the
window, which drifts from the terminal one, or a terminal emulator embedded in a window, which
keeps the terminal's limits and re-parses escape bytes.

## Decision

- `omp-gui` MUST host `omp-tui` applications by compositing the retained `Frame` cell grid directly
  with wgpu. No ANSI bytes are produced and no terminal emulator sits between them.
- Text is parsed once, at the component boundary, exactly as for the terminal host.
- The window is a view only (0007): the chat scene receives the detached `Snapshot` + `Event`
  contract; kernel and session stay with the application controller task.
- Window concerns (tabs, split panes, IME, drops, focus, appearance, vibrancy) belong to the host
  shell, not to components.
- The GUI MUST be provable headlessly: `OMP_TUI_DEBUG=<socket>` runs the scene off-screen and
  drives it through the same `Scene` methods as a real window (0047).
- The GUI is an opt-in build feature so the default binary does not carry it.

## Consequences

- A component or renderer change reaches terminal and window together.
- Pixel content enters through `PixelSurface` / `PixelPainter` (for example `omp-webview` frames),
  not through terminal image protocols.
- Prohibited: GUI-only transcript or session state; escape-sequence parsing inside the GUI.
- Cost accepted: an own font shaping, atlas, and GPU pipeline
  (`crates/gui/src/{fonts,gpu,cells}.rs`).

## Status in omp

**Partial.**

- `crates/gui/src/`: `scene.rs`, `host.rs` (winit shell), `mux.rs` (split tree), `gpu.rs`.
- `crates/app/src/gui.rs` adapts the production chat actor; `omp --gui` is accepted only for
  interactive chat (`crates/app/src/cli.rs`).
- Requires `--features gui` (`crates/app/Cargo.toml`; default features are `["local"]`). Without it
  `omp --gui` fails with "native GUI support was not included in this build"
  (`crates/app/src/chat_cmd.rs`).
- The app runs the host with `multiplex: false`, so the tabs and splits of `omp-gui` are not
  exposed there.
- The debug socket is Unix-only (`#[cfg(unix)]` in `app/src/gui.rs`); window polish in
  `crates/gui/src/macos.rs` is macOS-specific. Other platforms were not verified for this record.

## References

- 0044, 0045, 0046 (rendering pipeline, components, presentation policy this host reuses)
- 0047 (debug protocol, extended with IME, drop, focus, and theme events), 0048 (transcript)
- 0007 (views are projections), 0043 (`omp-webview`)
