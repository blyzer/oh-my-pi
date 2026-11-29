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
- **Merge from the bottom.** After a layer merges, run `gh stack sync` so the next layer is rebased and
  retargeted to `omp2`. Do not merge a layer while the one below it is open.
- **Start from a clean tree and commit before `sync` or `rebase`.** Both rewrite branches.
- **Merge with a squash**, as the repository does everywhere. Compare the merged commit before deleting a branch.
- `omp2` takes no direct commits or pushes (see `docs/BRANCH_PROTECTION.md`). `sync` only fast-forwards the local trunk.
- The `commit-msg` hook still applies to every layer: subject at most 72 characters.

## CI on upper layers

The full `CI` run, including the two macOS jobs, runs for pull requests that target `omp2`. A layer
that targets another branch has only run the lightweight checks so far, which is what happened to #772 and #773
when they were stacked by hand. Expect the full run on a layer after it is retargeted to `omp2`.
**Unverified:** whether GitHub's own stacking changes this. Record what the first stack shows below.

## Unverified here

These come from the tool's help text and have not been seen on this repository yet:

- That GitHub's stacked pull requests are enabled for `blyzer/oh-my-pi`. `gh stack submit` fails with a clear error if they are not.
- That `gh stack sync` rebases the next layer correctly after the layer below is squash-merged.
- That changing a base branch through `submit` leaves the CI admission of the open runs intact.
- Behaviour with required checks and the `omp2` ruleset on an upper layer.

The first stack opened with this tool records each of these here.
