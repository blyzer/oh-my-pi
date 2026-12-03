# ADR 0044 conformance audit: accepted items 1 to 4

Date: 2026-12-02
Base: `origin/omp2` at `698f2bb784` (worktree `w1/adr-0044`).
Method: read-only. Every claim below was read in the cited file or found with a repository-wide `grep` at that base. Nothing was built, no test was run and no benchmark was measured. A citation is `file:symbol`; line numbers are from the base commit and drift.

Scope: the four accepted items of [ADR 0044](../adr/0044-presentation-surface-and-agent-boundaries.md). Items 5 and 6 are deferred by the owner and are not audited. This audit does not replace the evidence the ADR lists under "Required evidence before acceptance" (replay/render benchmarks, mailbox pressure and ordering measurements, a surface-authority security review). `docs/research/0044-evidence-table.md` covers the ADR's own claims against its sources; this file checks the code.

## Result

| # | Accepted item | Verdict | Deciding evidence |
|---|---|---|---|
| 1 | `omp-journal` is the durable event authority; `omp-session` is its materialized fold | **holds** | `session::Session::commit` appends to the journal, then folds the same entry; `Session::restore` / `rebuild_all` replay through the same `Session::apply` |
| 2 | `omp-chat` semantic projections and typed `CardView`; shared views extracted only on measured duplication | **holds** | `chat::project` projects a `Dom` replica; `chat::cards::CardView` has no user outside `omp-chat`; no shared presentation crate exists |
| 3 | `omp-tui` is the terminal owner and final ANSI materializer; TSP is a presentation adapter with cell fallback | **holds**, scoped to the interactive session; three narrow exceptions outside it (D-1 to D-3) | `omp-tui` cannot reach journal or tool crates; `chat::tsp` is a presenter; `Host::fallback_tsp` and `OMP_TSP=0` give cell rendering |
| 4 | `IrcTraffic` is an internal typed envelope; no RFC IRC compatibility, no transport redesign | **holds** | `journal::data::IrcTraffic` rides `EnvEvent::IrcTraffic` over an in-process `flume` mailbox and is journaled as a `<notice kind=irc>` |

No item diverges in a way that needs a code change to satisfy the ADR as accepted. The caveats below are findings for the owner, not blockers.

## Item 1: journal authority, session as fold

Holds.

- `omp-session` declares itself the "only mutable owner of a session journal and DOM" whose live writes are "committed to the journal before the exact appended entry is folded" (`crates/session/src/lib.rs`, crate doc).
- Write path: `Session::commit` (`crates/session/src/session.rs`) calls `self.journal.append(draft)` (`Journal::append`, `crates/journal/src/lib.rs`), pushes the returned `Entry`, then calls `self.apply(&entry)`. The fold is applied only to an entry the journal already returned.
- Replay path: `Session::open` / `open_with_blob_store` go through `Session::restore`, which calls `rebuild_all`; that loop calls the same `Session::apply` (`crates/session/src/fold.rs`) per entry and re-derives prior-jump chains with `rederive_chain`. Live and replay share one fold.
- No other production writer to a session journal. `Journal::create` / `Journal::open` / `journal.append` are called outside `omp-journal` and `omp-session` only from test modules (`app/src/gc_cmd.rs`, `driver/src/consult.rs`, `driver/src/sessions.rs`, `envd/src/blobs.rs`; each after its `#[cfg(test)]`) and from `app::smoke_test::probe_storage`, which creates an empty journal in a temp directory and deletes it.
- `SessionAuthority` (`crates/contract/src/session.rs`) is documented as "runtime indexes only", rebuilt from live sessions, "must not become a second durable source of truth".

Other durable stores exist. None is a session event store, so they do not contradict the item, but they are the places a second authority could grow:

- `envd::schedules::ScheduleJournal`: an append-only SQLite journal for schedule declarations and firings, owned by `omp-envd`.
- `chat::history`: a SQLite prompt index. Its module doc says it "is not a second session transcript".
- `ai::session::store::SqliteConversationStore`, driven by `ConversationSessionPlanner`: a durable conversation DAG with provider-side state bindings and turn replay, `driver::registry::production_assembly_with_catalog` opens one on `credentials.db`. The gRPC inference service (`serve/src/inference.rs`) calls `create_conversation` and `stage_turn_replay`, and builds its request history with `omp_session::projection::project_thread_history` (lines 525 and 598), so the journal supplies that history. No call to `create_conversation` or `stage_turn_replay` exists in `omp-agent`, `omp-driver` or `omp-chat`. Whether the provider-side conversation DAG can diverge from the journal over a long run was not checked.

## Item 2: chat projections and CardView

Holds.

- `omp-chat` documents itself as a "projection-only interactive actor over the OMP session patch stream" (`crates/chat/src/lib.rs`). `chat::project` is a "pure projection from an actor-owned session DOM replica to transcript blocks" (`crates/chat/src/project.rs`); the replica is `Presenter::replica: Dom`, seeded with `Dom::from_snapshot` (`crates/chat/src/host.rs`).
- Typed cards: `CardView` and `CardRegistry` live in `crates/chat/src/cards/mod.rs`. `CardView` borrows the tool element's `input`, `result`, `diag`, `notices`, `usage`, `status`, `output` and `started`. Neither type is referenced outside `crates/chat/`.
- `omp-chat` has no production writer to a session. `Session::create` appears in its tests and in `chat::gallery`, which builds a deterministic scratch journal for the card gallery and is not the user's session.
- Only `omp-app` depends on `omp-chat`. `CardView` and `CardRegistry` are not referenced in `crates/gui`, `crates/webview` or `crates/serve` (grep). No crate under `crates/` is named for shared presentation views. The "extract only on measured duplication" clause therefore holds trivially: nothing has been extracted and no measurement exists.

Adjacent layer, not examined further: `omp-tools` builds tool-authored render trees (`crates/tools/src/render/*`, `omp_tool::render::RenderFold`, TML element trees) and a gallery fixture set (`crates/tools/src/gallery.rs`) alongside the chat cards. How that layer and `CardView` divide the work was not traced.

## Item 3: omp-tui ownership, TSP as adapter

Holds for the interactive session. Three narrow exceptions sit outside it.

Terminal ownership and ANSI materialization:

- `omp-tui` depends only on `omp-core`, `omp-macros`, `omp-snapcompact` and `omp-vocab` (`crates/tui/Cargo.toml`). It cannot reach the journal, session or tool crates, so it cannot be journal or tool authority.
- Raw-mode and lifecycle: `crates/tui/src/terminal.rs` ("Process-wide terminal lifecycle, raw-mode ownership, and emergency restore"); device resolution in `crates/tui/src/tty.rs`.
- Production ANSI/OSC byte emission for the TUI, chat, TSP and tool-render paths is inside `crates/tui`. `crates/chat/src` contains escape literals only after its `#[cfg(test)]` boundaries. `app::render_cmd` produces styled output through `omp_tui::frame_ansi` (`crates/tui/src/debug.rs`).
- No crate other than `omp-tui` (and `omp-e2e` tests) uses `tcsetattr` or `cfmakeraw` except `app::auth_cli` (D-1).

TSP as a presentation adapter:

- `crates/tui/src/tsp/mod.rs` owns the wire. `OMP_TSP=0` turns it off: "no probe, no surface, cell rendering only". `Host::fallback_tsp` (`crates/chat/src/host.rs`) returns the epoch to cell drawing when DA1 answers before a `hello` or the optimistic window expires.
- `chat::tsp` states it is "deliberately a presenter, not a second chat tree" (`crates/chat/src/tsp.rs`).
- No crate outside `omp-tui`, `omp-chat` and `omp-e2e` references TSP. TSP is not used by `omp-driver`, `omp-agent`, `omp-collab` or `omp-rpc`, so it is not an inter-agent transport.
- TSP events enter the host through `Host::drain_tsp` → `route_tsp_event` / `route_tsp_send`. A `send` reaches `Presenter::send_prompt`, the same path as typed input. An `Action` event is turned into `HostCommand::Approve` only when a host-owned approval overlay is active and `ApprovalPrompt::action_decision` (`crates/chat/src/overlays/mod.rs`) maps the action; otherwise it is ignored. A surface can therefore answer a pending approval exactly as a keypress can, and nothing more. The ADR's security-review evidence (a surface client cannot gain authority by subscribing to presentation events) is still not produced.

Exceptions (production escape sequences or termios outside `omp-tui`):

- **D-1** `crates/app/src/auth_cli.rs`: OSC 8 hyperlinks (`OSC8_OPEN`, `OSC8_CLOSE`), `ERASE_LINE`, and a `tcgetattr`/`tcsetattr` guard that hides typed input. This is the CLI auth prompt, outside the TUI. Whether it can run while a TUI session holds the terminal was not checked.
- **D-2** `crates/collab/link.rs`: OSC 8 and QR-code ANSI colour (`QR_ANSI_DARK_ON_LIGHT`, `ANSI_RESET`) for the collaboration link.
- **D-3** `crates/app/src/main.rs` `install_panic_hook`: writes `\x1b[31m` to stderr.

Not exceptions: `omp-shell` and `omp-shell-builtins` emit ANSI as command output (`ls`, `progress`, prompt, readline), which is tool output rather than TUI materialization; `driver::subagent::hub::control_key` and `webview` build key input bytes, not terminal output; `ai`, `observability`, `envd`, `tools::render::exec` and `driver::cleanse` only detect or strip escapes.

## Item 4: IrcTraffic as an internal envelope

Holds.

- `IrcTraffic` (`crates/journal/src/data.rs`) is a `serde` struct ("typed payload of a journaled IRC transcript observation") with `direction`, `from`, `to`, `body`, `reply_to`, `pool`, `mode` and `timestamp_ms`, under `deny_unknown_fields`. It has no framing, command grammar or line format.
- Carriage: `EnvEvent::IrcTraffic` (`crates/contract/src/env_event.rs`). `EnvEvent` derives only `Clone, Debug`, and its doc calls it "ephemeral transport". Delivery is `SessionMailbox::try_send_env` / `send_env` (`crates/contract/src/mailbox.rs`) over `UpMailbox(flume::Sender<Up>)` (`crates/agent/src/contract_impls.rs`): an in-process channel.
- Authentication: peer traffic is built in `driver::subagent::hub::deliver_authenticated_peer` after a `SessionAuthority` lookup; work-pool results pass `workpool::authenticate_target` before `send_env` (`crates/driver/src/subagent/workpool.rs`).
- Journaling: `agent::dispatch` handles `EnvEvent::IrcTraffic` with `append_irc_traffic` (`crates/agent/src/env.rs`), which patches a `<notice kind=irc>` into the active turn, so it replays through item 1's fold.
- No RFC IRC claim or wire: `PRIVMSG`, `RFC 1459`/`2812`, port 6667/6697 and `irc://` do not appear in any crate or README. Other uses of "IRC" are labels (`tools::eval` runtime summary, `tools::render::hub`, a config key in `app/tests/config.rs`).
- No cross-process or cross-machine carriage of `IrcTraffic`: `EnvEvent` is not serialized, and neither `IrcTraffic` nor `EnvEvent` is referenced in `crates/collab`, `crates/serve` or `crates/rpc` (grep).

## Not verified

- No build, test or benchmark was run. Verdicts rest on reading and `grep`.
- Journal-before-ack, mailbox ordering, cancellation and backpressure behaviour (item 5's concern) were not examined.
- `grep` for escape literals covers the forms `\x1b`, `\x1B` and `\u{1b}`. ANSI built through other means (a crate that emits styles by name) was not searched.
- The relationship between `tools::render` and `chat::cards` is listed above as open.
