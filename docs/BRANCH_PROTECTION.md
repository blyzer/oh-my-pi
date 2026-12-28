# Branch protection and pull request automation

Pull request automation in this repository is GitHub-native: two workflows
label pull requests, and repository settings do the gating. No third-party
review service is installed. This page lists the settings that cannot live in
code; apply them once in the GitHub UI.

## What runs on every pull request

| Workflow | What it does | Gating |
|---|---|---|
| `CI` (`ci.yml`) | Format, licences, runtime-symbol contracts, Linux lint (including `just check-minimal-caps` for the default and all-`cap-*`-off profiles), workspace tests, P1-P8 and P12 on macOS, P7 on a Linux PTY, P9, P10, P11 and `tool_sources` on Linux, `just remote-heavy` on a BuildBuddy remote Linux runner | Required (see below) |
| `PR labels` (`pr-labels.yml`) | `area/*`, `kind/*`, `risk/*` labels from `.github/labeler.yml`, then `size/xs` .. `size/xl` labels and one comment on `size/xl` | Informational |

`Package macOS` runs only by manual dispatch. P8's macOS recording uses hosted `macos-15`.
Every Linux job runs on a GitHub-hosted runner: `CI_LINUX_MODE`, `CI_LINUX_RUNNER` and
`MACOS_RUNNER` no longer route any job, and `scripts/test_hosted_runners.py` fails if a workflow
uses them again. A push to `omp2` skips `Rust workspace and acceptance proofs` and
`Lint workspace (macOS)`; those proofs are the local attestation. Pull requests,
merge groups and manual runs still use GitHub's `macos-15` pool. Mac fallback stays
off unless `CI_MACOS_FALLBACK_ENABLED` is exactly `true`, so a missing hosted runner
does not take the development Mac. If that variable is currently `true` in the
repository settings, set it to `false` or delete it. The Macs can stay registered
for a later re-enable. Verification is also attested locally; see below.

The label workflow runs on `pull_request_target`, so it can label pull
requests from forks. It checks out nothing and runs no code from the pull
request. Its size job runs after the path job, because `actions/labeler`
replaces the whole label set and would drop a size label added beside it. A
`workflow_dispatch` input relabels an existing pull request, for example after
`.github/labeler.yml` or the size buckets change:

```sh
gh workflow run pr-labels.yml -f pr=<number>
```

## Local integration on `omp2` (from 2026-12-14)

The owner is the only developer on this repository, so `omp2` no longer takes changes
through pull request gates. The ruleset that enforces history is kept in
[`.github/rulesets/omp2-history.json`](../.github/rulesets/omp2-history.json).

| Rule on `omp2` | State | Why |
|---|---|---|
| Restrict deletions | on, nobody bypasses | No `git push origin :omp2`. |
| Block force pushes | on, nobody bypasses | The shared history is never rewritten. |
| Pull request review | **off** | Single maintainer; a pull request cannot approve its author's work. |
| Required status checks | **off** | Verification happens locally on BuildBuddy; see below. |
| Bypass actors | none | The owner pushes directly; the rules above still apply to the owner. |

### Overriding the rules on `omp2` (owner only)

The ruleset has no bypass actor, so a force push or a deletion of `omp2` is refused for everyone, the owner included. There is no standing override. To make one rewrite on purpose (for example, removing a commit that holds a secret):

1. Record why in `docs/adr/TASKS.md` before you start, with the commit ids involved.
2. Settings > Rules > Rulesets > `omp2-history` > set Enforcement to **Disabled**, or add the repository **Admin** role as a bypass actor (`bypass_mode: always`). Either is a change to the live ruleset, so it is yours to make; an agent does not make it.
3. Do the one operation. Do not leave the ruleset off between steps.
4. Set Enforcement back to **Active** (or remove the bypass actor), then check it with `gh api repos/blyzer/oh-my-pi/rulesets --jq '.[] | {name,enforcement,bypass:(.bypass_actors|length)}'`: it must read `omp2-history`, `active`, `0`.

[`.github/rulesets/omp2-history.json`](../.github/rulesets/omp2-history.json) keeps `bypass_actors` empty. Do not commit a bypass actor there; the override above is temporary.

A pass in `docs/attestations/omp2.jsonl` still needs exit 0 on every recipe, and an invocation URL only on a `buildbuddy` record; a `local` record has none and does not need one. A `reused` record (step 3 below) passes its recipe: it has exit 0, no invocation URL, and names the earlier `local` record it stands on.

The previous gate (`omp2-protected`, 11 required checks, pull request before merge) was
deleted on the same day. Its settings are recorded in
[`docs/audits/branch-protection-before-2026-12-14.json`](audits/branch-protection-before-2026-12-14.json)
so it can be restored with `gh api -X POST repos/blyzer/oh-my-pi/rulesets --input <file>`.

### How work lands now

1. Branch from `omp2` into its own worktree under `/private/tmp`, finish the work, and commit.
   Keep the commit small. Independent pieces proceed in parallel, each on its own branch in its
   own worktree; each is attested and integrated on its own.
2. Check out the exact commit and run `scripts/attest-local.py --local` (or `just attest-local`
   with a BuildBuddy key). It runs `remote-heavy`, `ci-runtime-spec`, `fmt-check-rust`,
   `clippy`, `lint-locked-maps`, `ci-lintx-ratchet`, `lint-editing-discipline`,
   `check-e2e-wiring`, `adr-seals` and `ci-format-steps`. On Darwin it then runs
   `macos-lint` and `macos-rust`, the same scripts as the macOS CI jobs, one after
   the other and always on this machine. `--local` runs the other recipes on this machine and
   needs no runner key; without it those recipes go through
   `OMP_REMOTE_KEYCHAIN_SERVICE=buildbuddy-omp2-trial just remote`. The macOS recipes never go
   to BuildBuddy.
   `--local --remote-recipes remote-heavy` splits the run: the named recipes go to BuildBuddy and
   the rest stay on this machine. Use it when the full workspace test run fails tests that pass
   alone on this host (endpoint-security agents slow process-spawn tests). The runner is a
   different environment, Linux with bubblewrap, so say which one a record came from. An unknown
   recipe name, a missing value, or the flag without `--local` is refused before anything runs.
   Set `ATTEST_JOBS=1` on a small machine: the default runs several recipes at once, and the
   workspace test run then fails tests that pass alone.
3. `attest-local` appends one JSON record per run to
   [`docs/attestations/omp2.jsonl`](attestations/omp2.jsonl): the commit, the recipe, the
   runner (`local` or `buildbuddy`), the verbatim `Summary [` lines, the exit code and the UTC
   time. A `buildbuddy` record also carries the invocation URL; a `local` record has none and
   does not need one. In a split run each record names its own runner, and a pass needs exit 0
   on every recipe plus an invocation URL on the ones that ran remotely. It exits non-zero if any
   recipe fails or has no record.

   A record with `"runner": "reused"` means the recipe was not run again for this commit. It
   carries `reused_from` (the attestation, commit and UTC time of the earlier record) and prints
   as `REUSED <recipe> from <attestation> at <commit>`. A recipe is reused only when all of this
   holds: it would run on this machine and is one of `remote-heavy`, `macos-rust`, `macos-lint`,
   `clippy`, `fmt-check-rust` or `ci-runtime-spec`; the earlier record has runner `local`,
   exit 0 and is not itself reused; every record of the earlier attestation passed and that
   attestation covers every recipe required now; its commit is an ancestor of this one and only
   documentation differs between the two (table below); and its `host` (machine name, macOS version,
   `rustc -V`, written on every record that ran on this machine) equals this host. The newest
   such record is used and there is no age limit. Every other recipe always runs.
   `--no-reuse` runs everything.

   | Changed since the earlier record | Effect |
   |---|---|
   | Non-Markdown under `docs/`, except `docs/py/` (the ledger is here) | reuse |
   | Markdown in the repository root, `docs/`, `.agents/`, `.claude/`, `.github/`, `.junie/`, `.omp/`, `.remember/`, `.scratch/`, `examples/`, `scripts/` or `tools/` | reuse, plus a fresh `attest-docs` |
   | `docs/py/` and `scripts/qa/fixtures/`, Markdown included | full run |
   | Markdown under `crates/` (compiled in by `include_str!`) or `extensions/` (gated tests load the packages) | full run |
   | A symlink, a submodule, a type change, a changed executable bit or executable Markdown, on either side | full run |
   | Markdown, while either commit tracks a symlink that may lead to Markdown of the second row (a link that leaves the tree, dangles or passes through another link counts) | full run |
   | Any other path | full run |

   A rename counts as both of its names. `attest-local` adds `attest-docs` itself, and only when it
   reuses a record across a Markdown change. The recipe runs the tests of `omp-tools`
   (`crates/tools/build.rs` embeds every `*.md` under `docs/`) and of `omp-envd` (serves `omp://`),
   `check-python-examples.py` and `check-adr-bookkeeping`. It always runs on this machine and is never
   reused. `check-docs-surface.py` is not part of it: that script reads only `docs/py/` and `crates/py/`.
   The `DocsConsumers` tests (`ci-format-steps`, so in every attestation) fail when new Rust code may
   read these places. Batch related changes under one attestation.

   `--local` also runs its local recipes with incremental compilation, gives `macos-lint` the
   clippy target directory of `just clippy`, and, after `remote-heavy` ran on this machine and
   passed in the same attestation, lets `macos-rust` skip the workspace tests and doctests that
   run already covered (`OMP_ATTEST_WORKSPACE_DONE=1`; CI never sets it and a GitHub Actions run
   ignores it). That `macos-rust` record says so in `workspace_skipped_for` (the recipe
   `remote-heavy` and this attestation's id). For everyday work, opt in to incremental builds
   with the git-ignored `.just.local.env` (see the top of the `justfile`); `attest-local` runs
   every recipe with `just --no-dotenv` and removes the file's keys from each recipe's
   environment (it prints the removed keys), so that file never changes an attestation.
4. Integrate into `omp2` only when every recipe for that commit has a passing record. Fast-forward when
   `omp2` has not moved; otherwise merge `omp2` into the branch first, then re-run step 2 on the
   merged commit. Never rebase, force-push or amend a commit that has been attested.

`attest-local` refuses to run on a dirty checkout, because `just remote` ships uncommitted
changes to the runner. It does not push anything: the owner decides when a commit reaches `omp2`.

### Attested pushes (owner decisions, 2026-12-25 and 2026-12-28)

A subset run never proves a commit. The one exception is the documentation-only reuse above (2026-12-28).
Every recipe receives `AFFECTED_SCOPE=full`,
`AFFECTED_ARGS=''` and `AFFECTED_DOC_ARGS=''`, even when the caller exports other values.
Reuse also rejects a source attestation if any record has a `scope` key other than `full`.
Records without that key remain eligible.

Run `python3 scripts/attest-local.py --check-push COMMIT` to check a push without running recipes.
This read-only command reads the ledger from COMMIT's tree, not the checkout.
It needs neither a clean tree nor a matching HEAD. It writes nothing.
Exit 0 means one attestation id proves the pushed commit. Exit 1 explains why none does.
Unknown options or a second positional argument exit 2.

Every record of that id must name one full 40-hex commit C.
C must equal COMMIT or be its ancestor.
The paths changed from C to COMMIT must be limited to `docs/attestations/omp2.jsonl`.
No record of that id can have a `scope` key other than `full`.
`remote-heavy`, every `LINT_SET` recipe and both macOS recipes must each have a passing record in that id.
Both macOS recipes are required on every host. A Linux-only attestation therefore cannot prove an `omp2` push.
Recipes split across ids do not qualify.

The checker uses the same per-record pass rule as a fresh run: exit 0, plus an invocation URL for a BuildBuddy run.
For each recipe, the last record in the ledger decides. A failed attempt followed by a passing retry qualifies; a pass followed by a failed retry does not. A fresh run applies the same rule. A later full passing attestation also qualifies.
Every `local` record, and every non-reused record with a `host` key, must name the same `host`. Mixed hosts fail.
Each `reused` record must name a source record of the same recipe in that ledger. The source's attestation id, commit and UTC time must match `reused_from`.
The source must meet every reuse condition of step 3 above for commit C and the `host` of the attestation's fresh records. The checker compares the source's commit with C itself, with the same function that the run uses, so a hand-written record gains nothing.
When Markdown changed since a source, the attestation must hold a fresh passing `local` record of `attest-docs`.
Every git command of the check runs with `--no-replace-objects`, `GIT_NO_REPLACE_OBJECTS=1` and `GIT_GRAFT_FILE=/dev/null`. Replacement objects (`git replace`) and grafts (`info/grafts`) therefore cannot change the objects or history that the check reads. The check guards against nothing else in the repository.

The ledger is self-reported. `--check-push` proves that a matching attestation record exists. It does not prove that the record was produced honestly.
The hook guards against mistakes, not against a dishonest pusher. `git push --no-verify` or `OMP_PUSH_UNATTESTED` bypasses it.

After `just install-githooks`, the `pre-push` hook checks each update to `refs/heads/omp2` with `--check-push`.
It checks the local SHA from Git's pre-push input, not HEAD. It skips deletions and ignores other refs for this check.
A failure blocks the push unless `OMP_PUSH_UNATTESTED` contains a non-empty reason.
For an owner exception, use `OMP_PUSH_UNATTESTED='reason for this exception' git push origin <ref>:omp2`.
The hook prints a warning with that reason. The existing protected-branch check and chained hook still apply.
`ALLOW_PROTECTED_BRANCH` does not bypass the attestation check.
The hook remains a local guard, not a server ruleset. Re-run `just install-githooks` to update an installed copy.

`--affected` is deferred. Before reconsidering it, replay about 30 `omp2` commits and demonstrate a median saving of at least 8 minutes.

## Previous gate on `omp2` (superseded 2026-12-14)

The ruleset below describes the previous pull request gate. It is superseded by the
local integration section above; the live rules are in `omp2-history.json`.
To apply it: **Settings > Rules > Rulesets > New ruleset > Import a ruleset**, choose that file, review
it and save. The JSON targets `refs/heads/omp2` only, lets the repository **Admin** role bypass it
(`bypass_mode: always`, so the owner can still push to `omp2` directly and merge with failing or
pending checks when a runner is down), allows only merge commits, requires the eleven status checks
listed below and resolved review threads, and leaves "up to date" and linear history off. Keep the file
and the table below in sync.

To apply it by hand instead: **Settings > Rules > Rulesets > New branch ruleset**

- **Name**: `omp2-protected`
- **Enforcement status**: Active
- **Target branches**: the default branch (`omp2`); add `main` too while it
  still receives pushes.

| Rule | Setting | Why |
|---|---|---|
| Restrict deletions | on | No accidental `git push origin :omp2`. |
| Block force pushes | on | `omp2` history is shared; feature branches stay force-pushable. |
| Require linear history | **off** | Pull requests land as merge commits. |
| Require a pull request before merging | on | Every change goes through CI on a pull request. |
| - Required approvals | 0 while there is one maintainer; 1 after that | GitHub does not count an author's own approval. |
| - Dismiss stale approvals on new commits | on | A push after approval is reviewed again. |
| Require status checks to pass | on | See the list below. |
| - Require branches to be up to date | off | The base moves often; CI already runs on the merge ref. |
| Require conversation resolution | on | Open review threads block the merge. |

### Required status checks

Use the job names exactly as the checks list of a pull request shows them:

- `Rust format`
- `License policy and release notices`
- `Runtime symbol and dependency contracts`
- `Lint workspace (Linux)`
- `Lint workspace (macOS)`
- `Rust workspace and acceptance proofs`
- `Terminal proof P7 (Linux PTY)`
- `Acceptance proofs P9, P10 and tool sources (Linux)`
- `Error-formatting ratchet (lintx)`
- `Remote Linux verification (BuildBuddy)`
- `Protobuf format and lint`

`Acceptance proofs P9, P10 and tool sources (Linux)` runs on a GitHub-hosted
runner, not the self-hosted Mac, so requiring it does not lengthen the macOS
queue. Add it to the ruleset once it has reported green on a pull request;
existing required checks keep their names.

`Lint workspace (Linux)` also runs `just check-minimal-caps` (ADR 0049 Phase 3):
default `omp-app`, then `omp-app` with every `cap-*` off, then the selected
`omp-envd` absence proof for `omp-desktop`, `omp-webview`, `omp-audio`, and
`omp-ssh`. That stays inside the existing required check. No new ruleset name.

`Lint workspace (macOS)` is the only macOS clippy pass. It runs on its own
runner in parallel with `Rust workspace and acceptance proofs`, which no longer
runs clippy (about 12 minutes off that job). Until the ruleset that lists it is
imported, a macOS-only clippy failure reports red but does not block a merge.

`Error-formatting ratchet (lintx)` (ADR 0035) runs on a GitHub-hosted runner as
well and is required (it reported green on a pull request before it was added).
It is a job of `ci.yml` like the others, so it is skipped, and passes, on pull
requests that change no CI path.

`Remote Linux verification (BuildBuddy)` (ADR 0040) runs `just remote-heavy` on
a BuildBuddy remote Linux runner, driven from a hosted runner. It needs the
`BUILDBUDDY_ORG_API_KEY` repository secret, which `bb` hands to every process
of the remote run, so only code from this repository ever gets it: pushes,
`workflow_dispatch` and pull requests from branches of this repository run it
for real. A pull request from a fork gets no secrets; the job skips its remote
steps with a notice and passes, and the other required jobs still verify that
code. It never runs on `pull_request_target`. A trusted run with the secret
missing fails rather than pass. A cold run takes about 15 minutes (run
38127067863). If BuildBuddy is down, the check fails or stays pending; the
escape hatch is the ruleset's admin bypass, as for the macOS runner below. It
replaces the push-only `buildbuddy-remote.yml` workflow, so each change runs it
once.

Do **not** require `Package macOS`, `PR labels`, or the P8
baseline recorder: they are conditional, informational, or run only after a
merge.

On the push that a merge makes to `omp2`, `Pushed tree already verified` checks
whether the merge commit's tree is one that a successful `Rust workspace and
acceptance proofs` run on the merged pull request's head already proved. A pull
request run checks out `refs/pull/N/merge` (the head merged into the base of
that moment), so the job's last step records that tree as a `proved-tree`
notice, and the push compares against the notice, not the head's own tree. If
they match, the macOS job is skipped rather than run a second time on the one
runner. They match only when `omp2` did not move between the pull request's
last `rust` run and its merge; otherwise the push runs the full job. Before
this notice existed the job compared the head's own tree, which a merge commit
never has, so it never skipped. It runs only on pushes, so do not require it.

CI is one workflow, `ci.yml`, and it runs on every pull request. It has no
`paths` filter on `pull_request`: a workflow that a path filter keeps out of a
pull request reports nothing, so its required checks would wait forever. A job
named `changes` lists the pull request's files through the API and matches them
against `.github/ci-paths.txt` (one glob per line, `**` crosses directories).
When nothing matches, every other job is skipped, and GitHub counts a skipped
required check as passing. A docs-only pull request therefore gets all eleven
checks without running them; one that touches a CI path runs them for real.

Why one workflow and not a second one that reports the same names for skipped
pull requests: a pull request that touched both CI paths and other files (code
plus an ADR, say) triggered both workflows, so each check name was reported
twice, an instant pass and the real result, and `Pushed tree already verified`
reads a check run by name. One workflow reports each name once.

Things that keep this honest:

- The decision fails closed. If `changes` errors, its output is empty and the
  jobs run. Only an explicit `ci=false` skips them.
- `push` in `ci.yml` still uses a native `paths` list (a push has no required
  checks). It must equal `.github/ci-paths.txt`, `pull_request` must carry no
  path filter, and every required check in the ruleset must be a `name:` of a
  `ci.yml` job. `just check-ci-paths` (`scripts/check-ci-paths.py`) verifies all
  three; run it whenever `ci.yml`, `ci-paths.txt` or the ruleset changes, and
  rename a required check in `ci.yml` and the ruleset together.
- `.github/ci-paths.txt` and `.github/workflows/ci.yml` are themselves in the
  list, so editing the gate runs CI.

`Package macOS`, `PR labels` and the P8 recorder are not required and are not
gated by `changes`.

`Rust workspace and acceptance proofs` runs on a hosted `macos-15` runner and falls back to the
self-hosted Mac through the macOS queue fallback. It used to run on that Mac directly
(`vars.MACOS_RUNNER`) for the persistent compile cache; that direct routing was removed, so a cold
hosted run is slower. The research note `docs/research/ci-macos-runner-fallback.md` describes the
fallback.

Measured on the hosted runner (run 37329841934, `macos-15-arm64`): the job builds and
links the whole workspace in about 52 minutes (against about 15 on a warm self-hosted
Mac) and ends with about 21 GiB of the 43 GiB free, so disk is not the limit. Three tests
that pass on the self-hosted Mac failed there, so the hosted fallback is installable but
not yet green: `docserver::actor::tests::active_permissions_require_current_revision_and_preserve_head`,
`sandbox_proxy::tests::over_limit_rejections_never_stall_accept` and
`omp-shell-builtins` `executes_unix_behavior_corpus` (`ps` returned nothing). The doctests and
the acceptance proofs did not run after that failure.

## Auto-merge

**Settings > General > Pull Requests**

- Allow auto-merge: on
- Allow merge commits: on (the merge method this repository uses)
- Automatically delete head branches: on

Then, on a pull request:

```sh
gh pr merge <number> --merge --auto
```

GitHub merges it the moment every required check is green. `size/xs` and
`kind/docs` pull requests are the natural candidates.

## Labels

| Family | Examples | Use |
|---|---|---|
| `area/*` | `area/agent`, `area/session`, `area/tools`, `area/ci` | Which subsystem the change is in; follows the crate layout in `AGENTS.md`. |
| `kind/*` | `kind/tests`, `kind/docs`, `kind/dependencies` | What sort of change it is. |
| `risk/*` | `risk/journal-format`, `risk/wire-protocol`, `risk/toolchain`, `risk/python-linkage` | A surface where a mistake outlives the pull request. |
| `size/*` | `size/xs` .. `size/xl`, `size/intrinsic` | Expected review effort. Add `size/intrinsic` to acknowledge a size that cannot be split. |

Useful searches:

```
is:pr is:open -label:kind/docs          behavioural pull requests only
is:pr is:open label:risk/journal-format pull requests that touch the durable journal
is:pr is:open label:size/xl             large pull requests worth splitting
```

## gitStream

Informational review context on pull requests. The free plan automates at most
250 pull requests a month per owner. Past that quota, and on a merge-queue
event, the check concludes *Skipped* and does not block merge. It is not a
required check.

- `.github/workflows/gitstream.yml` is the lite workflow. This repository is a
  monorepo, so the full-history action times out. The lite action fetches six
  months of history. The GitHub App dispatches the workflow by filename, and
  the workflow file has to be on `omp2` before that dispatch exists.
- `.cm/gitstream.cm` posts one comment: estimated review time, whether the
  diff deletes files, and whether it touches a durable surface. Those surfaces
  match the `risk/*` globs in `.github/labeler.yml`, plus
  `.github/rulesets/`.

The check does not approve, request changes, assign reviewers, require extra
approvals, or require a ticket. Path and size labels stay in `pr-labels.yml`.

## Deliberately not installed

**CODEOWNERS.** With one maintainer, every review routes to the same person.
Add `.github/CODEOWNERS` when a second maintainer owns part of the tree, and
then turn on *Require review from Code Owners* in the ruleset.


## Which jobs a pull request starts

The `changes` job in `ci.yml` sets two outputs from the pull request's files:

- `ci` (paths in `.github/ci-paths.txt`): the light CI-infrastructure jobs run (format and the gate check, protobuf, lintx, runtime spec, extensions conformance, licenses).
- `rust` (paths in `.github/ci-rust-paths.txt`: crates, Cargo files, toolchain and lint config, fixtures, extensions, `docs/py`): the heavy jobs also run (workspace tests and acceptance proofs, macOS and Linux lint, P7, P9 and P10 proofs, remote Linux verification).

A change that only touches `.github/**`, `justfile` or `scripts/**` therefore runs the light jobs and skips the heavy ones. Skipped jobs count as passing for required checks, as they did before. The trade-off: such a change is not exercised by the heavy jobs on its pull request, but any event without a pull request number (a push to `omp2`, a merge queue `merge_group` run, a manual dispatch) sets both outputs to true and runs the full suite, so a bad change is caught before it settles on `omp2`. `scripts/check-ci-paths.py` fails when a heavy job is gated on `ci` alone, when a light job is gated on `rust`, or when a path is in the rust list but not in the ci list. To restore the old behaviour, change the three `rust` conditions back to `ci`, or list `.github/**`, `justfile` and `scripts/**` in `.github/ci-rust-paths.txt` and `.github/ci-paths.txt`.


## Merge queue (not available on this repository today)

CI is ready for a merge queue: `ci.yml` triggers on `merge_group` (`checks_requested`), the `changes` job runs everything for an event without a pull request number, and `push_verified` accepts a proof recorded on the pushed commit itself, which is the commit a queue tested. `scripts/check-ci-paths.py` fails if any of that is removed (`scripts/test_check_ci_paths.py` mutates each piece).

GitHub offers the merge queue only to repositories owned by an organization. `blyzer/oh-my-pi` is owned by a personal account, so the queue cannot be enabled here and the repository ruleset has no queue rule. Nothing in this repository enables it.

Once the repository belongs to an organization:

1. Repository settings, Rules, Rulesets, `omp2-protected`: enable "Require merge queue". Keep the merge method Merge commit, the group size at 1 to start, and "Only merge non-failing pull requests".
2. Leave the required status checks as they are (every one is a job of `ci.yml`, listed in `.github/rulesets/omp2-protected.json`). A queue run reports each of them because every job is a `merge_group` job of the same workflow.
3. Runners: the fork test on `runs-on` keys on `pull_request`, so it does not apply to a queued run. A queued pull request from another repository would run its own `ci.yml` and scripts on the self-hosted runners with the BuildBuddy key. Do not enqueue pull requests from other repositories; merge them another way, or read every changed file in `.github/`, `scripts/` and `justfile` first.

Rollback: disable "Require merge queue" in the same ruleset; `ci.yml` still works without it, the `merge_group` trigger simply never fires.
