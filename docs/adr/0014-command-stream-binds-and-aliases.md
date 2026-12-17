# 0014. Binds, toggles, aliases, and profiles ride the command stream

Status: accepted
Date: 2026-09-02
Area: control-plane

## Context

Every input pattern the harness needed — keybindings, profiles, slash commands, remote
administration — was getting its own schema: a keybindings document with its own defaults table
and action ids, a profile format, a command roster with its own alias list, an RPC surface for
remote control. Each schema had to be loaded, validated, migrated, documented, and kept consistent
with the settings it ultimately mutated. None of them could express the others: a keybinding could
not run a profile, a profile could not set a keybinding, and the journal recorded none of it.

Source Engine has one language for all of it. `bind`, `toggle`, and `alias` are console commands
like any other; cfg files are lists of console commands; the server console and `rcon` accept the
same lines; and the demo file records the variable changes those lines produced. A user who wants
to hide thinking on a key never touches a schema:

```sh
bind ctrl+t "cl_showthinking 0"        # careful — one-way; the second press still writes 0
bind ctrl+t "toggle cl_showthinking"   # toggle also cycles value lists

alias +thinkhud "cl_showthinking 1"    # fires on key-down...
alias -thinkhud "cl_showthinking 0"    # ...and on key-up
bind ctrl+h +thinkhud                  # hold to peek at the thinking stream
```

## Decision

There is ONE command language over the declared variables (0012). `bind`, `toggle`, `alias`,
`exec`, and variable assignment are console commands in that language.

- Keybindings MUST be expressed as `bind <chord> "<command>"`. The keybinding layer is NEVER a
  bespoke schema with its own defaults table; the default bindings are a cfg file of `bind` lines.
- `toggle <var> [values…]` MUST flip a boolean or cycle a value list; users are not expected to
  write one-way assignments for two-state keys.
- `alias <name> "<commands>"` defines a named command; `+name`/`-name` pairs bind to key-down and
  key-up so hold-to-peek behaviors need no dedicated feature.
- cfg files (0013) are sequences of these commands; `exec <file>` runs one. Profiles are cfgs.
- Console input, cfg files, aliases, binds, remote administration, and journal replay MUST all
  parse and execute the same command stream. A remote client sends the same lines a local console
  would; replay re-executes the variable changes those lines produced (0004).

No subsystem MAY introduce a second customization schema for something the command stream can
express.

## Consequences

- Customization stops multiplying formats: one parser, one help system (`help <var|cmd>` from the
  declaration's help string), one migration story.
- Binds, profiles, and remote administration are inspectable as text and diffable in a repo.
- Extensions register commands and variables; they do not register keybinding schemas.
- Prohibited: `keybindings.*` documents with action ids, per-feature "hotkey" tables, and remote
  control paths that mutate settings by a route other than the command stream.
- Cost accepted: a small interpreter (tokenizer, quoting, alias expansion, `+`/`-` semantics, exec
  recursion limits) has to be owned by the engine, and terminal chord decoding must be
  normalized so `bind` strings mean the same thing across keymaps.

## Status in omp

**Status: Implemented.** Binds, toggles, aliases, `exec` and cfg dump/write share one command language. RPC exposes typed verbs only; the owner ruled on 2026-12-11 that a raw remote console-line channel is not wanted, so its absence is the intended design, not a gap. The language, default cfg and journal-replay bullets below were re-read 2026-12-16 at `73f19cff4c` (not run). (Earlier reading: "Partially implemented", verified 2026-10-04 against `omp2` at `083b38fe7d`.)

- Language: `bind`, `toggle` (bool flip, enum cycle, explicit value cycle), `alias`, `exec`, `dumpcfg`/`writecfg` in `crates/con/src/builtins.rs`; `+name`/`-name` press and release dispatch in `crates/con/src/ctx.rs`.
- Default bindings are cfg `bind` lines: `crates/driver/src/keybindings/default.cfg`, `default-macos.cfg`, `default-windows.cfg`.
- Journal replay re-executes variable changes through `crates/driver/src/headless/con_journal.rs`.
- Gap closed 2026-12-11 (owner; see STATUS.md row 0014): no remote channel for raw console lines is intended. `crates/app/src/rpc_mode.rs` routes typed verbs through `set_con` (`:952-959`), which calls `Con::set` with a typed `omp_con::Value` and `Origin::Session`; it does not build or run a console line. The test `set_con_does_not_run_a_second_statement_from_the_value` (`:3861`) pins that. No console-line verb exists in `rpc_mode.rs`, `crates/rpc` or `crates/proto`.

## References

- The Harness Playbook, "The control plane" → "Profiles and keybindings stay in-band"
- Valve Developer Community, ConVar; Source console commands `bind`, `toggle`, `alias`, `exec`
- 0012 (declared variables), 0013 (cfg files and auto-exec points), 0004 (replay)
- `crates/app/src/keybindings/config.rs`, `crates/app/src/keybindings/mod.rs`,
  `crates/chat/src/commands/mod.rs` (the slash-command registry; the former
  `crates/app/src/chat_ui/commands/` was removed by `d3d7c61fc4`)

## Amendment (2026-12-16)

The last `Status in omp` bullet misdescribes `set_con`. It does not run `"{name} {value}"`. Since `795aab9de1` (2026-11-15, "set convars without the statement parser") it calls `Con::set` with a typed `omp_con::Value` and `Origin::Session` (`crates/app/src/rpc_mode.rs:952-959`). No RPC verb runs a console line: `crates/app/src/rpc_mode.rs` has no `exec` or line-runner call on the control plane. The closed gap and its owner decision stand, on a stronger footing.

## Amendment (2026-12-16): remote administration is typed verbs, by owner decision

Decision bullet 5 says remote administration MUST "parse and execute the same command stream" and that "a remote client sends the same lines a local console would". On 2026-12-11 the owner closed the one gap this left, a raw console-line RPC verb (closeout-plan item D4, `docs/research/adr-partials-closeout-plan.md:112`): no remote channel for raw console lines is intended, and RPC keeps typed verbs only. This amendment records that ruling; it adds no code.

- Narrowed reading of bullet 5: console input, cfg files, aliases, binds and journal replay run the one command stream. A remote client reaches the same declared variables through typed verbs that call `Con::set` (`crates/app/src/rpc_mode.rs:952-959`). It does not send console lines.
- The prohibition in Consequences still holds in its intended sense: no remote path mutates settings by a route other than the declared variables. Typed verbs write through the same `Con` registry and `Origin`, so they are not a second customization schema.
- Nothing else remains open for this ADR. `bind`, `unbind`, `toggle` (bool flip, enum cycle, explicit value cycle), `alias`, `unalias`, `exec`, `dumpcfg` and `writecfg` are in `crates/con/src/builtins.rs` (`:113-241`); `+name` and `-name` press and release dispatch is in `crates/con/src/ctx.rs`; default bindings are the three cfg files in `crates/driver/src/keybindings/`; journal replay is `crates/driver/src/headless/con_journal.rs`. `crates/app/src/keybindings/config.rs` projects `Ctx::binds()` into a chord table and defines no second schema.
- Reopen only if the owner asks for a console-line verb.
