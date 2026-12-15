#!/usr/bin/env bash
# remote-verify.sh [--seed] <just recipe> [args...]
# Runs one `just` recipe on a BuildBuddy remote runner (Linux x86_64; ADR 0040, Slice 0) over this
# checkout as it is, uncommitted changes included, and streams its log. The machine running this
# only uploads the changes and prints the log: the build and the tests run remotely.
#
# Optional tooling: nothing in the build depends on it. Needs the `bb` CLI and a BuildBuddy API key,
# read from BUILDBUDDY_API_KEY or else from the macOS Keychain service named by
# OMP_REMOTE_KEYCHAIN_SERVICE (default `buildbuddy-omp`). The key reaches `bb` only through its
# environment and is never printed, but bb hands it to every process of the remote run (ADR 0040,
# Part H.2): use a key you can revoke.
#
# --seed runs the recipe on the default branch's head instead of this checkout and saves the
# runner snapshot later runs resume from. Run it after toolchain or dependency changes; it costs
# one snapshot upload. The test workspace exceeded the former 40 GB disk reservation.
#
# The runner properties are fixed on purpose: every property is part of BuildBuddy's snapshot key,
# so changing one makes every later run cold until a new snapshot is seeded.
set -euo pipefail

REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$REPO_ROOT"

seed=false
if [ "${1-}" = --seed ]; then
    seed=true
    shift
fi
if [ "$#" -eq 0 ]; then
    echo "usage: scripts/remote-verify.sh [--seed] <just recipe> [args...]" >&2
    exit 2
fi
# `bb remote` parses `git branch` and refuses a state it does not know: with some git versions a
# detached HEAD (for example a `git worktree add --detach` checkout) prints `* (no branch)` and bb
# stops with `unexpected branch state * (no branch)`. This is a bb rule, not part of the REAPI
# standard. bb 5.0.511 resolves such a HEAD itself (checked: a detached run exited 0), so this guard only
# protects older clients such as the 5.0.492 the CI pins. Fail before any side effect, and only on the exact
# output bb rejects, so a CI checkout that prints `(HEAD detached at ...)` keeps working. `--seed` is
# skipped: it names its branch with --run_from_branch, and the guard must not fail a path it has not tested.
# Read the whole list first: `git branch | grep -q` can stop git with SIGPIPE under `pipefail` once the
# list outgrows the pipe buffer, and the guard would then miss the very state it targets. LC_ALL=C and
# no colour or columns keep the text the same on every machine.
branch_list=$(LC_ALL=C git -c color.branch=false -c column.ui=never branch --list 2>/dev/null || true)
if [ "$seed" != true ] && grep -q '^\* (no branch)$' <<<"$branch_list"; then
    echo "error: this git prints '* (no branch)' for the current HEAD, which \`bb remote\` rejects" >&2
    echo "       (unexpected branch state). Check out a named branch first: git switch -c <name>" >&2
    exit 2
fi
if ! command -v bb >/dev/null; then
    echo "error: the BuildBuddy CLI \`bb\` is not on PATH (https://github.com/buildbuddy-io/bazel/releases)" >&2
    exit 2
fi

if [ -z "${BUILDBUDDY_API_KEY-}" ]; then
    service=${OMP_REMOTE_KEYCHAIN_SERVICE:-buildbuddy-omp}
    if ! BUILDBUDDY_API_KEY=$(security find-generic-password -s "$service" -w 2>/dev/null); then
        echo "error: no BuildBuddy API key: set BUILDBUDDY_API_KEY or store one in the Keychain" \
            "service '$service' (security add-generic-password -a \"\$USER\" -s $service -w)" >&2
        exit 2
    fi
fi
export BUILDBUDDY_API_KEY

# `bb remote` refuses to start outside a Bazel workspace. The tracked, empty MODULE.bazel is that
# marker; if a checkout lacks it (an older branch), it is created here and removed on exit. The
# bazel-* workspace symlinks `bb` creates are disposable, ignored by git, and removed on exit.
module_created=false
had_bazel_bin=false
had_bazel_out=false
had_bazel_testlogs=false
had_bazel_workspace=false
[ -e MODULE.bazel ] || module_created=true
[ -h bazel-bin ] && had_bazel_bin=true
[ -h bazel-out ] && had_bazel_out=true
[ -h bazel-testlogs ] && had_bazel_testlogs=true
[ -h bazel-oh-my-pi ] && had_bazel_workspace=true
cleanup_remote_markers() {
	$module_created && rm -f "$REPO_ROOT/MODULE.bazel"
	! $had_bazel_bin && rm -f "$REPO_ROOT/bazel-bin"
	! $had_bazel_out && rm -f "$REPO_ROOT/bazel-out"
	! $had_bazel_testlogs && rm -f "$REPO_ROOT/bazel-testlogs"
	! $had_bazel_workspace && rm -f "$REPO_ROOT/bazel-oh-my-pi"
}
trap cleanup_remote_markers EXIT
if $module_created; then
	: >MODULE.bazel
fi

# With several git remotes bb asks which one the runner fetches from; answer once.
if [ "$(git remote | wc -l)" -gt 1 ] && [ -z "$(git config --get buildbuddy.remote-bazel-remote-name || true)" ]; then
    git config --local buildbuddy.remote-bazel-remote-name "${OMP_REMOTE_GIT_REMOTE:-origin}"
fi

# The repository's remote execution base is omp2. Allow CI or a local experiment to override it,
# but never infer it from origin/HEAD, which points at main in ordinary clones.
default_branch=${OMP_REMOTE_DEFAULT_BRANCH:-omp2}

# bb resolves the default branch as a local branch (`git rev-parse <branch>`). A pull-request
# checkout is a detached merge commit with no local branches, so fetch it shallowly when missing.
# The ADR bookkeeping check (justfile `check-adr-bookkeeping`) runs `--base origin/$default_branch
# --merge-base`, which needs the remote-tracking ref and enough history to reach the merge base with
# HEAD: fetch both refs, 200 commits deep (ci.yml's bookkeeping job uses 100 for its own PR range).
remote=${OMP_REMOTE_GIT_REMOTE:-origin}
if ! git rev-parse --verify --quiet "refs/heads/$default_branch" >/dev/null \
    || ! git rev-parse --verify --quiet "refs/remotes/$remote/$default_branch" >/dev/null; then
    git fetch --quiet --no-tags --depth=200 "$remote" \
        "+refs/heads/$default_branch:refs/heads/$default_branch" \
        "+refs/heads/$default_branch:refs/remotes/$remote/$default_branch"
fi

# `bb remote` splits an --env value at commas, so the helper escapes them (see remote-verify-env.sh).
just_args_env=$(scripts/remote-verify-env.sh "$@")

# The key stays out of argv (visible in `ps`): bb reads BUILDBUDDY_API_KEY, exported above, from
# its environment (ADR 0040, Findings 4).
args=(
    --os=linux
    --arch=amd64
    --container_image=docker://ghcr.io/blyzer/omp-reapi@sha256:594261301b292693d05d8eff36bd03a27cd3463acb85bacd4433aee2b616796f
    --runner_exec_properties=EstimatedCPU=8
    --runner_exec_properties=EstimatedMemory=16GB
    --runner_exec_properties=EstimatedFreeDiskBytes=60GB
    --runner_exec_properties=remote-snapshot-save-policy=none-available
    --runner_exec_properties=snapshot-read-policy=local-first
    --timeout=60m
    "$just_args_env"
    "--env=OMP_REMOTE_HEAD_COMMIT=$(git rev-parse HEAD)"
    "--env=OMP_REMOTE_HEAD_DIRTY=$(git status --porcelain | wc -l | tr -d ' ')"
)
if [ "$seed" = true ]; then
    args+=(
        "--run_from_branch=$default_branch"
        --remote_run_header=x-buildbuddy-platform.remote-snapshot-save-policy=always
    )
fi

# Not `exec`: the EXIT trap above must still remove the marker.
# LIVE_REAPI_TESTS=1 preserves BUILDBUDDY_API_KEY on the runner so the live gRPC tests
# in crates/exec-reapi/tests/live_buildbuddy.rs can authenticate (see runner.sh).
GIT_REPO_DEFAULT_BRANCH=$default_branch bb remote "${args[@]}" \
	"--env=LIVE_REAPI_TESTS=${LIVE_REAPI_TESTS-}" \
	"--env=LIVE_DELEGATED_TESTS=${LIVE_DELEGATED_TESTS-}" \
	--script="$(<scripts/remote-verify-runner.sh)"
