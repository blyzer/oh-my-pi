# 0043. Desktop and browser control are native, session-owned environment tools

Status: accepted
Date: 2026-08-22
Area: tools
Formerly: none (new record, written 2026-12-26)
Provenance: reconstructed from code and history; no owner record. Commits `c638720881`
(`omp-webview`), `5557cd5e6f` (desktop backend), `8e3f027aae` (envd hosts), `d5c2cdba3a`.

## Context

Driving a desktop or a browser is stateful: a window list, a capture coordinate frame,
accessibility handles, tabs, and engine processes all outlive one call. Native platform objects
also have thread affinity, and pointer coordinates only mean something relative to a capture. The
reason for building native crates instead of using an external automation package is not recorded;
the `omp-webview` README states the aim of embedding web content without shipping a browser engine.

## Decision

- Desktop control MUST go through `omp-desktop`: capture, input, and accessibility on macOS, Linux
  (X11, Wayland), and Windows behind one `DesktopSession`. One actor thread serializes all platform
  calls; accessibility handles stay behind generation-fenced references.
- Browser control MUST go through `omp-webview`, with pluggable engines: system WKWebView (macOS),
  Chromium over CDP, Firefox over WebDriver BiDi. Remote engines get an ephemeral profile unless a
  persistent one is configured; the user's daily profile is never touched by default.
- Both are effects of the environment (0017): the hosts live in `omp-envd` and the model-facing
  contracts in `omp-tools` (`computer`, `browser`). The session owns the handle and releases it.
- Both are long-tail capabilities: presented as `dyn` devices, or as wire slots only under the
  `ToolOnly` policy (0036).
- Desktop control is off by default (`sv_computer_enabled`); the browser is on
  (`sv_browser_enabled`); driving the user's own Chrome tabs through the relay is opt-in
  (`sv_browser_relay`).
- `computer` declares capture, accessibility, and input effects so admission can decide on them.
- Failures MUST be typed faults; a missing permission or backend never degrades silently.

## Consequences

- Scaled and multi-display captures stay aligned with later pointer input.
- A host killed without running destructors orphans the browser engine (`omp-webview` README).
- Prohibited: platform automation calls from app, chat, or a tool implementation directly.
- Cost accepted: three native desktop backends and three browser engines to maintain.

## Status in omp

**Implemented** in code; live behavior per platform and engine was not exercised for this record.

- `crates/desktop/src/`, `crates/webview/src/`.
- `crates/envd/src/computer.rs` (`ComputerSessionHost`, `computer@3`),
  `crates/envd/src/browser_daemon.rs`, `crates/envd/src/browser_relay.rs` (Chrome extension relay
  and CDP facade), `crates/app/src/browser_relay_cmd.rs` (`omp browser-relay`).
- `crates/tools/src/{computer.rs,browser.rs}`; enablement in `crates/envd/src/tools.rs`.
- Gaps: `omp-webview` has no in-process system engine outside macOS. Test:
  `crates/envd/tests/browser_relay_contract.rs`; no desktop test exists under `crates/envd/tests`.

## References

- 0017 (environment owns effects), 0036 (long tail behind `dyn`), 0016 (kill boundary)
- 0011 (policy on the trusted host), 0014 (captures become artifacts), 0049 (GUI consumes
  `omp-webview` frame surfaces)
