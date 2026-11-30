# Stacked pull requests

A change that depends on another open change goes up as a stack of pull requests, not as
independent pull requests whose branches are rebased by hand. Each branch is based on the previous
one, each pull request targets the previous branch, and GitHub shows and merges them as one stack.
The tool is the GitHub CLI extension [`gh stack`](https://github.com/github/gh-stack)
(`gh extension install github/gh-stack`; keep it current with `gh extension upgrade stack`).

This page was written from the extension's own `--help` (v0.0.4), then checked on this repository.
Anything not yet seen to work here is marked **unverified**.

## When to stack

- Stack when change B needs change A and A is not merged yet.
- Do not stack changes that are independent. Open them as separate pull requests on `omp2`.
- Keep each layer reviewable on its own and green on its own. The bottom layer must not need anything above it.

## Commands

| Step | Command | What it does |
|---|---|---|
| Start | `gh stack init <branch>...` | Adopts existing branches or creates them. The first is based on the default branch (`omp2`), each next one on the previous. `--base` picks another trunk. |
| Add a layer | `gh stack add <branch> -m "<message>"` | Creates a branch on top of the stack and commits staged changes. `-A` stages everything first. |
| Publish | `gh stack submit` | Pushes every branch, creates the missing pull requests (drafts unless `--open`), sets each base to the branch below and records the stack on GitHub. `--auto` skips the title prompts. |
| Re-push | `gh stack push` | Pushes only branches that changed. Merged and queued branches are skipped, so it is safe to repeat. |
| Refresh | `gh stack sync` | Fetches, fast-forwards the trunk, rebases the layers in cascade, pushes atomically with `--force-with-lease` and reads pull request state back from GitHub. If a rebase conflicts, every branch is restored. |
| Resolve conflicts | `gh stack rebase` | Cascading rebase. `--downstack` and `--upstack` limit it to one side of the current branch. `--continue` and `--abort` finish or undo it. |
| Inspect | `gh stack view` | Shows the stack. `--short` is one line per branch and `--json` is machine-readable. |
| Pick up | `gh stack checkout <pr-or-branch>` | Checks out a stack by pull request number or branch. |
| Adopt existing pull requests | `gh stack link <pr>... --base omp2` | Groups pull requests that already exist. It needs `--base omp2` because its default trunk is `main`. |
| Remove | `gh stack unstack [--local]` | Deletes the stack on GitHub and locally, or only locally with `--local`. |

## Rules for this repository

- **Never run `gh stack sync --prune`, and never rename or drop branches with `gh stack modify`.** The
  `reference-transaction` hook refuses to delete or rename a local branch, and an agent must not set
  `ALLOW_BRANCH_DELETE=1`. Remove a merged branch with `scripts/delete-merged-branch.sh <branch>`.
- **Never close and reopen a pull request in a stack** to refresh it. A reopened pull request revokes the
  admission of the CI run in flight and its macOS jobs fail with `parent admission revoked`. Push, or run
  `gh stack sync`, instead.
- **Land from the bottom.** After a layer lands, run `gh stack sync` so the next layer is retargeted to
  `omp2`. Its commits are the ones already on `omp2`, so the rebase has nothing to change. Do not land a
  layer while the one below it is open.
- **Start from a clean tree and commit before `sync` or `rebase`.** Both rewrite branches.
- **Land by fast-forward, never by squash or rebase.** Both make a commit CI never ran and rewrite the
  layers above, which then need a rebase and a second CI run. See the next section.
- A fast-forward is a direct push to `omp2`. Only the Admin bypass in the ruleset allows it
  (`docs/BRANCH_PROTECTION.md`). `sync` only fast-forwards the local trunk.
- The `commit-msg` hook still applies to every layer: subject at most 72 characters.

## Landing by fast-forward

Land a layer by pushing its head commit to `omp2` as it is. The SHA and the tree stay the ones CI ran, so
the layer above needs no rebase and no new run, and `Pushed tree already verified` finds a green run for the
pushed tree and skips the macOS jobs. GitHub has no fast-forward button: a merge commit, a squash and a
rebase each make a new commit.

```
scripts/ff_merge.py <pr>          # dry run: what blocks, what it noted
scripts/ff_merge.py <pr> --yes    # pushes the head to omp2 when nothing blocks
```

The push skips the required checks, because the ruleset's bypass skips them. The script puts them back. It
refuses unless:

- the pull request is open, not a draft, and based on `omp2`;
- every check the ruleset requires has passed, or been skipped, on that exact commit;
- `omp2` is an ancestor of the head. If another pull request landed first, a fast-forward is impossible:
  rebase, let CI run again, and try again. Land one layer at a time, in order.

It notes and does not block on a commit that is not signed, and on a tree CI did not record as proved. A
fast-forward keeps each commit as written, so a signed commit lands signed and an unsigned one lands unsigned.
To sign with an SSH key, once per clone:

```
git config gpg.format ssh
git config user.signingkey ~/.ssh/id_ed25519.pub
git config commit.gpgsign true
```

and add the same public key to GitHub as a signing key. Signing shows who made a commit. It does not show
that the tests passed on Linux; only a CI run does.

## What invalidates a macOS run
The two macOS jobs (`Lint workspace (macOS)`, `Rust workspace and acceptance proofs`) are admitted against the
pull request as it was when the run started: its head, its base and its merge commit
(`scripts/macos_fallback_common.py`, `verify_parent` and `verify_source_current`). Anything that changes one of
them ends the run, and the job fails with a generic message (`macOS controller refused: parent admission
revoked`, `pull request source is stale or mismatched`, `parent checkout is not the current PR merge` or
`native objective did not succeed`).
- **A push to `omp2` revokes the run in flight of every other pull request.** Seen on #779 when #780 landed and on
  #783 when #777 landed: the worker stopped within two minutes and the jobs failed. Land one pull request at a
  time, and do not land anything while another pull request's macOS jobs are running.
- **A merge commit is not a fast-forward either.** The merge button makes a commit CI never ran, like a squash or a
  rebase. Use `scripts/ff_merge.py`.
- **Rerunning the failed jobs does not recover such a run.** A rerun reuses the merge commit of the original event.
  Once `omp2` has moved, GitHub has a new one, and the rerun is refused. The pull request also keeps its old
  `base.sha` until GitHub refreshes it.
- **Close and reopen does not recover it either.** Every reopen makes a new merge commit, and the run that starts
  at the same moment can carry the previous one, so it is refused as stale. This is a second failure mode of the
  rule above, not the same one.
- **Recover with a push that changes the head.** Rebase on the new `omp2`; if the branch already contains it, use
  `git rebase --force-rebase origin/omp2`, which keeps the tree and gives new commit ids. Push with
  `--force-with-lease`. A no-op base edit (`gh api -X PATCH repos/<repo>/pulls/<n> -f base=omp2`) refreshes
  `base.sha` but does not give a rerun a current merge commit, so it is not enough on its own.
- **The hosted worker also fails at start by itself, with no cause visible.** On #781, #779, #780 and #783 a macOS
  job died within a minute without any output while the other macOS job of the same head went on. Rerunning only
  the failed jobs passed each time. The cause is not established here. A rerun is possible only when the whole
  run has completed.
- **Reading the logs.** `gh run view --log-failed` returned nothing here. After the run completes,
  `gh api repos/<repo>/actions/jobs/<job-id>/logs --allow-escape-sequences` returns the log. The worker guard prints
  one generic line and no stage, so a refusal does not say which comparison failed.
## CI on upper layers

The full `CI` run, including the two macOS jobs, runs for pull requests that target `omp2`. A layer
that targets another branch has only run the lightweight checks so far, which is what happened to #772 and #773
when they were stacked by hand. Expect the full run on a layer after it is retargeted to `omp2`.
**Unverified:** whether GitHub's own stacking changes this. Record what the first stack shows below.

## Unverified here

These come from the tool's help text and have not been seen on this repository yet:

- That GitHub's stacked pull requests are enabled for `blyzer/oh-my-pi`. `gh stack submit` fails with a clear error if they are not.
- That `gh stack sync` leaves the next layer's commits unchanged after the layer below lands by fast-forward.
- That changing a base branch through `submit` leaves the CI admission of the open runs intact.
- Behaviour with required checks and the `omp2` ruleset on an upper layer.

The first stack opened with this tool records each of these here.
