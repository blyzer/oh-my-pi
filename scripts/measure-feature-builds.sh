#!/usr/bin/env bash
# MEASUREMENT ONLY, not CI (ADR 0049 D3.7). Changes no CI job.
# Run on a BuildBuddy runner by: just remote measure-feature-builds
# For each feature set of the `omp` binary (omp-app, dev profile):
#   1. cold `cargo build --timings --locked -p omp-app --bin omp` on a fresh CARGO_TARGET_DIR: wall time,
#      the cargo timing report path, cargo's Finished line, and the size of target/debug/omp in bytes.
#   2. one incremental rebuild after appending one line to crates/app/src/lib.rs (restored afterwards).
# Feature sets: default; --no-default-features; --features local-all (on top of the default features).
# Result lines start with MEASURE, so they can be grepped out of the run log. Raw cargo logs stay on the runner.
set -uo pipefail
root=$PWD
tdir=$HOME/.cache/omp-target-feature-build
ldir=$HOME/.cache/omp-feature-build-logs
mkdir -p "$ldir"
export CARGO_TARGET_DIR=$tdir
disk_gb() { df -k --output=avail "$HOME" | awk 'NR == 2 { print int($1 / 1048576) }'; }
sets=(
	"default|"
	"no-default|--no-default-features"
	"local-all|--features local-all"
)
fail=0
echo "MEASURE env commit=$(git rev-parse --short HEAD) nproc=$(nproc) cargo_build_jobs=${CARGO_BUILD_JOBS-unset} $(cargo --version) $(rustc --version) avail_gb=$(disk_gb)"
for entry in "${sets[@]}"; do
	label=${entry%%|*}
	flags=${entry#*|}
	# shellcheck disable=SC2206
	fl=($flags)
	rm -rf "$tdir"
	t0=$(date +%s)
	rc=0
	timeout 36m cargo build --timings --locked -p omp-app --bin omp "${fl[@]}" >"$ldir/$label-cold.log" 2>&1 || rc=$?
	wall=$(( $(date +%s) - t0 ))
	finished=$(grep -a '^ *Finished' "$ldir/$label-cold.log" | tail -n 1 || true)
	if [ "$rc" -ne 0 ]; then
		grep -aE '^error' -A9 "$ldir/$label-cold.log" | head -n 40 || true
		echo "MEASURE label=$label phase=cold FAILED rc=$rc wall_s=$wall (124 = timeout)"
		fail=1
		continue
	fi
	size=$(wc -c <"$tdir/debug/omp")
	echo "MEASURE label=$label phase=cold rc=0 wall_s=$wall binary_bytes=$size report=$tdir/cargo-timings/cargo-timing.html avail_gb=$(disk_gb)"
	echo "MEASURE label=$label phase=cold $finished"
	cp "$root/crates/app/src/lib.rs" "$ldir/lib.rs.orig"
	printf '\n// feature-build timing probe: incremental edit, removed after the run\n' >>"$root/crates/app/src/lib.rs"
	t1=$(date +%s)
	rc2=0
	timeout 15m cargo build --timings --locked -p omp-app --bin omp "${fl[@]}" >"$ldir/$label-incr.log" 2>&1 || rc2=$?
	wall2=$(( $(date +%s) - t1 ))
	cp "$ldir/lib.rs.orig" "$root/crates/app/src/lib.rs"
	dirty=$(grep -a -c ' Compiling ' "$ldir/$label-incr.log" || true)
	ifinished=$(grep -a '^ *Finished' "$ldir/$label-incr.log" | tail -n 1 || true)
	echo "MEASURE label=$label phase=incr rc=$rc2 wall_s=$wall2 compiling=$dirty $ifinished"
	[ "$rc2" -eq 0 ] || fail=1
done
echo "MEASURE done fail=$fail avail_gb=$(disk_gb)"
exit "$fail"
