#!/usr/bin/env bash
# local-ci.sh [cheap|objectives|tail|all]
# Local replica of the macOS CI gates, run in THIS checkout (the remote counterpart is remote-verify.sh).
# Use it before opening a pull request so the first CI run passes; run it on a quiet machine.
#
#   cheap       the fast jobs: format, CI-path policy, lintx ratchet, editing discipline, e2e wiring,
#               protobuf, extension conformance, and a parity check against scripts/ci-macos-objective.sh
#   objectives  scripts/ci-macos-objective.sh lint_macos, then rust: the very script the CI jobs run.
#               It stops at the first red, like CI does.
#   tail        the part of the rust objective after the workspace tests (doctests, frozen Python
#               examples, the omp-e2e groups), each step independent and nextest with --no-fail-fast, so
#               one timeout does not hide the rest
#   all         cheap, objectives, then tail
#
# Logs and a summary go to $LOCAL_CI_OUT (default target/local-ci). Exit status = number of failed steps.
# A red that passes when rerun alone is machine load, not a defect: the timing-sensitive tests (TUI,
# cancellation, concurrency) fail on a busy machine. Rerun it with
#   cargo nextest run -p <crate> -E 'test(<name>)'
# before concluding anything.
set -u
MODE=${1:-all}
case "$MODE" in cheap | objectives | tail | all) ;; *)
  echo "usage: local-ci.sh [cheap|objectives|tail|all]" >&2
  exit 2
  ;;
esac
ROOT=$(git rev-parse --show-toplevel) || exit 2
cd "$ROOT" || exit 2
OUT=${LOCAL_CI_OUT:-$ROOT/target/local-ci}
mkdir -p "$OUT"
: >"$OUT/summary.txt"

cores=$(sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo 1)
load=$(uptime | sed 's/.*load averages*: *//' | awk '{print $1}' | tr -d ,)
if awk -v l="$load" -v c="$cores" 'BEGIN { exit !(l > c / 2) }'; then
  echo "warning: load $load on $cores cores; timing-sensitive tests may fail for that reason alone" >&2
fi

fails=0
step() { # name, command...
  local name=$1
  shift
  local t0
  t0=$(date +%s)
  echo ">>> $name" >&2
  ("$@") >"$OUT/$name.log" 2>&1
  local rc=$?
  printf '%-18s %-5s %5ss\n' "$name" "$([ $rc -eq 0 ] && echo PASS || echo FAIL)" "$(($(date +%s) - t0))" | tee -a "$OUT/summary.txt"
  [ $rc -eq 0 ] || fails=$((fails + 1))
}

# The tail steps must run every omp-e2e test the objective runs; fail when the objective gained one.
parity() {
  local t missing=0
  for t in $(grep -o -E -- '--test p[0-9a-z_]+' scripts/ci-macos-objective.sh | awk '{print $2}' | sort -u); do
    grep -q -- "--test $t" scripts/local-ci.sh || {
      echo "ci-macos-objective.sh runs --test $t but the tail step of local-ci.sh does not"
      missing=1
    }
  done
  return $missing
}

if [ "$MODE" = cheap ] || [ "$MODE" = all ]; then
  step fmt cargo fmt --all -- --check
  step ci-paths bash -c 'python3 scripts/check-ci-paths.py && python3 scripts/test_check_ci_paths.py && python3 scripts/test_hosted_runners.py && python3 scripts/test_ci_scope.py && python3 scripts/test_githooks.py'
  step lintx just ci-lintx-ratchet
  step editing python3 scripts/check-editing-discipline.py
  step e2e-wiring python3 scripts/check-e2e-wiring.py
  step protobuf bash -c 'just proto-fmt-check && just proto-lint'
  step conformance python3 scripts/check-extension-conformance.py
  step parity parity
fi
if [ "$MODE" = objectives ] || [ "$MODE" = all ]; then
  step lint_macos env AFFECTED_SCOPE=full bash scripts/ci-macos-objective.sh lint_macos
  step rust env AFFECTED_SCOPE=full bash scripts/ci-macos-objective.sh rust
fi
if [ "$MODE" = tail ] || [ "$MODE" = all ]; then
  step doctests cargo test --doc --workspace --exclude omp-e2e --locked --no-fail-fast
  step py-examples python3 scripts/check-python-examples.py
  step e2e-core cargo nextest run --profile ci -p omp-e2e --locked --no-fail-fast --lib --test p1_doc_race --test p1_editor_buffer --test p2_cancel_matrix --test p3_detached_jobs --test p4_schema_isolation --test p5_prefix_stability --test p6_crash_resume
  step e2e-p7 env TERM=xterm-256color cargo nextest run --profile ci -p omp-e2e --test p7_tui --test p7_tsp --locked --no-fail-fast
  step e2e-p9-p12 cargo nextest run --profile ci -p omp-e2e --locked --no-fail-fast --test p12_daemon_approvals --test p9_continuation_grants --test p9_extension_isolation --test p9_credential_placement --test p9_delegated_route --test p9_recovery_lookup --test p9_exec_profile_routing --test p9_hot_reload_devices --test p9_session_shell_isolation
  step e2e-p8 cargo nextest run --profile ci -p omp-e2e --test p8_baselines --locked --no-fail-fast
fi
echo "FAILED STEPS: $fails (logs in $OUT)" | tee -a "$OUT/summary.txt"
exit "$fails"
