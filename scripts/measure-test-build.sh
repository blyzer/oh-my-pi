#!/usr/bin/env bash
# MEASUREMENT ONLY, not CI: changes no CI behaviour. Evidence for docs/research/ci-build-size-triage.md, "Measured".
# Run on a BuildBuddy runner by: just remote measure-test-build <label> <focus> <pkg>...
#   1. cold nextest --no-run --timings of the packages on a fresh target dir. Every link goes through
#      scripts/measure-linker.sh, so link time is measured per binary (--timings alone cannot split it).
#   2. one run of the focus crate's tests, reusing the artifacts of step 1.
# Result lines start with MEASURE, so they can be grepped out of the run log.
set -euo pipefail
label=$1
focus=$2
shift 2
pkgs=("$@")
root=$PWD
tdir=$HOME/.cache/omp-target-measure-$label
ldir=$HOME/.cache/omp-measure-$label
prior_kb=$(du -sk $HOME/.cache/omp-target 2>/dev/null | cut -f1 || true)
rm -rf $HOME/.cache/omp-target $tdir $ldir
mkdir -p $ldir
export CARGO_TARGET_DIR=$tdir
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=$root/scripts/measure-linker.sh
export OMP_MEASURE_LINK_LOG=$ldir/links1.log
: > $OMP_MEASURE_LINK_LOG
pf=()
for p in "${pkgs[@]}"; do pf+=(-p "$p"); done
help=$(cargo nextest run --help 2>&1 || true)
if grep -q -- --timings <<<"$help"; then
	build=(cargo nextest run --no-run --timings --locked)
else
	build=(cargo test --no-run --timings --locked)
fi
t0=$(date +%s)
elapsed() { echo $(( $(date +%s) - t0 )); }
disk_gb() { df -k --output=avail $HOME | awk 'NR == 2 { print int($1 / 1048576) }'; }
link_s() { awk '{ s += $1 } END { printf "%.0f", s / 1000 }' "$1"; }
progress=
start_progress() {
	(
		while sleep 180; do
			echo "MEASURE progress t=$(elapsed)s compiling=$(grep -c ' Compiling ' "$1" || true) links=$(wc -l < "$2" || true) link_s=$(link_s "$2") avail_gb=$(disk_gb)"
		done
	) &
	progress=$!
}
stop_progress() { kill "$progress" 2>/dev/null || true; wait "$progress" 2>/dev/null || true; }
trap 'kill "$progress" 2>/dev/null || true' EXIT

echo "MEASURE label=$label commit=$(git rev-parse --short HEAD) focus=$focus pkgs=${pkgs[*]} build=${build[*]}"
echo "MEASURE env nproc=$(nproc) cargo_build_jobs=${CARGO_BUILD_JOBS-unset} loadavg=$(cut -d' ' -f1-3 /proc/loadavg)"
echo "MEASURE cache prior_omp_target_kb=${prior_kb:-none} removed_before_build=yes registry_kb=$(du -sk $HOME/.cargo/registry 2>/dev/null | cut -f1 || true) avail_gb=$(disk_gb)"

start_progress "$ldir/build1.log" "$ldir/links1.log"
t1=$(date +%s)
rc=0
timeout 46m "${build[@]}" "${pf[@]}" >"$ldir/build1.log" 2>&1 || rc=$?
wall1=$(( $(date +%s) - t1 ))
stop_progress
tail -n 3 "$ldir/build1.log"
echo "MEASURE phase=cold rc=$rc wall_s=$wall1 compiling=$(grep -c ' Compiling ' "$ldir/build1.log" || true) target_kb=$(du -sk "$tdir" | cut -f1) links=$(wc -l < "$ldir/links1.log") link_s=$(link_s "$ldir/links1.log")"
if [ "$rc" -ne 0 ]; then
	grep -aE '^error' -A9 "$ldir/build1.log" | head -n 40 || true
	echo "MEASURE phase=cold FAILED rc=$rc (124 = timeout)"
	exit "$rc"
fi

summarize() {
	local phase=$1 wall=$2 links=$3
	shift 3
	local lp=()
	for p in "$@"; do lp+=(-p "$p"); done
	OMP_MEASURE_LINK_LOG=/dev/null cargo nextest list --message-format json "${lp[@]}" >"$ldir/list-$phase.json" 2>"$ldir/list-$phase.err" || echo "MEASURE phase=$phase nextest-list-failed: $(tail -n 3 "$ldir/list-$phase.err")"
	python3 "$root/scripts/measure-summarize.py" "$phase" "$wall" "$links" "$ldir/list-$phase.json" "$tdir/cargo-timings/cargo-timing.html" "$focus"
}
summarize cold "$wall1" "$ldir/links1.log" "${pkgs[@]}"

if [ "$(elapsed)" -lt 2940 ]; then
	t3=$(date +%s)
	rc3=0
	NEXTEST_HIDE_PROGRESS_BAR=1 timeout 10m cargo nextest run -p "$focus" --locked --no-fail-fast --status-level all --final-status-level all >"$ldir/test.log" 2>&1 || rc3=$?
	echo "MEASURE phase=tests focus=$focus rc=$rc3 wall_s=$(( $(date +%s) - t3 )) $(grep -a 'Summary' "$ldir/test.log" | tail -n 1)"
	grep -aE '^ +(FAIL|SIGABRT|SIGSEGV|TIMEOUT|LEAK) ' "$ldir/test.log" | sort -u | head -n 10 || true
else
	echo "MEASURE phase=tests SKIPPED elapsed_s=$(elapsed)"
fi
echo "MEASURE done total_s=$(elapsed)"
