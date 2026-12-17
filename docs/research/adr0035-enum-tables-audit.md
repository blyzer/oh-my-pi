# ADR 0035: audit of hand-written enum↔string tables and `Display` impls (slice A1)
Scope: classify the hand-written enum/string tables and `Display` impls in `crates/` against ADR 0035 ("enum/string tables derive from `strum`, never hand-written `match`"), define what the new `enum-tables` ratchet counts and allows, and record the expected baseline. Research only for the count; the lint and baseline are slice A2 on the same branch.
omp2 pin: `origin/omp2@40925322f5`, read in a worktree on `feat/adr0035-a1-a2`.
Upstream pin: none.
Nothing was compiled and lintx was not run (owner instruction). Every number below comes from a throwaway tree-sitter-rust 0.24.2 script that mirrors the lintx rule shape; it is **UNVERIFIED** against `tools/lintx`. The first run of the CI job `Error-formatting ratchet (lintx)` is the check.

## 1. The brief's figures do not reproduce
The brief for this slice spoke of 41 tables and 60 `Display` impls. I could not reproduce either figure under any definition I tried, and I did not tune a rule to hit them. What the tree holds at the pin (non-test code under `crates/`, 2065 files):

| Measure | Count |
| --- | --- |
| `impl Display` blocks (all types) | 189 |
| of which for an enum | 93 |
| of which a pure enum → literal table (counted) | 24 |
| `match` tables over enum variants or name strings (counted, `enum-str-table`) | 297 |
| the same shape but glyph/SQL data (allowed, class (b)) | 15 |

If 41 and 60 came from an earlier pass with a narrower definition (one count per enum rather than per `match`, or only `as_str`/`fmt` bodies), that definition is not in the repo; please say which and I will reconcile. The baseline numbers in section 6 follow the rule below, not the brief.

## 2. Classes
- **(a) enum↔string table, counted.** A `match` with at least two non-wildcard arms where every arm is a name mapping: enum-variant patterns to string-literal values, or string-literal patterns to enum-variant values (optionally in `Some`/`Ok`). Migrate with `strum` (`IntoStaticStr`/`AsRefStr`/`Display`/`EnumString`, `#[strum(serialize = "…")]`). Split by rule: a table in `fn fmt` of an `impl Display` is `enum-display-table`; every other table is `enum-str-table`.
- **(b) data keyed by an enum, allowed.** Council ruling, 2026-12-16 (owner delegation): glyph or SQL data keyed by an enum is allowed, not a `strum` migration. Mechanically: an arm literal has a non-ASCII character or `\u{…}` escape, or the enclosing function name has an `icon`/`glyph`/`symbol`/`emoji`/`sigil`/`gutter`/`bullet`/`chrome`/`sql` word, or an arm literal is a whole SQL statement. It never counts.
- **(c) not a table, never counted.** `Display` impls that format payload fields (`write!(f, "a {n}")`), delegate to an existing table (`f.write_str(self.as_str())`), or format a struct; `match` over ints or non-variant patterns; any `match` with a guarded arm; any `match` in test code.
- **Escape.** `// lintx-allow: enum-str-table <reason>` (or `enum-display-table`) on the `match` line or the line above, for a table that is genuinely not a `strum` candidate.

## 3. The 189 `Display` impls
| Shape | Count | Counted? |
| --- | --- | --- |
| A. pure enum → literal table in `fmt` | 24 | yes, `enum-display-table` |
| B. enum, delegates to an existing table or inner `Display` | 8 | no: the table it delegates to is counted where it lives |
| C. enum, `match` whose arms format payloads or mix literals and formats | 49 | no (class (c)); several become a table once payload arms move out |
| D. enum, no `match` (single `write!` or inner delegation) | 12 | no |
| E. struct or other type | 96 | no |

The 24 class-A impls are the migration candidates: `shell` 14 (operator and redirection tokens in `crates/shell/src/ast.rs`: `"<"`, `">>"`, `";;&"`, `"++"`), `shell-builtins` 3, `envd` 2, `edit` 2, `core` 1, `sandbox` 1, `tools` 1. The shell tokens are surface syntax, not glyphs, so they stay counted: `#[strum(serialize = "<")]` expresses them. None of the 24 meets the class-(b) test.

## 4. Tables in non-`Display` code (297 counted)
- **By direction.** 183 enum → string (145 whose literals are identifier-like, 38 prose or punctuation labels) and 114 string → enum. Function names are mostly the expected ones: `as_str` 15, `parse` 10, `from_str` 8, `name` 5, `label` 4.
- **By size.** 149 have 2–3 arms, 118 have 4–8, 30 have 9 or more.
- **By crate (expected baseline).** `ai` 46, `envd` 44, `chat` 37, `shell-builtins` 33, `tools` 22, `app` 21, `driver` 14, `tui` 12, `edit` 9, `shell` 8, `ext` 6, `catalog` 4, `desktop` 4, `core` 3, `tool` 3, `vcs` 3, `ar` 2, `contract` 2, `e2e` 2, `env` 2, `py` 2, `sandbox` 2, `webview` 2, `agent` 1, `cache` 1, `collab` 1, `con` 1, `dom` 1, `exec-reapi` 1, `memory` 1, `minimizer` 1, `observability` 1, `proto` 1, `rpc` 1, `serve` 1, `session` 1, `snapcompact` 1.
- **Judgement calls left to the owner.** (1) 21 of the 33 `shell-builtins` hits are string → enum parsers of option values (`from_str`, `extract_sort`, `extract_format`, `parse_ps_sort`: `"never"`, `"none"`, `"long"`); they are plain `strum::EnumString` candidates and stay counted. (2) The 38 non-identifier enum → string tables are user-facing message or label text (`"Nothing to shake."`, `"Copied to clipboard"`, `"by parent"`, usage placeholders such as `"<TEXT>"`); `#[strum(to_string = "…")]` can express them, but they are presentation copy rather than names, so the owner may prefer to allow them. They are counted until a ruling. (3) Tables that return `char` or `&'static [..]` are not detected; see section 7.

## 5. Allowed class-(b) tables (15, never counted)
By name word (6): `tools/src/lsp/diagnostics.rs:68` `severity_icon`, `cache/src/telemetry_cache.rs:199` `sql`, `chat/src/status_band.rs:1350` `thinking_icon`, `chat/src/autocomplete/internal_urls.rs:139` `scheme_icon`, `chat/src/overlays/extensions.rs:740` `tab_icon`, `chat/src/notices/divider.rs:67` `icon`.
By non-ASCII literal (9): `chat/src/status_band.rs:2340` `band_chrome`, `tui/src/context.rs:100` `cursor`, `:338` `check`, `:347` `note_icon`, `tui/src/components/editor.rs:157` `prompt_gutter`, `tui/src/latex/block.rs:218` `delim_pieces`, `edit/src/modes/sloppy/parse.rs:431` `parse_opener`, `app/src/chat_services/debug.rs:121` `report`, `chat/src/commands/run.rs:716` `compact`.
Borderline: `report` and `compact` hold prose with a middle dot or ellipsis, not glyph data; `delim_pieces` and `parse_opener` map delimiter strings to enum variants. The mechanical test lets all four through. Tightening it (for example requiring every literal to be non-alphanumeric) would move them back into the counted set (+4) and is a rule-text change for the owner.

## 6. Expected baseline (`tools/lintx/baselines/enum-tables.toml`)
`enum-display-table` total 24: `shell` 14, `shell-builtins` 3, `edit` 2, `envd` 2, `core` 1, `sandbox` 1, `tools` 1.
`enum-str-table` total 297 across 37 crates: `ai` 46, `envd` 44, `chat` 37, `shell-builtins` 33, `tools` 22, `app` 21, `driver` 14, `tui` 12, `edit` 9, `shell` 8, `ext` 6, `catalog` 4, `desktop` 4, `core` 3, `tool` 3, `vcs` 3, `ar` 2, `contract` 2, `e2e` 2, `env` 2, `py` 2, `sandbox` 2, `webview` 2, `agent` 1, `cache` 1, `collab` 1, `con` 1, `dom` 1, `exec-reapi` 1, `memory` 1, `minimizer` 1, `observability` 1, `proto` 1, `rpc` 1, `serve` 1, `session` 1, `snapcompact` 1.
These are my classification of the tree at `40925322f5`, not a lintx run. The Python script (tree-sitter) and the Rust rule (`ra_ap_syntax`) are separate implementations. I aligned them by reading on guarded arms (disqualify), wildcard arms (any value), test attributes (`#[test]`, `#[…::test]`, `cfg(test)`) and the class-(b) test, but I could not diff them by running lintx, so edge differences remain and can go either way. A lintx count **below** a crate's baseline passes with a reminder. If the first CI run reports a crate **above** its baseline on an unchanged tree, the baseline file is the thing that is wrong: delete it, run `just lintx-enum-tables-update` once (a missing file is the documented bootstrap), review the result against this section, and commit it.

## 7. What is not covered
- Static name tables that are not a `match`: `const TABLE: &[(&str, Kind)]`, `phf` maps, `HashMap` literals, `FromStr` implemented with `if/else` chains, `matches!` ladders. A hand-written table in one of those shapes is invisible to the rule.
- A bare variant imported with `use Kind::*` (no `Kind::` path).
- Tables built by `macro_rules!`.
- Allocation discipline, the other half of the ADR's "Remaining gap", is not audited here.
