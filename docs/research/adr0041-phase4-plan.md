# ADR 0041 phase 4: slice plan

Status: plan only. No production code, test or ADR text is changed by this note.
Target commit: `origin/omp2` at `a8a081e99c` (2026-12-04). Every `path:line` below was read at that commit and drifts.
v1 reference: `upstream/main` at `579da1d661` (the commit ADR 0041 measures), read with `git show`.
Authority: `docs/adr/0041-native-surfaces-over-tsp.md` (phase table row 138, `Phase 4 partly done` 338, `Phase 4 not done` 360), `docs/adr/TASKS.md:326`, `docs/audits/pr-deferred-adr-audit-2026-10-21.md:85-87` (items 0041-C, D, E), `AGENTS.md` (Docs Ledgers, fresh base), skills `omp-adr-plan`, `omp-slice-plan`, `omp-pre-pr`, `remote-build-verification`.
This is a development aid. It does not change ADR 0041's status, and phase 4 stays "owner decision per item".

## 1. What phase 4 holds, and where each item stands

| Item | Id | State at `a8a081e99c` | Evidence |
| --- | --- | --- | --- |
| `flow` surfaces for print-mode output | 0041-C | The surface type is done and unit-tested; nothing calls it | `Mode::Flow` handling in `crates/chat/src/tsp.rs:375-415` (`present`), `:708-715` (`listening`, `supported`); tests `:1835` and `:1847`. `crates/chat/src/host.rs:4453-4454` builds `Mode::Inline` only. `crates/app/src/print_mode.rs` has no TSP code; its text-mode stdout write is `:322-327` |
| `TERN_BLOB_DIR` | 0041-D | Not defined in code. Blob delivery itself is absent (section 2, F1) | No `crates/` reader. `Encoder::blob` (`crates/tui/src/tsp/frame.rs:146`) has no production caller and no test. `Reply::Blobs` is dropped at `crates/chat/src/tsp.rs:594` |
| Stylesheets | none | API exists, no caller | `Surface::set_stylesheet` `crates/chat/src/tsp.rs:311`, unit test `:1451` |
| `el` builder | none | Done | `ElementTag`, `element_node` `crates/chat/src/tsp.rs:149-180`; the approval form uses it |
| Windows ConPTY input | 0041-E | Decoding done; real-ConPTY proof impossible today | `OSC_PREFIX` `crates/tui/src/tsp/frame.rs:29`, `split` accepts it `:232-237`, test `:358`; routing test `crates/tui/src/terminal.rs:3335`. Windows CI does not run (audit row 0041-E) |

## 2. Findings that shape the plan

**F1. Blob delivery is missing, not only the cache.** omp2's one `image` node is built in `crates/chat/src/cards/read.rs:55-88` with props `src: artifact://sha256/<hash>` and `mime` (line 75). v1's wire type for `image` has `blob` ("content address (sha256 hex) of a blob sent with verb `b`") and `builtin`, and no `src` (`packages/wire/src/tsp.ts:249-253`). No production code sends verb `b`. The ADR phase 2 row says "images via blobs ... Done". Whether a real Tern draws an `image` with only `src: artifact://...` is **not verified**: the reference applier `crates/tui/src/tsp/doc.rs` does not look at image props, so no existing test would notice. `TERN_BLOB_DIR` only short-circuits `b` uploads, so it cannot be defined before uploads exist. Audit row 0041-D already says the item "needs a definition against those, or removal from the ADR".

**F2. The chat surface has no handle on image bytes.** `CardView` carries a hash and a media type, not bytes (`crates/chat/src/cards/mod.rs:145`). `BlobStore` appears in `crates/chat` only inside tests. v1 solved this with a process registry (`packages/tui/src/native/blobs.ts`: `registerNativeBlob`, `getNativeBlob`) filled by `describe()`. omp2 needs a different seam; it is the open design point of S2.

**F3. `TERN_*` naming.** ADR Decision item 6 (Opt-out and debugging) says "No `PI_*` or `TERN_*` names". That reads as names omp defines. `TERN_BLOB_DIR` is Tern's variable, which v1 only reads (`backend.ts:18-25`, `:665`). Reading it is consistent with the intent but needs an explicit line in the ADR so nobody has to guess.

**F4. Print mode's stdout is a contract.** `print_mode.rs:3-6` says the only bytes on stdout are the final response; test `text_mode_stdout_is_only_the_final_response` (`:2483`) pins the text. A flow surface writes APC strings, so it may exist only when stdout is a terminal, never when it is captured.

**F5. Print mode has no terminal and no `hello`.** The chat host gets `hello` from the startup probe (`ProbeResults::tsp`, `crates/tui/src/graphics.rs:765`, `negotiate` `:803`). Print mode never probes. `negotiate`/`negotiate_async` open `/dev/tty` on Unix and return an empty result elsewhere, which falls back to plain text.

**F6. No end-to-end harness for print mode.** `crates/e2e/tests/p7_tsp.rs:272-340` spawns `omp chat` with stdout piped and the TSP stream on `OMP_TTY`. `ScriptedInference` (`crates/e2e/src/support/scripted.rs`) is in-process only, and a grep of `crates/e2e` and `crates/app/tests` finds no test that runs `omp` in print mode with a provider. A real-PTY proof of flow in print mode is therefore not available without new harness work.

**F7. The fake Tern does not model blobs or styles.** `tern_hello` (`p7_tsp.rs:705-732`) advertises `settle`, `adopt`, `dock`, `flow`; neither it nor the chat test oracle `Tern` (`crates/chat/src/tsp.rs:1509`) reads `b`, answers `blobs` or reads `s`.

## 3. Owner decisions

Phase 4 is decided per item. Each row gives a recommendation; a slice starts only on its row's answer. If an answer is "no", the ADR text for that item is removed or marked declined instead.

| # | Question | Recommendation | If declined |
| --- | --- | --- | --- |
| 1 | Build the print-mode `flow` caller? | Yes, text mode only, gated: stdout is a terminal, `TERM_PROGRAM=tern`, no multiplexer, `OMP_TSP` not `0`, `hello` advertises `flow`. `--mode json` and every captured stdout stay byte-identical | Mark 0041-C declined in the ADR |
| 2 | Deliver image bytes with verb `b` (and the `blobs` query)? | Yes. It corrects the phase 2 image path and is the prerequisite of 3 | Record that read-card images are not drawn natively; remove "images via blobs" from phase 2 |
| 3 | Read `TERN_BLOB_DIR`? | Yes, after 2, as a read-only use of Tern's variable; add one sentence to ADR Decision item 6 saying so | Remove the item from the ADR (the audit's second option) |
| 4 | Call `set_stylesheet`? | No. v1 uses none, decision 3 says Tern's theme and no palette, and no consumer exists. Whether to delete the unused method is a follow-up | Nothing to build; record it |
| 5 | Windows ConPTY | No code slice. Record "decode proven by unit tests; real ConPTY unverified; needs a Windows runner" | n/a |

## 4. Slice order

Order rule: first the slice whose seams already exist and whose unknowns are smallest, then the dependent chain, then the conditional one. Slices are one PR each, additive, and each carries its ledger update (`Status in omp` of ADR 0041, its `STATUS.md` row, `TASKS.md:326`) in the same PR.

| Slice | Item | Gate | Depends on | Crates | Relative size | First failing test |
| --- | --- | --- | --- | --- | --- | --- |
| S1 `print-flow` | 0041-C | decision 1 | none | `omp-chat`, `omp-app` | S-M | `print_flow_is_wanted_only_for_a_tty_stdout_in_tern_outside_a_multiplexer` |
| S2 `blob-delivery` | 0041-D prerequisite | decision 2 | none | `omp-chat`, `omp-tui` | L | `a_read_card_image_part_describes_an_image_node_with_a_blob_id` |
| S3 `tern-blob-dir` | 0041-D | decision 3 | S2 | `omp-chat`, docs | M | `with_tern_blob_dir_the_blob_is_written_aside_then_asked_about` |
| S4 `forms-stylesheet` | stylesheets | decision 4 = yes | none | `omp-chat` | S | `the_forms_stylesheet_is_sent_once_after_open_when_styles_is_advertised` |
| none | 0041-E | decision 5 | none | docs | docs only | n/a |

S1 and S2 do not depend on each other and may run in parallel only when each owns its files (S1: `print_mode.rs` and a new function in `tsp.rs`; S2: `cards/read.rs`, the blob ledger in `tsp.rs`). Both edit `tsp.rs`, so a single integration owner serialises them.

### S1 `print-flow`

**Boundary.**
- `omp_chat::tsp::print_flow_wanted(stdout_is_tty: bool, inside_multiplexer: bool, var: impl Fn(&str) -> Option<String>) -> bool`: `stdout_is_tty` and `TERM_PROGRAM` equals `tern` (case-insensitive, as `host.rs:4426` does) and `omp_tui::tsp::probe_wanted(inside_multiplexer, var)` (`crates/tui/src/tsp/mod.rs:56`).
- `omp_chat::tsp::print_flow(writer: &mut impl io::Write, hello: Hello, text: &str) -> io::Result<()>`: `Surface::new(hello, Mode::Flow, false)`, one finalized assistant block built from the public `RenderedBlock` fields (the test helper `make_block` at `tsp.rs:1148` shows the shape), `present`, then `close(keep: true)`. A `hello` without `flow` returns `ErrorKind::Unsupported` before writing (already true at `tsp.rs:386`).
- `print_mode.rs`: at the final write (`:322-327`), when the mode is text and `print_flow_wanted` holds, call `omp_tui::graphics::negotiate_async` once; with `ProbeResults::tsp` present call `print_flow`; on `Unsupported`, no `hello` or any I/O error write the plain text exactly as today. Never both.

**Acceptance.**
1. Stdout not a terminal: no APC or OSC byte on stdout, even with `TERM_PROGRAM=tern`; bytes equal today's.
2. Terminal, Tern, `flow` advertised: stdout carries one `open` (mode `flow`, `listen:false`, no `adopt`, no role), frames, and `close` with `keep:true`. Applied through the oracle, the document holds one settled assistant node carrying the response text and no composer or status node.
3. Tern without `flow`: plain text, byte-identical to today, nothing written for the surface.
4. Tern that never answers the probe: plain text after a bounded delay (the probe timeout), no hang.
5. Failed or cancelled turns and `--mode json` never open a flow surface; exit codes and stderr are unchanged.

**Failing tests, written first.**
- `crates/chat/src/tsp.rs` tests: `print_flow_is_wanted_only_for_a_tty_stdout_in_tern_outside_a_multiplexer` (truth table over tty, `TERM_PROGRAM`, multiplexer, `OMP_TSP=0`); `print_flow_presents_the_response_as_one_settled_block_and_keeps_it` (open fields, node settled, no `composer`/`status`, close `Kept`); `print_flow_without_the_flow_feature_writes_nothing`; `print_flow_splits_a_response_larger_than_the_apc_limit` (a 200 KiB response against `apc: 65536`, reassembled equal by the oracle).
- `crates/app/src/print_mode.rs` tests: `print_output_is_plain_unless_stdout_is_a_tern_terminal_with_flow` over a pure selector the call site uses. `text_mode_stdout_is_only_the_final_response` must stay green unchanged.

**Non-goals.** Streaming flow while the turn runs, tool cards in flow, `--follow-up` rendering beyond the existing single final response, any chat-host change, blobs, stylesheets.

**Risks.** The probe writes queries to `/dev/tty` and costs latency when the terminal does not answer, so the `TERM_PROGRAM` gate comes first. stderr (`Working...`) and the flow surface share the terminal; the response is written once after the turn (`:322`), so frames never interleave with progress. End-to-end proof is missing (F6): the PTY write path is proven only through the writer-based tests; say so in the PR.

### S2 `blob-delivery`

**Boundary.**
- `cards/read.rs` `describe` emits `image` with `blob: <sha256 hex>` and `mime`, replacing `src` (an additive-only exception that decision 2 must authorise).
- A `BlobSource` trait (hash to optional bytes) that the host injects into `Surface`, backed by the session's `BlobStore`. Where `Host` gets that store is unresolved (F2) and is the first thing S2 settles by reading, before any code.
- `Surface` keeps a per-connection ledger of blob ids, collects `image.blob` ids from the ops of a frame before sending it, and handles `Reply::Blobs` (`tsp.rs:594`).

**v1 behaviour to port** (`packages/tui/src/native/backend.ts` at `579da1d661`): each blob crosses the pty at most once per connection (`#blobs` map, `"sent"` marker); no `blobs` feature means inline `b` at once (`#uploadBlobs` `:649-676`); with the feature, ask first (`q blobs`), pair each reply with the oldest outstanding query, send inline only the ids a reply lacks (`#onBlobsReply`); a query unanswered for 3 s (`BLOB_REPLY_MS` `:128`) sends its ids inline; expired queries are kept only to pair late replies, at most 16 (`:130`); a reset (resume, fresh surface after `gone`) bumps an epoch so late results are dropped and the terminal is asked again (`#resetBlobs`); frames never wait for blobs (module doc `:24-25`); `b` carries `id` and `mime` (`blobParams` `:159-165`); the recorder keeps the bytes even when they bypassed the pty, so `surface-play` can replay (`#onBlobsReply`).

**Acceptance.** An image part in a read result reaches the oracle as bytes whose sha256 equals the node's `blob`, once per connection; asking and inline fallback follow the list above; a response with no image part produces the same frames as today; `OMP_TSP=0` and the cell path are untouched; credits and frame numbering are not affected by `b` or `q` messages.

**Failing tests, written first.**
- `cards/read.rs`: `a_read_card_image_part_describes_an_image_node_with_a_blob_id` (kind `image`, `blob` equals the hash, `mime` kept, no `src`).
- `tsp.rs`: `without_the_blobs_feature_the_bytes_go_inline_once_before_the_frame`; `with_the_blobs_feature_the_terminal_is_asked_first` (a `have` reply sends no `b`; a reply without the id sends one); `a_blobs_query_with_no_reply_falls_back_to_inline_after_the_deadline` (the existing `now: Duration` parameters give a fake clock); `a_new_epoch_resets_the_blob_ledger_and_ignores_a_late_reply`; `an_unknown_blob_hash_keeps_the_frame_and_drops_only_the_image`; `a_blob_over_the_joined_limit_is_not_sent` (`MAX_JOINED_BYTES` is 24 MiB, `tui/src/tsp/mod.rs:36`; base64 inflates 4/3, so the raw cap is derived as 18 MiB; confirm against the encoder before relying on it).
- `crates/tui/src/tsp/frame.rs`: `blob_messages_round_trip_through_the_reader` (`Encoder::blob` has no test today).
- The chat test oracle `Tern` learns `b` and answers `blobs`; the P7 `FakeTern` gets a `blobs` feature switch.

**Non-goals.** `TERN_BLOB_DIR`; assistant `Artifact` images (`crates/chat/src/project.rs:626` renders them as cell components, not TSP nodes); any new node kind.

**Risks.** Plumbing a byte source into `Host` may touch more files than expected; hashing and base64 of large images on the render path; unknown behaviour of a real Tern for `image` (F1) stays unverified until the owner replays a recording.

### S3 `tern-blob-dir`

**Boundary.** `Surface::set_blob_cache(Option<PathBuf>)`; `Host` reads `TERN_BLOB_DIR` once where it builds the surface (`host.rs:4453` area), treating empty as unset. `crates/tui/README.md` lists the variable beside `OMP_TSP_RECORD`; ADR Decision item 6 gets its one sentence.

**Behaviour** (v1 `cacheBlob` `:140-157`, `#cacheBlobs` `:679-685`): with the `blobs` feature and a directory, write `<dir>/<id>` to a temporary name then rename, skip when the file exists, never create the directory (only Tern may), then ask `q blobs` about the ids; any write failure only means the bytes go inline. Without the feature the variable is ignored.

**Acceptance.** With a writable directory the image bytes never appear in the pty output and the file holds exactly the node's bytes; a missing or read-only directory yields inline `b` and no directory is created; an existing file is not rewritten; a stale write finishing after an epoch change asks nothing.

**Failing tests, written first** (all in `tsp.rs`, with a `tempfile` directory injected through `set_blob_cache`, never the process environment): `with_tern_blob_dir_the_blob_is_written_aside_then_asked_about`; `a_blob_dir_write_failure_falls_back_to_inline_bytes_and_creates_nothing`; `an_existing_cache_file_is_not_rewritten`; `a_blob_dir_is_ignored_without_the_blobs_feature`; `a_cache_write_finishing_after_an_epoch_change_asks_nothing`; `a_blob_id_that_is_not_64_hex_characters_is_never_joined_to_the_directory`. P7 `tsp_a_blob_dir_serves_an_image_without_bytes_on_the_pty` only if a replayed session fixture with a read-card image can drive it; otherwise record it as unproven.

**Risks.** The write must not block the render loop (run it on the blocking pool and re-enter through the host's wake path; settle this in S3's first read). `TERN_BLOB_DIR` may name a path on another machine when omp runs over ssh inside Tern; the fallback is correct (Tern answers "not held", the bytes go inline), so no gate on locality is needed.

### S4 `forms-stylesheet` (only if decision 4 is yes)

**Boundary.** One call to `Surface::set_stylesheet` after `open`, name `omp-forms`, CSS scoped to `.omp-approval` (the class set at `tsp.rs:184`), layout properties only.
**Failing tests, written first.** `the_forms_stylesheet_is_sent_once_after_open_when_styles_is_advertised`; `the_forms_stylesheet_is_not_sent_without_the_styles_feature`; `the_forms_stylesheet_sets_layout_only_never_colours` (rejects `color`, `background` and friends, enforcing decision 3); `the_forms_stylesheet_is_sent_again_on_a_fresh_surface_after_gone`.
**Risk.** Whether a kept surface (`adopt`) keeps its stylesheet is not known; the last test assumes it does not.

### Windows ConPTY (0041-E)

No code slice. The OSC 877 decoding and routing already have unit tests (`frame.rs:358`, `terminal.rs:3335`). A real ConPTY run needs a Windows runner that does not exist. The only change is a documentation line in the ADR and audit that names that gap.

## 5. Verification plan

Per `AGENTS.md` and `remote-build-verification`, no cargo runs on this Mac; compile and test on BuildBuddy.

- Per slice: `just remote check-pkg omp-chat` (plus `omp-tui` for S2, `omp-app` for S1), `just remote remote-plain-test <crate>`, count only a visible nextest `Summary` line.
- Before opening a PR (`omp-pre-pr`): `just lintx-ratchet`, `just lint-editing-discipline`, `just check-adr-bookkeeping`, `just adr-seals`, then `just lint`.
- `just e2e-p7` when S2 or S3 touch the P7 oracle. Where it ran is stated in the PR.
- Each slice's PR carries the ledger update and lists the tests above by name.

## 6. Not verified, not run

- Nothing in this note was compiled or tested; it reads source and git history only.
- Real Tern behaviour for `image` with only `src` (F1), for `flow` in print output, and for `TERN_BLOB_DIR` is unverified; every proof planned here runs against a scripted fake Tern.
- The raw 18 MiB cap in S2 is derived from `MAX_JOINED_BYTES` and base64 expansion, not read from an encoder limit.
- ADR 0034 amendment (`TASKS.md:327`) and the GUI host decision are separate items and stay out of phase 4.
