# omp workspace command runner — the source of truth for workspace commands.
# `just` or `just --list` shows every recipe; `just <recipe>` runs one.
# Keep in sync with .github/workflows/ci.yml and each crate's README.

set shell := ["bash", "-euo", "pipefail", "-c"]

# Local opt-in: `just` looks for the git-ignored file `.just.local.env` in this directory and
# then in each parent directory, and adds the KEY=VALUE lines of the first one it finds to
# every recipe's environment (a variable already set in the environment wins). CI and
# BuildBuddy checkouts have no such file, and scripts/attest-local.py runs every recipe with
# `just --no-dotenv`, so an attestation never reads it.
# Incremental builds for everyday local work:
#   printf 'CARGO_PROFILE_DEV_INCREMENTAL=true\nCARGO_PROFILE_TEST_INCREMENTAL=true\n' > .just.local.env
set dotenv-filename := ".just.local.env"

# List available recipes.
default:
    @just --list

# ---------------------------------------------------------------------------
# Setup
# ---------------------------------------------------------------------------

# One-time embedded-Python fetch crates/py needs before it builds; re-run freely, skips work once the stamp matches crates/py/requirements.txt.
[group('setup')]
setup-python:
    crates/py/scripts/fetch-python.sh

# Install the guard hooks from .githooks (subject length, protected branches, no branch deletes) into this clone's hooks dir; re-run to update.
[group('setup')]
install-githooks:
    scripts/install-githooks.sh

# ---------------------------------------------------------------------------
# Format & lint
# ---------------------------------------------------------------------------

# Format the whole repo in place: Rust (rustfmt) + Protobuf (buf).
[group('format & lint')]
fmt: fmt-rust fmt-streams proto-fmt

# Format every Rust source in place (hard tabs, see rustfmt.toml).
[group('format & lint')]
fmt-rust:
    cargo fmt --all

# Reindent stream!/try_stream! macro bodies that rustfmt cannot parse (yield).
[group('format & lint')]
fmt-streams *paths='crates':
    python3 scripts/fmt-stream.py {{ paths }}

# Check the whole repo's formatting without writing (CI gate).
[group('format & lint')]
fmt-check: fmt-check-rust proto-fmt-check

[group('format & lint')]
fmt-check-rust:
    cargo fmt --all -- --check

# Format every `.proto` schema under crates/proto in place (buf.yaml), then regenerate the committed descriptor set (`proto-regen`) so a format change cannot leave the drift test red.
[group('format & lint')]
proto-fmt:
    cd crates/proto && buf format -w
    {{ just_executable() }} proto-regen

# Check `.proto` formatting under crates/proto without writing.
[group('format & lint')]
proto-fmt-check:
    cd crates/proto && buf format -d --exit-code

# Lint every `.proto` schema under crates/proto (buf.yaml rules).
[group('format & lint')]
proto-lint:
    cd crates/proto && buf lint

# Check `.proto` wire compatibility against omp2 (buf.yaml `breaking`).
[group('format & lint')]
proto-breaking:
    buf breaking crates/proto --against '.git#branch=omp2,subdir=crates/proto'

# Rewrite crates/proto/omp_descriptor_set.bin from crates/proto/proto, then re-run the drift check (ADR 0083 S1).
[group('format & lint')]
proto-regen:
    cargo test -p omp-proto --locked --test descriptor_set -- --ignored --exact regenerate_descriptor_set
    cargo test -p omp-proto --locked --test descriptor_set -- --exact descriptor_set_is_deterministic

# Lint the Rust workspace with clippy (CI flags; own target dir so the
# RUSTC_WORKSPACE_WRAPPER fingerprint never ping-pongs check/test artifacts).
# The directory is the one remote-heavy-local's clippy lines and attest-local's
# macos-lint use, so one attestation compiles the clippy graph once.
# `--all-targets` holds tests, examples and benches to the same policy as
# library code (e.g. clippy.toml's `std::sync::Mutex` ban).
[group('format & lint')]
clippy:
    CARGO_TARGET_DIR="$HOME/.cache/omp-target-clippy" cargo clippy --workspace --all-targets --locked

# Warn (never fails) on lock-wrapped map/set state (`Mutex<HashMap<…>>` etc.); prefer
# `dashmap::DashMap`/`DashSet` or another concurrent structure. clippy's `disallowed-types`
# matches type paths only (no generic args), so this can't live in clippy.toml.
[group('format & lint')]
lint-locked-maps:
    #!/usr/bin/env bash
    set -euo pipefail
    matches=$(grep -rnE --include='*.rs' \
        '(Mutex|RwLock)<[[:space:]]*((std|indexmap|im|omp_core)::([a-z_]+::)*)?((Fx)?Hash|BTree|Index|Sparse)(Map|Set)<' \
        crates || true)
    if [[ -n "$matches" ]]; then
        echo "warning: lock-wrapped map/set state — prefer dashmap::DashMap/DashSet or another concurrent structure:"
        echo "$matches"
    fi

# Scan for banned inline qualified paths (`std::sync::atomic::AtomicU32`, `crate::`/`super::`),
# mostly-Arc-wrapped structs, and `Mutex<Arc<…>>`-style locks, plus model-name
# hardcoding in crates/inference (see tools/lintx).
[group('format & lint')]
lintx *paths='crates':
    cargo run --quiet --release --locked --manifest-path tools/lintx/Cargo.toml -- {{ paths }}

# Autofix banned inline paths in place (conservative: ambiguous cases stay diagnostics). Run `just fmt` afterwards.
[group('format & lint')]
lintx-fix *paths='crates':
    cargo run --quiet --release --locked --manifest-path tools/lintx/Cargo.toml -- --fix {{ paths }}

# ADR 0035 ratchets, two baselines under tools/lintx/baselines/. Fail when a crate has more bare-`Str`/`String`
# error variants (`error-str-payload`) or formatted error values (`error-format`) than error-formatting.toml, or
# more hand-written enum<->string tables (`enum-str-table`, `enum-display-table`) than enum-tables.toml.
[group('format & lint')]
lintx-ratchet:
    cargo run --quiet --release --locked --manifest-path tools/lintx/Cargo.toml -- --ratchet tools/lintx/baselines/error-formatting.toml crates
    cargo run --quiet --release --locked --manifest-path tools/lintx/Cargo.toml -- --ratchet-set enum-tables --ratchet tools/lintx/baselines/enum-tables.toml crates

# Lower the error-formatting baseline after migrating sites. Refuses (writes nothing) if any count rose.
[group('format & lint')]
lintx-ratchet-update:
    cargo run --quiet --release --locked --manifest-path tools/lintx/Cargo.toml -- --ratchet-update tools/lintx/baselines/error-formatting.toml crates

# Lower the enum-table baseline after migrating tables to `strum`. Refuses (writes nothing) if any count rose.
[group('format & lint')]
lintx-enum-tables-update:
    cargo run --quiet --release --locked --manifest-path tools/lintx/Cargo.toml -- --ratchet-set enum-tables --ratchet-update tools/lintx/baselines/enum-tables.toml crates

# Run on a quiet machine before opening a pull request; a red that passes when rerun alone is load, not a defect.
# Local replica of the macOS CI gates in this checkout (scripts/local-ci.sh): `cheap`, `objectives`, `tail` or `all`.
[group('build & check')]
local-ci mode='all':
    bash scripts/local-ci.sh {{ mode }}

# lintx's own unit tests (a separate Cargo workspace, so `just test` does not run them).
[group('test')]
lintx-test:
    cargo test --locked --manifest-path tools/lintx/Cargo.toml

# The `.omp/tools` agent tools' Bun contract tests (local only: CI is the Cargo gate, so neither CI nor `just test` runs them).
[group('test')]
tools-test:
    cd .omp/tools && bun install --frozen-lockfile && bun test

# Run a `just` recipe on a BuildBuddy remote Linux runner over this checkout, uncommitted changes included (ADR 0040 Slice 0; optional: needs `bb` and a BuildBuddy API key, see scripts/remote-verify.sh).
[group('remote')]
remote +recipe:
    scripts/remote-verify.sh {{ recipe }}

# `just test-pkg <pkg>` on a BuildBuddy remote Linux runner (see `remote`).
[group('remote')]
remote-test-pkg pkg:
    scripts/remote-verify.sh test-pkg {{ pkg }}

# Run the live REAPI gRPC tests against BuildBuddy (crates/exec-reapi/tests/live_buildbuddy.rs).
# Unlike `remote-test-pkg`, this preserves BUILDBUDDY_API_KEY on the runner so the live tests
# can authenticate, and passes --run-ignored only so the #[ignore]d live tests actually run.
# Use only when you want to verify the REAPI client against a real endpoint.
[group('remote')]
remote-live-reapi:
    #!/usr/bin/env bash
    set -euo pipefail
    LIVE_REAPI_TESTS=1 scripts/remote-verify.sh remote-live-reapi-tests


# Run the live delegated-route proof (crates/e2e/tests/p9_delegated_live.rs, ADR 0081 S3) on a
# BuildBuddy Linux runner. It submits one real `echo` job through the production route, so it
# spends runner time: run it only when the owner has authorised the spend. The runner keeps
# BUILDBUDDY_API_KEY for this recipe only, as the host-held key the placement authority leases.
[group('remote')]
remote-live-delegated:
    #!/usr/bin/env bash
    set -euo pipefail
    LIVE_DELEGATED_TESTS=1 scripts/remote-verify.sh remote-live-delegated-tests

# The body of `remote-live-delegated`: the #[ignore]d live test, with its output shown.
[group('remote')]
remote-live-delegated-tests:
    command -v bwrap >/dev/null 2>&1 || (sudo -n apt-get update -qq && sudo -n apt-get install -y -qq bubblewrap)
    NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p omp-e2e --test p9_delegated_live --locked --run-ignored only --no-capture --no-fail-fast --status-level all --final-status-level all 2>&1 | cat

# Run the live tiny-model artifact proof (crates/ai/tests/tiny_artifact_live.rs) on a BuildBuddy
# Linux runner. It downloads the smallest curated GGUF (~229 MB) from its pinned Hugging Face source
# and checks length and SHA-256; no credential is needed. It is #[ignore]d and refuses to run without
# LIVE_TINY_MODEL_TESTS=1, which this recipe sets.
[group('remote')]
remote-live-tiny-models:
    #!/usr/bin/env bash
    set -euo pipefail
    LIVE_TINY_MODEL_TESTS=1 scripts/remote-verify.sh remote-live-tiny-models-tests

# The body of `remote-live-tiny-models`: the #[ignore]d live test, with its output shown.
[group('remote')]
remote-live-tiny-models-tests:
    NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p omp-ai --features local --test tiny_artifact_live --locked --run-ignored only --no-capture --no-fail-fast --status-level all --final-status-level all 2>&1 | cat

# The default-skip proof: the same test binary with no opt-in, so the live test is reported as SKIP.
[group('remote')]
remote-plain-tiny-models:
    NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p omp-ai --features local --test tiny_artifact_live --locked --no-tests=pass --no-fail-fast --status-level all --final-status-level all 2>&1 | cat

# Print every nextest result so remote test evidence includes its Summary line. The remote image does not ship bubblewrap and its user has passwordless sudo, so install it first (the same line as `remote-live-bubblewrap`): without it the Bubblewrap probe fails the P9 proofs in `omp-e2e`.
# Verify the exact HEAD commit and append one record per run to
# docs/attestations/omp2.jsonl (scripts/attest-local.py). Replaces the PR gate for omp2:
# run it on the commit you intend to land, then fast-forward or merge only when it passes.
# On Darwin this also runs macos-lint and macos-rust, the macOS CI objectives.
[group('remote')]
attest-local commit="HEAD":
    scripts/attest-local.py {{ commit }}

[group('remote')]
remote-plain-test pkg:
    command -v bwrap >/dev/null 2>&1 || (sudo -n apt-get update -qq && sudo -n apt-get install -y -qq bubblewrap)
    NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p {{ pkg }} --locked --no-fail-fast --status-level all --final-status-level all 2>&1 | cat

# Same as remote-plain-test with a feature set, for opt-in capabilities such as cap-shell-archive.
[group('remote')]
remote-plain-test-features pkg features:
    NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p {{ pkg }} --features {{ features }} --locked --no-fail-fast --status-level all --final-status-level all 2>&1 | cat

# ADR 0078 S2: focused correctness checks, including the non-ignored benchmark harness tests.
# Run with `just remote remote-test-shared-auth`; measurements remain opt-in below.
[group('remote')]
remote-test-shared-auth:
    NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p omp-driver --lib --locked -E 'test(shared_auth)' --no-tests=fail --no-fail-fast --status-level all --final-status-level all 2>&1 | cat
    NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p omp-driver --test it --locked -E 'test(child_stack_reuses_the_parent_catalog_and_authentication_objects)' --no-tests=fail --no-fail-fast --status-level all --final-status-level all 2>&1 | cat

# ADR 0078 S2: full kernel/subagent measurements, fresh worker per sample. Use libtest,
# not nextest: the orchestrator can run for hours. No live provider or real key is used.
[group('remote')]
remote-bench-shared-auth-full reps="9" children="1,4,16" profile="release":
    case '{{ profile }}' in release|dev) ;; *) echo "profile must be release or dev" >&2; exit 2;; esac
    command -v bwrap >/dev/null 2>&1 || (sudo -n apt-get update -qq && sudo -n apt-get install -y -qq bubblewrap)
    echo "bench git sha: $(git rev-parse HEAD) (remote runner also applies the worktree patch)"
    OMP_BENCH_REPS='{{ reps }}' OMP_BENCH_CHILDREN='{{ children }}' OMP_BENCH_PROFILE='{{ profile }}' OMP_BENCH_GIT_SHA=$(git rev-parse HEAD) cargo test --profile '{{ profile }}' -p omp-driver --lib --locked registry::shared_auth_full_bench::bench_orchestrator -- --ignored --exact --nocapture 2>&1 | cat

# Run only the live REAPI gRPC tests (#[ignore]d) with --run-ignored only.
# This recipe is called only by `remote-live-reapi`, which sets LIVE_REAPI_TESTS=1
# so the runner preserves BUILDBUDDY_API_KEY for authentication.
[group('remote')]
remote-live-reapi-tests:
    NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p omp-exec-reapi --locked --run-ignored only --no-fail-fast --status-level all --final-status-level all 2>&1 | cat
# Save the BuildBuddy runner snapshot from the `omp2` base branch. The seed must not follow `origin/HEAD`.
[group('remote')]
remote-seed:
    OMP_REMOTE_DEFAULT_BRANCH=omp2 scripts/remote-verify.sh --seed remote-plain-test omp-envd

## Fast connectivity/auth probe; no Cargo work.
[group('remote')]
remote-probe:
    printf 'buildbuddy remote probe ok\\n'
# ADR 0085 LP1: does the runner hold the caller's BuildBuddy key? Prints only a SHA-256 prefix of
# $BUILDBUDDY_API_KEY as the runner sees it, never the value. Compare it to the host's own prefix.
# Take the host prefix with `printf '%s' "$BUILDBUDDY_API_KEY" | shasum -a 256 | cut -c1-8`, which
# reads the variable and puts no key value in a command line (see AGENTS.md, Verification policy).
[group('remote')]
remote-key-probe:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -z "${BUILDBUDDY_API_KEY-}" ]; then echo "lp1: runner key ABSENT"; exit 0; fi
    printf 'lp1: runner key present, length %s, sha256 prefix %s\n' "${#BUILDBUDDY_API_KEY}" "$(printf '%s' "$BUILDBUDDY_API_KEY" | sha256sum | cut -c1-8)"

# Run the Linux-valid Cargo verification set in one remote runner so the
# runner-home Cargo target and Python cache are reused between phases. Protobuf
# checks remain in the GitHub gate because they need the repository's `buf`.
# Clippy keeps its own target under $HOME: a checkout-relative target/ is wiped by every
# `bb remote` run, which made clippy cold each time. No separate `cargo check`: clippy
# type-checks the whole workspace.
[group('remote')]
remote-heavy:
    command -v bwrap >/dev/null 2>&1 || (sudo -n apt-get update -qq && sudo -n apt-get install -y -qq bubblewrap)
    # The live Bubblewrap tests fail here instead of skipping when it cannot start (CI `remote_linux`).
    # OMP_REQUIRE_LIVE_RELAY does the same for the scoped network: other tests accept a refused relay
    # as a limit of the host, so this run must prove that the relay starts.
    # The runner's kernel (Linux 5.15) has no Landlock (`landlock_create_ruleset` gives ENOSYS), so
    # the live Landlock tests skip here: `just linux-vm omp-sandbox` proves them, and the system call
    # filters' verdicts on a current ARM64 kernel.
    OMP_REQUIRE_LIVE_BUBBLEWRAP=1 OMP_REQUIRE_LIVE_RELAY=1 cargo nextest run --workspace --exclude omp-e2e --locked
    cargo test --doc --workspace --exclude omp-e2e --locked
    CARGO_TARGET_DIR="$HOME/.cache/omp-target-clippy" cargo clippy --workspace --all-targets --locked
    # ADR 0049 D3.7: the workspace runs above build realtime-core only. The native live peer
    # (realtime-media) and its unit tests run here.
    cargo nextest run -p omp-ai --features realtime-media --locked --no-fail-fast
    CARGO_TARGET_DIR="$HOME/.cache/omp-target-clippy" cargo clippy -p omp-ai --all-targets --features realtime-media --locked

# The Cargo bodies of the Linux CI jobs, for `vars.CI_LINUX_MODE` = `remote`: the job then runs
# on the self-hosted Mac and hands these commands to `scripts/remote-verify.sh <recipe>`
# (docs/research/ci-macos-runner-fallback.md). Each runs the commands of that job's
# github-hosted steps; keep the two in sync. The runner script prepares vendor/python first.
# ci.yml wires ci-lintx-ratchet and ci-runtime-spec (both proven on BuildBuddy). ci-lint-linux,
# ci-p9-p10-linux and ci-p7-linux are not wired yet: their jobs stay on ubuntu-24.04 until proven.

# `lintx_ratchet` in CI: lintx's own tests, then the error-formatting and enum-table ratchets.
[group('remote')]
ci-lintx-ratchet: lintx-test lintx-ratchet

# `runtime_spec` in CI: generate and validate the runtime symbol specification.
[group('remote')]
ci-runtime-spec:
    cargo -Zscript scripts/check-spec.rs -- target/runtime-symbol-spec.json

# `lint_linux` in CI: clippy with --keep-going (in the runner-home target `remote-heavy` uses), then both cap profiles.
[group('remote')]
ci-lint-linux:
    test -f vendor/python/pyo3-config.txt
    CARGO_TARGET_DIR="$HOME/.cache/omp-target-clippy" cargo clippy --workspace --all-targets --locked --keep-going
    just check-minimal-caps

# `p9_p10_linux` in CI: proofs P9, P10, P11 and P14, then the tool source routing check.
[group('remote')]
ci-p9-p10-linux:
    test -f vendor/python/pyo3-config.txt
    test -x vendor/python/install/bin/python3.14td
    cargo nextest run --profile ci -p omp-e2e --locked \
        --test p9_isolation \
        --test p9_extension_control \
        --test p9_agent_settled \
        --test p9_hook_data_authority \
        --test p9_continuation_grants \
        --test p9_eval_bridge_owner \
        --test p9_unavailable_guard \
        --test p10_lift_idempotence \
        --test p11_collab_spectator \
        --test p14_session_attach
    cargo nextest run --profile ci -p omp-e2e --test tool_sources --locked

# `p7_linux` in CI: terminal proof P7 on a Linux PTY.
[group('remote')]
ci-p7-linux:
    test -f vendor/python/pyo3-config.txt
    test -x vendor/python/install/bin/python3.14td
    TERM=xterm-256color cargo nextest run --profile ci -p omp-e2e --test p7_tui --test p7_tsp --locked

# Fail when a repo text surface (AGENTS.md, docs, .omp, crate READMEs) teaches a patch-script
# recipe. AGENTS.md "Editing Discipline" binds every prompt and skill body authored here.
[group('format & lint')]
lint-editing-discipline:
    python3 scripts/check-editing-discipline.py

# Fail when a proof in crates/e2e/tests is not run by `just e2e` and by a CI job. AGENTS.md: every
# proof is gated in CI, and ci.yml and `just e2e` stay in step (CI: the `Rust format` job).
[group('format & lint')]
check-e2e-wiring:
    python3 scripts/check-e2e-wiring.py

# Fail when a changed ADR does not carry its docs/adr/STATUS.md row (AGENTS.md "Docs Ledgers"). Opt out
# with an `ADR-status: unchanged <reason>` line in a commit message. Committed state only. CI: the `Rust format` job.
[group('format & lint')]
check-adr-bookkeeping:
    python3 scripts/check-adr-bookkeeping.py --base origin/omp2 --merge-base
# Report whether each `Verified:` seal in docs/adr/STATUS.md is CURRENT, STALE, LIVE or UNKNOWN. Fails only on a malformed seal or a named test that is missing or not a test. Committed state only. CI: the `Rust format` job.
[group('format & lint')]
adr-seals:
    python3 scripts/check-adr-seals.py
# The python checks and tests of CI's `Rust format` job, in CI's order and with the system python3
# (CI installs no PyYAML, so the yaml-gated tests skip there too). `attest-local` runs this so a
# push cannot go red on them. scripts/test_ci_format_steps.py keeps it equal to ci.yml.
[group('format & lint')]
ci-format-steps:
    python3 scripts/check-ci-paths.py
    python3 scripts/test_check_ci_paths.py
    python3 scripts/test_hosted_runners.py
    python3 scripts/test_ci_scope.py
    python3 scripts/test_githooks.py
    cd scripts && python3 -m unittest test_macos_worker_guard
    cd scripts && python3 -m unittest test_macos_worker_state
    python3 scripts/test_ci_optional_workflows.py
    python3 scripts/test_affected_crates.py
    python3 scripts/check-editing-discipline.py
    python3 scripts/check-e2e-wiring.py
    python3 scripts/test_check_e2e_wiring.py
    python3 scripts/test_check_async_executors.py
    python3 scripts/check-async-executors.py
    python3 scripts/test_ff_merge.py
    python3 scripts/test_check_adr_bookkeeping.py
    python3 scripts/test_check_adr_seals.py
    python3 scripts/test_attest_local.py
    python3 scripts/test_linux_vm.py
    python3 scripts/check-adr-seals.py
# Run every formatter-check and linter this repo defines.
[group('format & lint')]
lint: fmt-check clippy proto-lint lint-locked-maps lintx-ratchet lint-editing-discipline check-e2e-wiring check-adr-bookkeeping adr-seals

# ---------------------------------------------------------------------------
# Build & check
# ---------------------------------------------------------------------------

# Typecheck the whole workspace.
[group('build & check')]
check:
    cargo check --workspace --locked

# Typecheck a single crate, e.g. `just check-pkg omp-agent`.
[group('build & check')]
check-pkg pkg:
    cargo check -p {{ pkg }} --locked

# Typecheck a single crate with a feature set, e.g. `just check-pkg-features omp-envd cap-shell-archive`.
[group('build & check')]
check-pkg-features pkg features:
    cargo check -p {{ pkg }} --features {{ features }} --locked

# ADR 0049 Phase 3: default `omp` (`omp-app`, every `cap-*` on) and the
# minimal profile (`local` only). Selected unification is required so the
# workspace resolver cannot turn a cap back on through another member.
# Each capability crate must be absent from `omp-envd` (cargo exit 101,
# "did not match any packages"). Any other cargo failure fails the recipe.
[group('build & check')]
check-minimal-caps:
    #!/usr/bin/env bash
    set -euo pipefail
    selected=(--locked --no-default-features --config 'resolver.feature-unification="selected"')
    # Forge/CI contract crates are optional on omp-tools as well as envd, so
    # selected unification leaves them (and the delegated routers) out of the
    # envd graph when the caps are off. Family variants stay either way; the
    # forge/ci modules and chat cards compile with the matching cap features
    # (on by default in omp-app).
    for pkg in omp-desktop omp-webview omp-audio omp-ssh omp-forge omp-forge-delegated omp-ci omp-ci-delegated; do
        status=0
        out=$(cargo tree -p omp-envd -i "$pkg" "${selected[@]}" 2>&1) || status=$?
        if [[ "$status" -eq 0 ]]; then
            printf 'error: %s is in the omp-envd graph with cap features off\n%s\n' "$pkg" "$out" >&2
            exit 1
        fi
        if [[ "$status" -ne 101 || "$out" != *"did not match any packages"* ]]; then
            printf 'error: unexpected cargo tree result for %s (exit %s)\n%s\n' "$pkg" "$status" "$out" >&2
            exit 1
        fi
        printf 'absent from omp-envd (caps off): %s\n' "$pkg"
    done
    cargo check -p omp-app --locked
    cargo check -p omp-app --no-default-features --features local --locked \
        --config 'resolver.feature-unification="selected"'

# Build the `omp` CLI/daemon binary (dev profile).
[group('build & check')]
build:
    cargo build -p omp-app --bin omp --locked

# ADR 0083 S3b: the Python client tests. OMP_DESCRIPTOR_SET names the descriptor set the generator reads; OMP_BIN names an omp built from this commit, without which the real-daemon and session-socket tests skip. PYTHON picks the CPython interpreter with grpclib installed.
[group('python')]
python-client-tests:
    #!/usr/bin/env bash
    set -euo pipefail
    py="${PYTHON:-python3}"
    "$py" scripts/test_gen_python_client.py
    "$py" clients/python/test_omp_hello.py
    "$py" clients/python/test_omp_sessions.py
    "$py" scripts/test_build_python_wheel.py

# ADR 0083 S3b: `python-client-tests` on a BuildBuddy runner against a debug omp built from this checkout. The steps match the CI protobuf job.
[group('remote')]
remote-python-client-tests:
    #!/usr/bin/env bash
    set -euo pipefail
    work="$(mktemp -d)"
    cargo run --quiet --locked -p omp-proto --example descriptor_set -- "$work/descriptor-set.bin"
    cargo build --quiet -p omp-app --bin omp --locked
    target="$(cargo metadata --no-deps --format-version 1 --locked | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"
    export OMP_DESCRIPTOR_SET="$work/descriptor-set.bin"
    export OMP_BIN="$target/debug/omp"
    interpreter="$PWD/vendor/python/install/bin/python3.14td"
    [ -x "$interpreter" ] || interpreter="$PWD/vendor/python/install/bin/python3.14t"
    "$interpreter" -m venv "$work/venv"
    "$work/venv/bin/python" -m pip install --quiet --only-binary :all: -r clients/python/requirements.txt
    PYTHON="$work/venv/bin/python" just python-client-tests

# Build the `omp` CLI/daemon binary (release profile; macOS needs vendored release Python + Homebrew LLD, see AGENTS.md "Embedded Python").
[group('build & check')]
build-release:
    PYO3_CONFIG_FILE="{{ justfile_directory() }}/vendor/python-release/pyo3-config.txt" \
        cargo build -p omp-app --bin omp --release --locked

# ---------------------------------------------------------------------------
# Test
# ---------------------------------------------------------------------------
# Generate the tracked native Python type stub from PyO3 metadata embedded in
# the statically linked demo executable.
[group('build & check')]
gen-py-stubs:
    cargo build -p omp-py --bin omp-demo --features inspect --locked
    cargo run -p omp-py --bin stubgen --features inspect --locked -- \
        "${CARGO_TARGET_DIR:-target}/debug/omp-demo" crates/py/python

# Run every workspace unit/integration test except the e2e suite.
[group('test')]
test:
    cargo nextest run --workspace --exclude omp-e2e --locked
    cargo test --doc --workspace --exclude omp-e2e --locked

# Run every workspace test, e2e included (slow; prefer `just e2e` alone so failures are easy to attribute).
[group('test')]
test-all:
    cargo nextest run --workspace --locked
    cargo test --doc --workspace --locked

# Run tests for a single crate, e.g. `just test-pkg omp-edit`.
[group('test')]
test-pkg pkg:
    cargo nextest run -p {{ pkg }} --locked
    cargo test --doc -p {{ pkg }} --locked

# Tests of one crate on a real ARM64 Linux kernel in a VM on this Mac (Apple's `container`), as an
# ordinary user, where a live sandbox test that would skip fails. One run at a time; see the script.
# e.g. `just linux-vm omp-sandbox landlock` or `just linux-vm omp-envd 'test(/exec_sandbox/)'`.
[group('test')]
linux-vm crate filter='':
    scripts/linux-vm.sh {{ quote(crate) }} {{ quote(filter) }}

# Same commands as CI `Lint workspace (macOS)`. attest-local runs this on Darwin.
[group('test')]
macos-lint:
    bash scripts/ci-macos-objective.sh lint_macos

# Same commands as CI `Rust workspace and acceptance proofs`, including P12/Seatbelt.
# attest-local runs this on Darwin after the other recipes.
[group('test')]
macos-rust:
    bash scripts/ci-macos-objective.sh rust

# Same steps as remote-heavy, run on this machine. No bwrap install: that is Linux-only.
# Used by scripts/attest-local.py --local. The workspace run uses nextest profile `ci`
# (same retries, fail-fast and slow timeouts as the default profile), the command the
# macos-rust objective would otherwise repeat; attest-local then sets
# OMP_ATTEST_WORKSPACE_DONE=1 for macos-rust so the suite runs once per attestation.
[group('test')]
remote-heavy-local:
    cargo nextest run --profile ci --workspace --exclude omp-e2e --locked
    cargo test --doc --workspace --exclude omp-e2e --locked
    CARGO_TARGET_DIR="$HOME/.cache/omp-target-clippy" cargo clippy --workspace --all-targets --locked
    cargo nextest run -p omp-ai --features realtime-media --locked --no-fail-fast
    CARGO_TARGET_DIR="$HOME/.cache/omp-target-clippy" cargo clippy -p omp-ai --all-targets --features realtime-media --locked

# Every reader of documentation Markdown. scripts/attest-local.py runs it when recipes are reused across a
# Markdown change; a full attestation does not need it (remote-heavy and macos-rust cover the tests).
# The build is the one of remote-heavy-local, so the `cap-*` features and the `omp` binary that omp-envd's
# tests start match the reused run; only omp-tools (embeds docs/) and omp-envd (serves omp://) read it.
# `touch docs` makes crates/tools/build.rs run again: cargo compares times, and another worktree with
# the same target directory may have built its own docs after this checkout wrote these.
# check-docs-surface.py is not here: it reads docs/py/ and crates/py/ only, and those need a full attestation.
[group('test')]
attest-docs: check-adr-bookkeeping
    touch docs
    python3 scripts/check-python-examples.py
    cargo nextest run --profile ci --workspace --exclude omp-e2e --locked -E 'package(omp-tools) + package(omp-envd)'

# Run the macOS SSH backend loopback fixture with an ephemeral sshd and agent.
[group('test')]
test-ssh:
    scripts/ssh-loopback-fixture.sh cargo nextest run -p omp-exec-ssh --locked --run-ignored all

# ADR 0049 D5: first-party extension conformance (manifests, unittests, frozen API smoke).
[group('test')]
test-extensions:
    python3 scripts/check-extension-conformance.py

# ADR 0049 D5: alias for the full extension conformance gate.
[group('build & check')]
check-extensions:
    python3 scripts/check-extension-conformance.py

# ---------------------------------------------------------------------------
# E2E acceptance suite (crates/e2e, joined-system proofs P1-P12, P14)
# ---------------------------------------------------------------------------

# Compile every acceptance proof without running them.
[group('e2e')]
e2e-build:
    cargo nextest run -p omp-e2e --tests --no-run --locked

# Run harness unit tests and proofs P1-P6: doc race, cancel matrix, detached jobs, schema isolation, prefix stability, crash/resume.
[group('e2e')]
e2e-core:
    cargo nextest run -p omp-e2e --locked \
        --lib \
        --test p1_doc_race \
        --test p1_editor_buffer \
        --test p2_cancel_matrix \
        --test p3_detached_jobs \
        --test p4_schema_isolation \
        --test p5_prefix_stability \
        --test p6_crash_resume

# Run proof P7: real-PTY terminal UI lifecycle, and native Tern surfaces.
[group('e2e')]
e2e-p7:
    TERM=xterm-256color cargo nextest run -p omp-e2e --test p7_tui --test p7_tsp --locked

# Validate the P8 performance-baseline metric schema/contract (non-gating).
[group('e2e')]
e2e-p8:
    cargo nextest run -p omp-e2e --test p8_baselines --locked

# Run proof P9: isolated environment, extension control registration, and the
# credential isolation proofs. The last four need Seatbelt: they skip off macOS
# and, on macOS, fail when the Seatbelt probe fails. CI runs them in the macOS
# objective (`scripts/ci-macos-objective.sh`); keep the two lists in step.
[group('e2e')]
e2e-p9:
    cargo nextest run -p omp-e2e --locked \
        --test p9_isolation \
        --test p9_isolation_provider \
        --test p9_extension_control \
        --test p9_agent_settled \
        --test p9_hook_data_authority \
        --test p9_continuation_grants \
        --test p9_eval_bridge_owner \
        --test p9_unavailable_guard \
        --test p9_guard_calls \
        --test p9_extension_isolation \
        --test p9_hot_reload_devices \
        --test p9_credential_placement \
        --test g3_credential_containment \
        --test p9_delegated_route \
        --test p9_recovery_lookup \
        --test p9_exec_profile_routing \
        --test p9_delegated_live \
        --test p9_stored_account_live \
        --test p9_kill_resume_live \
        --test p9_kill_resume_loopback \
        --test p9_session_shell_isolation \
        --test adw_host_reach_tests

# Run proof P10: idempotent historical tool lift through live dispatch.
[group('e2e')]
e2e-p10:
    cargo nextest run -p omp-e2e --test p10_lift_idempotence --locked

# Run proof P11: spectator convergence through a real relay, and read-only enforcement.
[group('e2e')]
e2e-p11:
    cargo nextest run -p omp-e2e --test p11_collab_spectator --locked

# Run proof P12: the real `omp envd` relays a sandbox amendment prompt only to the issuing connection (needs Seatbelt: skips off macOS, fails on macOS without it).
[group('e2e')]
e2e-p12:
    cargo nextest run -p omp-e2e --test p12_daemon_approvals --locked

# Run proof P13: remote execution via the `omp-exec` backend.
[group('e2e')]
e2e-p13:
    cargo nextest run -p omp-e2e --test p13_remote_exec --locked

# Run proof P14: a read-only observer converges over the owner socket and cannot steer.
[group('e2e')]
e2e-p14:
    cargo nextest run -p omp-e2e --test p14_session_attach --locked

# Run proof P15: session listing over an SSH stream-local forward.
[group('e2e')]
e2e-p15:
    cargo nextest run -p omp-e2e --test p15_session_list_over_ssh --locked

# Run proof P16: an observer converges over an SSH stream-local forward.
[group('e2e')]
e2e-p16:
    cargo nextest run -p omp-e2e --test p16_observe_over_ssh --locked

# Run proof P17: `auth-gateway serve` speaks TLS 1.3 off plaintext, with optional mutual TLS, and refuses a non-loopback bind without TLS.
[group('e2e')]
e2e-p17:
    cargo nextest run -p omp-e2e --test p17_gateway_tls --locked

# Record a fresh P8 performance-baseline artifact.
[group('e2e')]
e2e-baseline:
    cargo build -p omp-e2e --bin baseline --bin omp_e2e_host --locked
    cargo run -p omp-e2e --bin baseline --locked -- \
        --samples 30 --mode all --daemon-state all --workload all \
        --artifact target/e2e-artifacts/p8-baselines.json

# Run the real W1-W9 matrix remotely and export its raw artifact for CI upload.
[group('remote')]
remote-p8-baseline:
    #!/usr/bin/env bash
    set -euo pipefail
    status=0
    just e2e-baseline || status=$?
    if [ -f target/e2e-artifacts/p8-baselines.json ]; then
        echo OMP_P8_ARTIFACT_BEGIN
        base64 -w0 target/e2e-artifacts/p8-baselines.json
        echo
        echo OMP_P8_ARTIFACT_END
    fi
    exit "$status"

# Run the tool-sources check: production environment source routing and shared document snapshots.
[group('e2e')]
e2e-tool-sources:
    cargo nextest run -p omp-e2e --test tool_sources --locked

# Run every P1-P16 proof plus the tool-sources check (CI runs P1-P8 and P12 on macOS, plus P7, P9-P14 and tool_sources on Linux).
[group('e2e')]
e2e: e2e-build e2e-core e2e-p7 e2e-p9 e2e-p10 e2e-p11 e2e-p12 e2e-p13 e2e-p14 e2e-p15 e2e-p16 e2e-p17 e2e-tool-sources e2e-p8

# ---------------------------------------------------------------------------
# LLM catalog & compat cascade (crates/catalog)
# ---------------------------------------------------------------------------

# Run the taxonomy and compat-cascade test suites.
[group('catalog')]
catalog-test:
    cargo nextest run -p omp-catalog --lib taxonomy
    cargo nextest run -p omp-catalog --test compat_cascade

# Rebuild crates/catalog/data/{catalog.postcard,sources.lock.json} from the oracle fixtures and KDL rules (run after editing any of them). OMP_LLM_CATALOG_REGEN lets the build compile against the stale snapshot being replaced.
[group('catalog')]
catalog-snapshot:
    OMP_LLM_CATALOG_REGEN=1 cargo run -p omp-catalog --example generate_snapshot --locked -- --relock

# Policy tests for the v1 roster importer (plain Python; no cargo).
catalog-import-tests:
    python3 -m unittest crates/catalog/scripts/test_import_v1_models.py

# Refresh the model roster fixture from pi's generated models.json (e.g. `git show origin/main:packages/catalog/src/models.json > /tmp/models.json`), then rebuild the snapshot. A second argument (`sambanova,helmcode`) limits the import to those providers and keeps the rest of the roster.
[group('catalog')]
catalog-import-v1 models_json only='':
    python3 crates/catalog/scripts/import_v1_models.py --v1 {{ models_json }}{{ if only == "" { "" } else { " --only " + only } }}
    just catalog-snapshot

# ---------------------------------------------------------------------------
# Run & explore
# ---------------------------------------------------------------------------

# Run the `omp` CLI, e.g. `just run -- --help`.
[group('run')]
run *args:
    cargo run -p omp-app --bin omp --locked -- {{ args }}

# Run the standalone `omp-sh` shell (shell-engine composed with builtins).
[group('run')]
run-shell *args:
    cargo run -p omp-shell-builtins --bin omp-sh --locked -- {{ args }}

# ---------------------------------------------------------------------------
# Example galleries (visual smoke tests for tui/gui/webview/ar/inference)
# ---------------------------------------------------------------------------

# Run an omp-tui example: gallery (default), chat, companies, footers, tml.
[group('examples')]
tui example="gallery":
    cargo run -p omp-tui --example {{ example }}

# Run an omp-gui example: chat (default), browser. Extra args pass through, e.g. `just gui chat -- --shot welcome /tmp/welcome.png`.
[group('examples')]
gui example="chat" *args:
    cargo run -p omp-gui --example {{ example }} -- {{ args }}

# Run an omp-webview example: child (default), frames, ipc, window. Most take a URL, e.g. `just webview frames -- https://example.com`.
[group('examples')]
webview example="child" *args:
    cargo run -p omp-webview --example {{ example }} -- {{ args }}

[group('examples')]
ar-roundtrip:
    cargo run -p omp-ar --example roundtrip

[group('examples')]
inference-smoke:
    cargo run -p omp-llm-inference --example applefm_smoke

# ---------------------------------------------------------------------------
# Licensing & release packaging
# ---------------------------------------------------------------------------

# Verify ci.yml's push paths match .github/ci-paths.txt, its pull_request trigger has no path filter, and the ruleset's required checks are ci.yml jobs.
[group('release')]
check-ci-paths:
    python3 scripts/check-ci-paths.py

# Verify locked Rust dependency licenses and sources with standard cargo-deny tooling.
[group('release')]
license-check:
    cargo deny --locked check licenses sources

# `just license-check` on a BuildBuddy runner. The remote image does not ship cargo-deny, so install the version CI pins (0.20.2) first, then run the same gate unchanged.
[group('remote')]
remote-license-check:
    command -v cargo-deny >/dev/null 2>&1 || cargo install --locked --version 0.20.2 cargo-deny
    cargo deny --locked check licenses sources

# ADR 0075: run the live Bubblewrap tests on a BuildBuddy runner. The remote image does not ship bubblewrap and its user has passwordless sudo, so install it first, then fail rather than skip when it is unavailable.
[group('remote')]
remote-live-bubblewrap:
    command -v bwrap >/dev/null 2>&1 || (sudo -n apt-get update -qq && sudo -n apt-get install -y -qq bubblewrap)
    OMP_REQUIRE_LIVE_BUBBLEWRAP=1 NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p omp-sandbox --locked --no-fail-fast --no-capture --status-level all --final-status-level all --test bubblewrap live_bubblewrap 2>&1 | cat
    OMP_REQUIRE_LIVE_BUBBLEWRAP=1 NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p omp-sandbox --locked --no-fail-fast --no-capture --status-level all --final-status-level all --test process_isolation 2>&1 | cat
    # With Landlock these prove that named pipes are blocked, without it that the plan does not claim so.
    OMP_REQUIRE_LIVE_BUBBLEWRAP=1 NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p omp-sandbox --locked --no-fail-fast --no-capture --status-level all --final-status-level all --test named_pipe_tests --test pipe_guard_tests 2>&1 | cat
    OMP_REQUIRE_LIVE_RELAY=1 NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p omp-sandbox --locked --no-fail-fast --no-capture --status-level all --final-status-level all --test scoped_relay_tests 2>&1 | cat
    OMP_REQUIRE_LIVE_BUBBLEWRAP=1 NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p omp-shell --locked --no-fail-fast --no-capture --status-level all --final-status-level all live_bubblewrap 2>&1 | cat
    OMP_REQUIRE_LIVE_BUBBLEWRAP=1 NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p omp-envd --locked --no-fail-fast --no-capture --status-level all --final-status-level all live_bubblewrap 2>&1 | cat

# ADR 0075 and ADR 0053 I-8: run the P9 proofs that need a user extension's sandboxed host, and the proof that a workflow phase reaches no process of the host, on a Linux BuildBuddy runner. First with the bubblewrap path pointing nowhere, where every proof must fail with the backend error; then with the real bubblewrap, where every proof must pass.
[group('remote')]
remote-p9-linux-gates:
    #!/usr/bin/env bash
    set -euo pipefail
    gates=(--test p9_extension_isolation --test p9_credential_placement --test p9_delegated_route --test p9_recovery_lookup --test p9_exec_profile_routing --test p9_continuation_grants --test p9_hot_reload_devices --test adw_host_reach_tests)
    run() { NEXTEST_HIDE_PROGRESS_BAR=1 cargo nextest run -p omp-e2e --locked --no-fail-fast --no-capture --status-level all --final-status-level all "${gates[@]}" 2>&1; }
    command -v bwrap >/dev/null 2>&1 || { sudo -n apt-get update -qq; sudo -n apt-get install -y -qq bubblewrap; }
    # One test passes here too: it is about a run that has no sandbox.
    echo "== bubblewrap path points nowhere: every proof must fail =="
    status=0
    OMP_SANDBOX_BWRAP=/nonexistent/bwrap run || status=$?
    echo "OMP_GATES_WITHOUT_BWRAP_EXIT=$status"
    test "$status" -ne 0
    echo "== with bubblewrap: every proof must pass =="
    status=0
    run || status=$?
    echo "OMP_GATES_WITH_BWRAP_EXIT=$status"
    exit "$status"

# Build the release binary and package it as dist/omp-<sha>-aarch64-apple-darwin.{tar.gz,pkg,sha256} (macOS arm64).
[group('release')]
package-macos: build-release
    scripts/package-macos.sh "$(cargo metadata --no-deps --format-version 1 --locked | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')/release/omp"

# Install the package-macos artifacts into a scratch prefix and check checksums, `omp --version` and the .pkg payload.
[group('release')]
install-smoke-macos dist="dist":
    scripts/install-smoke-macos.sh {{ dist }}

# Assemble npm publish packages from built release binaries.
[group('release')]
npm-package version binaries out="dist/npm":
    python3 scripts/gen-npm-packages.py --version {{ version }} --binaries {{ binaries }} --out {{ out }}

# ---------------------------------------------------------------------------
# Housekeeping
# ---------------------------------------------------------------------------

[group('housekeeping')]
clean:
    cargo clean

# Reproduce the CI "format" + "rust" jobs locally before pushing (skips macOS/Linux-only Python-toolchain verification steps).
[group('housekeeping')]
ci: fmt-check-rust clippy test e2e

# MEASUREMENT ONLY, not CI (docs/research/ci-build-size-triage.md, "Measured"): cold nextest --no-run --timings of
# <pkg>... with per-link timing, then one run of <focus>'s tests. Changes no CI job.
[group('remote')]
measure-test-build label focus +pkgs:
    scripts/measure-test-build.sh {{ label }} {{ focus }} {{ pkgs }}

# MEASUREMENT ONLY, not CI (ADR 0049 D3.7): cold `--timings` build, binary size, package count and timing summary of `omp` per feature set.
# Optional labels select and order a subset: default, no-default, local-embedding, local-stt, local-tts, local-all. Details: scripts/measure-feature-builds.sh.
[group('remote')]
measure-feature-builds *labels:
    scripts/measure-feature-builds.sh {{ labels }}
