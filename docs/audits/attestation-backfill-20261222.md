# Attestation backfill of six commits, 2026-12-22
Status: **provisional, not owner-reviewed.** This note changes no code. It explains 54 rows appended to `docs/attestations/omp2.jsonl`.
Marks: **RAN** = a command ran and its output was read. **READ** = seen in the tree or a log. **UNKNOWN** = not established.
## What was attested
`450137e130`, `5e36ad35e5`, `949559aaa5`, `797d0ab748`, `17d2df127a`, `adee2b5bba`. Each ran once through `scripts/attest-local.py --local --remote-recipes remote-heavy` from `origin/omp2`, in a detached worktree at that commit. `remote-heavy` ran on BuildBuddy; the rest ran on this Mac. Each run has one attestation id and one commit (**RAN**, checked per run).
## Which rows are in the ledger
Nine rows per commit, 54 in all: the recipes whose name the commit's own `justfile` defines (**READ**, `git show <commit>:justfile`).
Not written: `ci-format-steps`, `macos-lint` and `macos-rust` for every commit. Each failed with `error: justfile does not contain recipe` (**READ** in the logs for all three at `450137e130` and at `adee2b5bba`; the other four commits were not read, but their `justfile` lacks the recipes too). They were added after these commits, so their exit 1 says the recipe was absent, not that the code regressed. The owner chose this (2026-12-22, relayed in chat, not quoted): "record each with the recipes that existed at that commit."
These six commits cannot read as "verified" to `attest-local.py`, which passes only when every required recipe has an `exit == 0` row. They are partial verifications by construction.
## Results (the nine recipes that existed)
| Commit | Pass | Fail |
| --- | --- | --- |
| `450137e130` | 6 | `fmt-check-rust`, `check-e2e-wiring`, `adr-seals` |
| `5e36ad35e5` | 6 | `fmt-check-rust`, `check-e2e-wiring`, `adr-seals` |
| `949559aaa5` | 7 | `fmt-check-rust`, `check-e2e-wiring` |
| `797d0ab748` | 7 | `fmt-check-rust`, `check-e2e-wiring` |
| `17d2df127a` | 7 | `fmt-check-rust`, `check-e2e-wiring` |
| `adee2b5bba` | 7 | `fmt-check-rust`, `check-e2e-wiring` |
Every commit passes `remote-heavy` and `clippy`.
## The failures are inherited, not caused by these commits
- `450137e130` changes `crates/ai/src/local/tiny_backend.rs`; `5e36ad35e5` changes `crates/envd/src/mcp/manager.rs`; `adee2b5bba` changes `justfile` and `scripts/attest-local.py` (**READ**, `git show --stat`). The same two recipes fail on all six.
- `fmt-check-rust` reports diffs in `crates/ai/src/account/pool.rs` and other `crates/ai/src/auth/*.rs` files that none of the six touches. `pool.rs` was last changed by `6c4be46be2` (PRV-04), before all six (**READ**).
- `check-e2e-wiring` names `crates/e2e/tests/g3_missing_containment`, which `d9a9d5105b` added, before all six (**READ**).
- `adr-seals` fails on the first two and passes on the last four. The log for `450137e130` lists `0035 MALFORMED` and `0048 UNKNOWN commit b5fe58ef8a is not an ancestor of HEAD` (**READ**). Why it clears at `949559aaa5` was not investigated.
- Today these recipes pass: `28d9f98840` and `51fa113a69` both record `fmt-check-rust`, `check-e2e-wiring` and `adr-seals` at exit 0 (**READ**, ledger). The tree was fixed later. This is history, not a live defect.
## What was wrong along the way
- A first backfill loop reset the worktree after each run and discarded the rows it had just appended. A second loop copied rows from a worktree where an orphaned `attest-local.py` from the first loop was still running on another commit, so its rows were mixed into the copy. Rows were therefore filtered by `commit` and `attestation` before use, and an invalid set was discarded.
- The first loop's `pkill` stopped the shell but not its Python child, which I had dismissed as unrelated. Process lists now use full arguments.
- Earlier records for `28d9f98840` and `063828e6cd` have 10 recipes, not 12: they ran through the main checkout's older `attest-local.py`, which has no `MACOS_RECIPES`. Run the script from the worktree being attested.
## Structured review (EGM)
Question: how to record a recipe that does not exist at an old commit. Three fresh-context reviewers (`egm-design`, `egm-zoom-out`, `egm-implementation-readiness`), all `anthropic/claude-fable-5-2`, each read `/tmp/egm/question.md` with no other context. All three picked **A**: keep the row as the script produced it. Two said the reason belongs in `summary`; one said a new `note` field.
Checked afterwards: `summary` is empty for these rows. The script fills it only from nextest `Summary [` lines (**READ**, `attest-local.py:65`), so a missing recipe leaves no text. The reviewers had each named that as the check that would change their answer.
The owner's earlier answer then decided it: write only recipes that existed. The panel answered a narrower question. The synthesizer was not run.
## Spend
- Reviewers: model `anthropic/claude-fable-5-2`, 16 tool calls in total (`archive.stats`, by model). Tokens and USD: **UNKNOWN**. The reviewers ran through `agent()` in eval, which reports neither, and the earlier audit's source (task job records) was not reachable from here.
- The session token counter rose by about 9,900 across the review. It includes the Elephant's own turns, so it is not the reviewers' cost.
- BuildBuddy: six `remote-heavy` invocations on the owner's free OSS key. Their ids are in the ledger rows.
- No estimate or cap was written before the reviewers started. The earlier audit's lesson said to do that first.
## Not covered
Why `adr-seals` clears at `949559aaa5`; whether any reader outside this repo treats `exit != 0` in the ledger as a regression.
