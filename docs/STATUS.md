
### Phase 4: 0085 O8/L16 & 0086 MicroVM V0
- ⛔ 0085 O8: Live kill-and-resume test for G3 credential containment. NOT DONE. N4, N5, N7 and N8a are observed passing on BuildBuddy (tests only). O8 is a live run and has not happened: it needs a stored BuildBuddy account, which the credential store does not hold. See docs/adr/0085 and docs/adr/TASKS.md.
- ⛔ 0085 L16: Delegated backend remainder. NOT DONE. The `repo_pins` item has no spec and no code anywhere in the repo, and the owner has not said what it is.
- ⛔ 0086 MicroVM V0: NOT DONE. `crates/exec-microvm` compiles and its "gates" are threshold comparisons over durations someone else measures; no VM is ever started, so gates X1 to X9 have not run. The V0 gate needs a quiet machine (load under 8).
