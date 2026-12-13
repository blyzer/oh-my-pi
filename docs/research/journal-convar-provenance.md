# Journal convar provenance: how to keep who-wrote-it across resume

Scope: the durable record of session convar writes in the session journal, and what a resumed session can know about who made each write.
omp2 pin: `omp2@e86359918c` (`origin/omp2` when this note was written, 2026-12-12).
Upstream pin: none.
Class: **d** (propose something better suited to omp2's architecture). Docs only when written; option A2 is implemented on `feat/journal-convar-provenance-a2`.

**Selected: option A2 (owner, 2026-12-13).** Typed origin tokens on journaled session convar writes: `session:user`, `session:script`, `session:model`; the legacy token `session`, `director` and anything unrecognised read as `unknown`. A migration is authorized only if the implementation turns out to need one. A2 needs none: no `GENESIS_VERSION` bump, no journal rewrite. Sections 1 to 5 are the proposal as written, kept for the record; section 7 records what was built.

All `path:line` cites are at the pin above. Claims that rest on a missing hit are marked **UNVERIFIED**.

## 1. Problem

### What is journaled today

- A session convar write is a `patch@1` DOM operation on a `<var>` node under the fixed `<meta><con>` container. The genesis fold creates the container (`crates/session/src/fold.rs:56`).
- `ConWrite` has three fields: `name`, `value`, `origin` (`crates/session/src/components/con.rs:10-19`).
- `con_write_txn` updates an existing node with two `Op::Set` ops (value, then origin) or inserts a new node with `name`, `value` and `origin` (`con.rs:87-99`). The origin is the custom prop `custom:origin` (`con.rs:72`; wire form `custom:` at `crates/vocab/src/lib.rs:626-628`).
- `con_writes` reads the nodes back. A `<var>` without an `origin` prop is dropped (`con.rs:51-55`, the `?` on line 54).

### What `origin` is not

The brief said a write carries no provenance. That is nearly right, but the field exists. It is a free string and it does not say who wrote the value.

- The console journal always writes the constant `"session"` (`crates/driver/src/headless/con_journal.rs:44-45`, `:190-194`).
- Director bindings write `"director"` (`crates/contract/src/director.rs:1658-1667`).
- A test writes `"session"` by hand (`crates/con/tests/cfg.rs:55`).
- Nothing reads it. `hydrate` passes only name and value (`con_journal.rs:331-337`). The prompt projection reads only name and value (`crates/agent/src/prompt/projection.rs:116-125`).

So `origin` today means "which layer". It never means "which actor". Every journal on disk has `session` or `director` there.

### What the writer can see

The live context publishes `(name, value)` only. The channel carries no source (`crates/con/src/ctx.rs:651-657`, publish call at `:1427-1436`). `ConJournal::collect` drains that channel into a map of name to value (`con_journal.rs:159-165`). The source is already gone before the journal is written. A later change must carry the source through this channel.

### What resume does

- `hydrate` calls `Ctx::restore_session_write(name, value)` for every write (`con_journal.rs:331-337`).
- That runs the text `name value` as `Source::Session` (`ctx.rs:1618-1624`).
- `Source::Session` maps to `Origin::Session` (`ctx.rs:87-91`).
- `statement_source` maps every origin except `Script`, `Class` and `Project` to `SetSource::Code` (`ctx.rs:2329-2337`). Code is the trusted source. The `READONLY` and `UNSAFE` gates apply to `SetSource::Script` only (`ctx.rs:1470-1477`).
- The write lands in the session layer. `Layers::persisted` includes the session layer (`crates/con/src/layers.rs:219-224`). `dump` uses it, and `writecfg` calls `dump` with session defaults included (`crates/con/src/dump.rs:126-151`, `ctx.rs:1626-1636`).

So after resume, every journaled write looks like a trusted user write that `writecfg` will save.

### The model tag that is lost

- ADR 0072 is `Status: proposed` (`docs/adr/0072-convar-authority-gates.md:3`).
- D2 says `SetSource` MUST gain `Model`, and model writes must be session-only, tracked, and excluded from `dump` and `writecfg` (`:187-197`). D3 makes the `config` device write as `Model` (`:198`).
- **At this pin none of that is in code.** `SetSource` has three values: `Code`, `Script`, `Replication` (`ctx.rs:53-61`). `Layers` has no model field (`layers.rs:130-142`). A search for `SetSource::Model`, `model_writable` and `Layers::model` under `crates/` finds nothing. The ADR says the same (`:458`).
- The model tag would live in memory only. It cannot survive resume, because the journal does not record it.

### The interim fail-closed rule and its cost

The owner describes an interim rule that is being added: on replay, writes to `model_writable` variables are restored model-tagged. **UNVERIFIED:** this rule is not in the tree at the pin. I describe it from the brief.

The rule is safe. It has a cost:

- A user's own session write to a `model_writable` variable is also restored model-tagged. `writecfg` then skips it.
- The user set `x`, resumed, ran `writecfg`, and `x` is missing from the file. This is silent.
- Every write to such a variable gets this treatment for the life of the journal. The rule cannot tell the user's write from the model's.

The cost is small today because no variable is `model_writable` (the ADR says the allowlist starts empty, `:198`). It grows with each variable added to the allowlist.

The fix is to record who wrote the value, so replay can tell the two cases apart.

## 2. Requirements

### (a) Versioning of the con container or write record

- A reader must be able to tell a record written before provenance existed from one written after.
- The marker must work without a migration of old journals.
- Today the only version in the journal is `Genesis::version`, currently `1` (`crates/journal/src/data.rs:15`, field at `:22`). It is written once at genesis (`crates/session/src/session.rs:295-300`).
- A journal file is append-only. A version in the genesis cannot change for a journal that already exists.

### (b) Backward reading

- An old journal has no provenance. It must load.
- Its writes must read as explicit `unknown`. They must never read as `script` or `user`.
- The reader must not guess from `origin = "session"`. That string means "session layer" and is on every old write.
- Precedent for reading older shapes exists: `legacy_handoff_document` reads two older DOM shapes (`crates/session/src/fold.rs:873-886`), tested at `crates/session/tests/projection.rs:479`.

### (c) An explicit provenance enum on disk

Proposed set: `user | script | model | unknown`.

Why this set, against what the engine has:

| On-disk value | Maps from | Reason |
| --- | --- | --- |
| `user` | A write typed by the human at the console or a settings panel. Today that is `SetSource::Script` with `Origin::Script("console")` (`ctx.rs:868`, `:92`). | `writecfg` may keep it. |
| `script` | A cfg or `exec` script, or trusted host code (`SetSource::Code`, `ctx.rs:53-61`). | Not typed by the user, not model. The engine already treats them alike for gates (`ctx.rs:2332-2337`). |
| `model` | `SetSource::Model`, once ADR 0072 D2 lands (`docs/adr/0072-convar-authority-gates.md:187-197`). | Must never reach `writecfg`. |
| `unknown` | Any journal write with no provenance, or with a token the reader does not know. | Fail closed. |

Notes on the set:

- `SetSource::Replication` has no value. Replica patches are not published to the journal (`ctx.rs:1427`, the `source != Replication` test).
- `user` and `script` are one `SetSource` today (`Script`). Telling them apart needs a new signal at the writer. The console path knows it is the console (`Origin::Script("console")`). Whether the owner wants the split is a question for section 4. If not, merge them into `user`.
- Director bindings (`origin = "director"`, `director.rs:1665`) are neither the user's choice nor the model's. The engine says as much: a director engagement "is not the user's choice" (`layers.rs:226-228`). I read legacy `director` as `unknown`. The owner may want a fifth value `director`.

### (d) Forward behaviour: an older binary reads a newer journal

There are three ways to behave. Each option in section 3 picks one.

| Behaviour | Meaning | Safety |
| --- | --- | --- |
| Refuse | The old binary will not open the journal. | Safest. Blocks downgrade. This is what the journal does for a newer genesis version or an unknown kind: `JournalError::NewerGenesisVersion` and `NewerRevision` (`crates/journal/src/lib.rs:310-336`, `:449`, `:478-480`). |
| Ignore the field | The old binary loads the journal and does not see provenance. | The old binary replays model writes as trusted. It has no model concept, so nothing gets worse than today. |
| Degrade | The old binary loads, and warns. | Same as ignore, plus a message. Nothing exists to emit it today. |

What the code does with an unexpected prop today: `PropKey::from_str` turns any unknown name into `PropKey::Custom` (`crates/vocab/src/lib.rs:605-610`). `Patch` has no `deny_unknown_fields` and holds ops as raw JSON (`crates/journal/src/data.rs:760-768`). `con_writes` reads three props and ignores the rest (`con.rs:51-55`). So an extra prop or an extra token loads in an old binary. It is ignored.

### (e) Persistence rule

- Only provenance known to be non-model may become `writecfg`-eligible. That is `user` and `script`.
- `model` and `unknown` are never eligible.
- A later user write replaces a model tag. ADR 0072 D2 already says so (`:187-197`). The journal must replace the provenance in the same transaction as the value.

## 3. Format options

All three keep the session crate's rule that con writes are ordinary `patch@1` ops (`con.rs:135-139`).

### Option A: a field on the existing `<var>` record

Two encodings. Neither changes the journal kind, `Patch`, or `GENESIS_VERSION`.

**A1: a new prop `custom:prov` on the `<var>` node.**

- Encoding: `<var name value origin prov>`. `prov` is one of `user`, `script`, `model`. `unknown` is the absence of the prop or any other token.
- Written in the same `Op::Set` / `Op::Ins` as the value (`con.rs:87-99`).
- Version bump: none for the journal. The record version is "has `prov`". An optional marker `custom:v` on the `<con>` container could be set once by a `patch@1` `Op::Set`. It is not needed for reading.
- Backward read: a node without `prov` reads as `unknown`. Old journals load unchanged.
- Forward read by an old binary: ignore the field (see section 2 (d)). The old binary loads and replays as today.
- Migration: **none**.
- Risks:
  - **Stale provenance.** An old binary that rewrites a var sets `value` and `origin` but not `prov` (`con.rs:87-91`). The node then holds a new value and the old `prov`. If the old `prov` was `user` and the old binary wrote the value, a later new binary would call a non-user write `user`. Mitigation: none in-format. This is the main weakness of A1.
  - Writer dedupe skips a write when name and value match (`con_journal.rs:195-198`). A user who sets the same value the model set would keep the `model` tag. The dedupe must compare provenance too.

**A2: typed values in the existing `origin` prop.**

- Encoding: `origin = "session"` stays the legacy value and reads as `unknown`. New writes use `origin = "session:user"`, `"session:script"`, `"session:model"`. Any other token reads as `unknown`. `"director"` stays and reads as `unknown`.
- Version bump: none. The grammar of the token is the version. A future token form is read as `unknown` by this reader.
- Backward read: `session` reads as `unknown`. Old journals load unchanged.
- Forward read by an old binary: ignore the field. `hydrate` never reads `origin` (`con_journal.rs:331-337`). Nothing else in `crates/` reads it (searched for `.origin` and `"origin"` outside `crates/con`; only the three writers and the readers listed in section 1 turned up).
- Migration: **none**.
- Why it fixes the stale problem: every writer, old or new, sets `value` and `origin` in the same pair of ops (`con.rs:89-90`). An old binary that rewrites a var overwrites `origin` with `"session"`. The new reader then sees `unknown`. Stale provenance fails closed by construction.
- Risks:
  - The field changes meaning from "layer" to "layer plus actor". A reader that compared `origin == "session"` would break. None exists at the pin.
  - The dedupe has the same flaw as A1 and needs the same fix (`con_journal.rs:195-198`).
  - `con_writes` drops a node with no `origin` (`con.rs:54`). The new writer must always set it.

### Option B: a parallel provenance map

- Encoding: a second element under `<meta>`, for example a custom tag `<con-prov>` with one child per var: `<p name="x" v="model"/>`. Custom tags are allowed under `<meta>` (`crates/dom/src/txn.rs:800-810`). `con_handle` finds only `KnownTag::Con` (`con.rs:128-133`), so the old reader never sees it.
- Version bump: none for the journal. The map element is the marker.
- Backward read: no map, or no entry for a var, reads as `unknown`.
- Forward read by an old binary: ignore. The map is invisible to it.
- Migration: **none**.
- Risks:
  - Two records that must change together. `con_remove_txn` removes only the `<var>` (`con.rs:106-126`). An old binary leaves orphan entries. A new reader must ignore entries with no var and must check each entry against the value it describes.
  - An old binary that rewrites a value does not touch the map. Stale provenance has no in-format guard. This is worse than A1, because the map is a separate node.
  - More code. Every writer (console journal and director) must update two places.
  - Wider surface for tests.

### Option C: a new record version, fail closed

- Encoding: bump `GENESIS_VERSION` from 1 to 2 (`data.rs:15`). A version 2 journal carries `prov` on every `<var>` (as in A1). Alternatively, widen the closed kind vocabulary with a new kind (`crates/journal/src/kind.rs:35`, `:129-170`).
- Version bump: yes.
- Backward read: a version 1 genesis loads. Its writes read as `unknown`.
- Forward read by an old binary: **refuse.** The old binary stops with `NewerGenesisVersion` or `NewerRevision` (`lib.rs:449`, `:478-480`; tests at `crates/journal/tests/journal.rs:250`, `:277` and `crates/session/tests/newer_journal.rs:12`, `:33`).
- Migration: a genesis cannot be rewritten in an append-only journal. So either (1) existing journals stay version 1 forever and never get provenance, or (2) the owner authorizes a rewrite. **Option (2) is a format migration. It is not authorized.**
- Risks:
  - No downgrade for any journal that is created as version 2.
  - Resumed legacy sessions get no provenance for their later writes (option 1), so the interim rule's cost stays for them.
  - Largest blast radius. The whole journal is refused, not just one field.

### Summary

| | Journal bump | Old journal reads | Old binary reads new | Migration | Main risk |
| --- | --- | --- | --- | --- | --- |
| A1 `prov` prop | none | `unknown` | ignores field | none | stale provenance after old-binary rewrite |
| A2 typed `origin` | none | `unknown` | ignores field | none | field changes meaning; dedupe fix needed |
| B parallel map | none | `unknown` | ignores map | none | two records drift; orphans; stale |
| C genesis v2 | yes | `unknown` | refuses | none, or an unauthorized rewrite | no downgrade; legacy sessions never gain provenance |

## 4. Recommendation

**This is a recommendation. The owner decides.**

I recommend **A2**, with the closed token set `user | script | model`, and `unknown` for everything else.

Reasons:

1. It needs no version bump and no migration. Old journals load and read as `unknown`.
2. It fails closed on its own weak spot. An old binary that rewrites a var overwrites `origin` in the same op pair (`con.rs:89-90`), which resets provenance to `unknown`. A1 and B cannot do this.
3. It touches the fewest places: the writer, `con_writes`, and `hydrate`. No new node, no new tag.
4. An old binary that opens a new journal still loads it.

What A2 costs, in plain terms:

- The `origin` field is overloaded. If the owner dislikes that, A1 plus a rule "a `prov` is valid only if `origin` is the new token form" gives the same safety with a cleaner field. That is a small change to A2, not a fourth option.
- A downgrade works but is lossy. Provenance is dropped as the old binary rewrites vars.

I do not recommend C. It buys fail-closed behaviour that A2 already has for the risky case. It costs downgrade for every new journal.

I do not recommend B. It has the same stale problem as A1 with more moving parts.

Open questions for the owner:

1. Keep `user` and `script` apart, or merge into `user`? Splitting needs a new signal at the writer (section 2 (c)).
2. Legacy `director` writes: `unknown`, or a fifth value `director`?
3. A journal from before this change reads every write as `unknown`, so none of its values reach `writecfg` after resume. That is the interim rule's cost, limited to old journals. Does the owner want an explicit user action to adopt old writes? That would be a policy choice, and it is not proposed here.
4. `unknown` on a variable that is not `model_writable` cannot come from the model if the gate was in force when it was written. Should `writecfg` treat that case as eligible? The brief's rule (e) says no. I follow the brief.

## 5. Test plan

Names are proposals. Locations follow the existing tests.

Writer and reader, in `crates/driver/src/headless/con_journal.rs` tests (the round-trip test is at `:387`):

- `replay_then_writecfg_then_restart_user_write_is_persisted`
- `replay_then_writecfg_then_restart_script_write_is_persisted`
- `replay_then_writecfg_then_restart_model_write_is_never_persisted`
- `replay_then_writecfg_then_restart_unknown_legacy_write_is_never_persisted`
- `model_writes_are_never_persisted_after_resume` (any number of resumes; `writecfg` output never contains the name)
- `user_write_replaces_model_tag_with_same_value` (pins the dedupe fix at `:195-198`)
- `user_preferences_in_config_cfg_survive_resume_and_writecfg` (a value loaded from `config.cfg` is not overwritten or dropped by a resumed model write; layer order at `layers.rs:219-224`)
- `child_scope_resume_keeps_model_tag_and_inherited_values_are_not_persisted` (child tests at `:655`, `:765`, `:776`; inherited layer is excluded at `layers.rs:216-219`)

Format, in `crates/session/tests/` next to `newer_journal.rs`:

- `legacy_journal_fixture_reads_every_con_write_as_unknown` (a checked-in journal written by the current writer; asserts no write reads as `user` or `script`)
- `legacy_director_origin_reads_as_unknown`
- `unrecognized_provenance_token_reads_as_unknown`
- `old_binary_rewrite_resets_provenance_to_unknown` (writes with the current `con_write_txn` over a node tagged `session:user`; asserts the reader returns `unknown`)
- `newer_journal_read_by_older_reader_loads_and_ignores_provenance` (drives the pre-change reader logic against a journal with typed origins; asserts name and value survive)
- If the owner picks C instead: `newer_genesis_version_is_refused` (pattern at `newer_journal.rs:33`).

Engine, in `crates/con/tests/`:

- `restore_with_provenance_model_is_session_only_and_excluded_from_dump` (after ADR 0072 D2)
- `restore_with_provenance_unknown_is_excluded_from_dump`
- `restore_with_provenance_user_and_script_are_dumped`

Each test above must fail first, then pass.

## 6. Authorization

**No format migration is authorized. This document proposes; the owner selects.**

Authorized by the owner on 2026-12-13: option A2. A migration is authorized only if the implementation needs one; A2 needs none (no version bump, no rewrite of an old journal). Section 7 records the implementation.

## 7. Implementation (option A2, 2026-12-13)

Base: `origin/omp2` at `4ae6d754cd` (the owner's base; the pin in the header, `e86359918c`, is older). Branch: `feat/journal-convar-provenance-a2`.

### Encoding

- Tokens in the existing `origin` prop: `session:user`, `session:script`, `session:model`. The legacy `session` and `director` values read as `unknown`. Any other value (for example a token a newer build wrote) makes `Session::restore` refuse the whole session with `SessionError::UnrecognisedProvenance`; the journal file is left untouched (`unrecognised_provenance` in `crates/session/src/components/con.rs`).
- `crates/session/src/components/con.rs`: `ConProvenance` (the token grammar, `from_origin`, `origin_token`) and `ConWrite::provenance`.
- `crates/con/src/ctx.rs`: `WriteProvenance` (`User | Script | Model | Unknown`), recorded from each committed session write: a `SetSource::Model` write is `Model`; a console write is `User`; any other write is `Script`. `subscribe_provenanced_session_writes` publishes it. The existing `subscribe_session_writes` stream is unchanged. `restore_session_write_as` restores by provenance; `restore_session_write` is its `Unknown` form.
- `crates/driver/src/headless/con_journal.rs`: the console journals the token. The pending dedupe compares provenance as well as value, so a user's write that repeats a model-tagged value is journaled. `hydrate` restores each record by its token.

### Replay rule

| Record | Restored as | `writecfg` |
| --- | --- | --- |
| `session:user`, `session:script` | an ordinary session write | persisted |
| `session:model` | a model-attributed write (gates apply) | never |
| `session`, `director`, on a `model_writable` variable | a model-attributed write (fail closed) | never |
| `session`, `director`, on any other variable | an ordinary session write, as before provenance existed | persisted |

The last row is an owner decision (2026-12-13, "unknown/legacy keeps today's behaviour for others"). It is the one place unknown provenance is persistence-eligible, and it departs from rule (e) in section 2: the owner should confirm it (open question 4 above).

### Migration

None. A version 1 session loads and reads as unknown; resuming a legacy journal writes nothing (`legacy_records_are_not_rewritten_on_resume`).

Owner decision 1 (2026-12-13): `GENESIS_VERSION` is bumped from `1` to `2` (`crates/journal/src/data.rs`). Every session this build creates declares version 2. Run journals declare the same version (owner decision, 2026-12-13, follow-up on the session bump): `RunLog::create` writes `GENESIS_VERSION`, the constant `RUN_GENESIS_VERSION` is removed. A run log this build writes is refused by builds that predate this change with `NewerGenesisVersion`. Run logs written at version 1 still read and resume (`a_version_1_run_log_still_reads_and_resumes`). A build that predates it refuses a version 2 session with `JournalError::NewerGenesisVersion`, so such a session cannot be downgraded: the cost is that every session written from now on is non-downgradable.

Owner decision 2 (2026-12-13): a `<var>` with no `origin` prop is refused, not skipped. `Session::restore` returns `SessionError::MissingProvenance` and the journal file is left untouched (`originless_var` in `crates/session/src/components/con.rs`; fixture `fixtures/journal-con/con-originless.oms`).

### Recording sites (audit, 2026-12-13)

- `set_value_report` records `script` for every non-console script write. It used to record `user` for all of them. `Ctx::set_value_from` keeps the statement's real origin, so a toggle or cycle run from a cfg, project or session statement is `script` and a console toggle stays `user`.
- A cfg named `console` is recorded as `console.cfg`, so it cannot collide with the console sentinel.
- `tools/src/config_device.rs` non-model writes are `script`; the model-writable `cl_tools_expanded` stays `model`. Reset records no provenance and uses the session origin.
- `app/src/rpc_mode.rs` `set_con` stays `script`. Labelling it `user` needs proof that the RPC peer is the human; this is an open owner call.
- The full table is in the PR #1004 description.

### Older binaries

- An older binary ignores the token: `hydrate` never read `origin`, and `con_writes` still returns the record. It restores every write as unknown, so a model write it restores to a `model_writable` variable is model-tagged (its #996 behaviour). Its replay is no better than before this change.
- An older binary that rewrites a value overwrites `origin` with `session`, which reads as unknown. A stale actor is never read back (`an_older_writer_rewrite_resets_provenance_to_unknown`).
- Nothing in a binary that predates this change refuses: the journal kind and genesis are unchanged, and `Patch` ignores the extra token. This build refuses a journal carrying a token it does not recognise, so a future build that adds a token is refused whole by this one.
- Pre-change binaries refuse a session this build writes: option A, applied by owner decision 1 (see Migration). The rejected alternatives were a new journal kind for provenance-tagged writes (B) and accepting the gap (C).

### Tests (named as implemented)

- `crates/driver/src/headless/con_journal.rs`: `replay_then_writecfg_then_restart_user_write_is_persisted`, `replay_then_writecfg_then_restart_script_write_is_persisted`, `replay_then_writecfg_then_restart_model_write_is_never_persisted`, `replay_then_writecfg_then_restart_unknown_legacy_write_is_never_persisted`, `replay_then_writecfg_then_restart_unknown_legacy_ordinary_write_keeps_todays_behaviour`, `model_writes_are_never_persisted_after_resume`, `user_write_replaces_model_tag_with_same_value`, `user_preferences_in_config_cfg_survive_resume_and_writecfg`, `replayed_model_write_meets_the_model_gates`, `legacy_records_are_not_rewritten_on_resume`, `typed_origins_survive_an_older_reader`, `child_scope_resume_keeps_model_tag_and_inherited_values_are_not_persisted` (the existing child-scope tests are unchanged and pass).
- `crates/session/tests/con_provenance_golden.rs`: `a_var_without_an_origin_refuses_the_whole_session_untouched`.
- `crates/session/tests/newer_journal.rs`: `a_session_this_build_creates_declares_genesis_version_2`.
- `crates/session/tests/con_provenance.rs`: `typed_tokens_round_trip_as_their_provenance`, `legacy_session_origin_reads_as_unknown`, `director_origin_reads_as_unknown`, `unrecognised_tokens_refuse_the_session_on_resume`, `an_older_writer_rewrite_resets_provenance_to_unknown`, `every_provenance_token_round_trips_through_the_grammar`.
- `crates/con/tests/model_provenance.rs`: `restore_with_provenance_model_is_session_only_and_excluded_from_dump`, `restore_with_provenance_user_and_script_are_dumped`, `restore_with_provenance_unknown_on_an_ordinary_variable_is_dumped`, `restore_with_provenance_model_to_an_unflagged_variable_is_refused`.

The proposal's `legacy_journal_fixture_reads_every_con_write_as_unknown` is covered by `legacy_session_origin_reads_as_unknown` and the driver legacy tests. The fixture is written with the legacy writer's own `origin = session` record, not a checked-in file. Golden journals for the script, console, model, legacy unknown-origin and newer-token-refusal cases are checked in under `fixtures/journal-con/`; they are hand-written in the `patch.oms` wire form, not emitted by the writer. The proposal's `restore_with_provenance_unknown_is_excluded_from_dump` is not implemented: it contradicts the owner's replay rule above.

### Verification

BuildBuddy, on code commit `806607ce87`:

| Recipe | Crate | Result | Invocation |
| --- | --- | --- | --- |
| `check-pkg` | `omp-session` | exit 0 | `a53dd453-7922-4d6f-95a5-2183426eebee` |
| `check-pkg` | `omp-con` | exit 0 | `5c3b39ea-60c9-49b2-9829-6d4ddfec666f` |
| `check-pkg` | `omp-driver` | exit 0 | `fa269a49-d9ae-4a18-b7e5-3a05758b29e0` |
| `remote-plain-test` | `omp-session` | 110 passed, 1 skipped | `e50752e6-817b-4464-bd5c-b9e8a9c2ae96` |
| `remote-plain-test` | `omp-con` | 101 passed, 0 skipped | `39011372-2550-46b1-8214-05dcdb211ec7` |
| `remote-plain-test` | `omp-driver` | 981 passed, 1 failed | `352b71a8-4b23-4f7b-9163-44ac6e5fbd24` |

The one `omp-driver` failure is `adw::production::tests::a_workspace_write_phase_cannot_write_outside_the_workspace`. It panics with "command refused by the workspace sandbox" (`crates/driver/src/adw/production.rs:1471`), the environmental bubblewrap case the owner named. This run did not check it against the base.

BuildBuddy, on code commit `ca78085940` (audit fixes, refusal, golden fixtures):

| Recipe | Crate | Result | Invocation |
| --- | --- | --- | --- |
| `fmt-check-rust` | workspace | pass | `396f7283-89ed-4d31-ba3c-6f3a4fd4e192` |
| `remote-plain-test` | `omp-con` | 101 passed, 0 skipped | `7f9fa6e6-0516-4b4e-b787-4137f9c7345e` |
| `remote-plain-test` | `omp-session` | 115 passed, 1 skipped | `13587eef-e2a9-4488-afc6-ec27c321ea40` |
| `remote-plain-test` | `omp-tools` | 871 passed, 0 skipped | `ab609d5a-c380-40dd-b587-72c9bd70c283` |
| `remote-plain-test` | `omp-driver` | 986 passed, 1 failed | `99716640-27c3-4d47-8a0a-2ce2cb23ff09` |

The one `omp-driver` failure is the same sandbox test named above. It also fails on the PR's earlier commit `806607ce87`, before the changes in this section, so it is not caused by them.

A later commit, `a47c75549e`, adds one assertion to the refusal test: the journal bytes are unchanged after a refused resume. Its runs: fmt-check-rust `96ad57b0-c7db-427d-a764-9dce9d881afa` (pass); `omp-session` `3761931d-a761-4aef-853f-484791e8617e` (115 passed, 1 skipped). The `omp-con`, `omp-tools` and `omp-driver` code is unchanged since `ca78085940`.
