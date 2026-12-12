# ADR 0058: display-setting redraw, loop coverage and smoke test

Status: 2026-12-12. Records what the idle-redraw proof covers, what it does not,
and the manual procedure for the part that has no automation.

## What is automated (BuildBuddy, `omp-chat` and `omp-app`)

| Layer | Test |
| --- | --- |
| Forwarder filter and coalescing | `host::display_redraw_tests::rapid_display_writes_post_one_redraw_until_the_host_takes_it`, `a_session_write_outside_the_display_set_posts_nothing` |
| App wiring (the forwarder `Controller::new` spawns, `crates/app/src/chat_control.rs:680`) | `chat_control::tests::a_session_write_to_a_display_setting_wakes_the_host_mailbox` |
| Native-window host (`NativeHost`): idle write, then the next frame | `host::display_redraw_tests::an_idle_host_repaints_after_a_session_write_to_a_display_setting` |
| Terminal host with a live TSP surface: `apply_routed`, `present`, `present_tsp` | `host::display_redraw_tests::a_tsp_surface_is_presented_by_a_display_write_with_no_input` |

The TSP test runs the real `Host::apply_routed` and `Host::present` on a
`Host` that owns a TSP surface, over an in-memory writer. It is not a terminal.

## What is NOT automated: the event loops

No test runs `Host::run` (terminal) or the GUI event loop, so the `select!` arm
that waits on `HostMailbox::next` (`crates/chat/src/host.rs`, the
`action = mailbox.next()` arm of `event_loop`) and the GUI `about_to_wait` poll
(`crates/gui/src/host.rs`, `crates/app/src/gui.rs`) are covered by reading, not
by execution. Why they cannot be driven without a refactor:

- `Host::run` calls `Terminal::enter`, which takes the controlling terminal,
  sets a process-wide `ACTIVE` flag, hooks the signal and restore paths, and
  starts the input pump. `event_loop` takes `&mut Terminal`, a concrete type
  with no injectable event source.
- The `omp-e2e` PTY harness (`crates/e2e/tests/p7_tui.rs`, `p7_tsp.rs`) does run
  the real `omp chat` loop on a PTY. It cannot send an idle session write: the
  spawned process offers only typed input, and the `OMP_TUI_DEBUG` socket only
  reads (`frame`, `tree`, `values`).
- No shipped path writes a session variable without input. `omp config set`
  runs in another process and writes the saved config; no watcher that applies
  it to a running session was found (grep of `crates/app` and `crates/con`).
  `ConfigDevice::set` and `reset` are a Rust API in `omp-tools` that stay off
  the tool-call surface (ADR 0058 P1-5), so no user or model can call them in
  a running chat today.

## Manual smoke (what can be run today)

These steps show the setting is live in each frontend. They do **not** prove the
idle redraw, because a key press repaints the host by itself.

Terminal:

1. `omp chat`, run any prompt that makes the model call a tool, so a tool card
   is in the transcript (collapsed by default).
2. Press `Ctrl+O`. The card expands (`HostAction::ToolsExpand`, which writes
   `cl_tools_expanded` and rebuilds the projection). Press it again to collapse.

GUI (build with the `gui` feature: `cargo build -p omp-app --features gui`):

1. Start the GUI chat (`omp --gui chat`), make the same tool call, press `Ctrl+O`.

## Manual smoke for the idle path (blocked)

This is the check that matters and it cannot be run until something writes
`cl_tools_expanded` without input. When the device `set` is exposed (or any
other non-input writer exists), run, per frontend:

1. Start the chat with a tool card in the transcript and leave it idle: no
   key, no mouse, no turn running.
2. Write `cl_tools_expanded` to `true` through that writer.
3. Expected: the card expands within one frame without touching the terminal
   or window. Failure: it stays collapsed until the next key, resize or event.
4. Write `false`; expected: it collapses the same way.
5. Terminal under Tern (a TSP surface): the same, except Tern draws tool cards
   natively and its descriptor carries no expanded state, so there is nothing
   to see change. Confirm only that the write causes no error and no scrollback
   duplication.

Record the result here when it is run. Until then the loop coverage is
disclosed as not run, and ADR 0058 says so.
