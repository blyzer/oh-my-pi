#!/usr/bin/env bash
# MEASUREMENT ONLY, not CI (ADR 0049 D3.7). Changes no CI job.
# Run on a BuildBuddy runner by: just remote measure-feature-builds [label...]
# For each feature set of the omp binary (omp-app, dev profile):
#   1. cold 'cargo build --timings --locked -p omp-app --bin omp' on a fresh CARGO_TARGET_DIR: wall time,
#      cargo's Finished line, the size of target/debug/omp in bytes, and cargo's timing summary.
#   2. one incremental rebuild after appending one line to crates/app/src/lib.rs (restored afterwards).
#   3. the distinct-package count of the feature set (cargo tree, normal+build edges, Linux host).
# Feature sets (label: cargo flags). Every set except no-default is on top of the default features:
#   default; no-default (--no-default-features); local-embedding; local-stt; local-tts; local-all
#   (local-all is local-embedding only, as in crates/app/Cargo.toml; local-stt, local-tts and Apple-only
#   local-applefm are not in it).
# With no label arguments all sets run in that order; labels select and order a subset.
# Result lines start with MEASURE, so they can be grepped out of the run log. Raw cargo logs stay on the runner.
# Commit: scripts/remote-verify.sh sends the local HEAD in OMP_REMOTE_HEAD_COMMIT and the number of
# uncommitted paths in OMP_REMOTE_HEAD_DIRTY; the env line prints them as head= and dirty=.
# The runner's own checkout HEAD is printed as runner_base= for comparison.
# Timing retention: cargo's timing HTML is deleted with each per-set target dir and is not retrievable
# otherwise, so the run log keeps (a) MEASURE-TIMING lines: the summary table and the 15 longest units, and
# (b) the cold HTML itself as gzip+base64 lines (MEASURE-TIMING-HTML), skipped above 600 KB of base64.
# Rebuild one file from a saved log:
#   grep 'MEASURE-TIMING-HTML label=LABEL ' run.log | sed 's/^.* part=[0-9]*\/[0-9]* //' | base64 -d | gunzip > timing.html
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
	"local-embedding|--features local-embedding"
	"local-stt|--features local-stt"
	"local-tts|--features local-tts"
	"local-all|--features local-all"
)
want=("$@")
if [ "$#" -eq 0 ]; then
	for entry in "${sets[@]}"; do want+=("${entry%%|*}"); done
fi
for w in "${want[@]}"; do
	known=false
	for entry in "${sets[@]}"; do [ "${entry%%|*}" = "$w" ] && known=true; done
	if ! $known; then
		echo "error: unknown feature-set label '$w'" >&2
		exit 2
	fi
done

# Print the timing summary table and the longest units of a cargo timing HTML as MEASURE-TIMING lines.
timing_summary() {
	local label=$1 phase=$2 html=$3
	if [ ! -f "$html" ]; then
		echo "MEASURE-TIMING label=$label phase=$phase no timing html at $html"
		return 0
	fi
	python3 - "$label" "$phase" "$html" <<'PY' || echo "MEASURE-TIMING label=$label phase=$phase summary parse failed"
import json, re, sys
label, phase, path = sys.argv[1:4]
text = open(path, encoding="utf-8", errors="replace").read()
for key, val in re.findall(r"<tr>\s*<td>([^<]+?):</td>\s*<td>(.*?)</td>\s*</tr>", text, re.S):
    val = re.sub(r"<br\s*/?>", "; ", val)
    val = re.sub(r"<[^>]+>", "", val).strip()
    print(f"MEASURE-TIMING label={label} phase={phase} {key.strip()}={val}")
marker = "const UNIT_DATA = "
at = text.find(marker)
if at >= 0:
    units, _ = json.JSONDecoder().raw_decode(text[at + len(marker):])
    top = sorted(units, key=lambda u: u.get("duration", 0), reverse=True)[:15]
    for rank, u in enumerate(top, 1):
        print(f"MEASURE-TIMING label={label} phase={phase} top{rank}={u.get('name')} {u.get('version')} mode={u.get('mode')} duration_s={u.get('duration')}")
PY
}

# Print the cold timing HTML as gzip+base64 lines, 3000 characters each.
timing_blob() {
	local label=$1 html=$2 b64 n total
	[ -f "$html" ] || return 0
	b64=$(gzip -9 -c "$html" | base64 -w0)
	if [ "${#b64}" -gt 600000 ]; then
		echo "MEASURE-TIMING-HTML label=$label skipped base64_bytes=${#b64}"
		return 0
	fi
	total=$(( (${#b64} + 2999) / 3000 ))
	n=0
	while [ "$n" -lt "$total" ]; do
		n=$((n + 1))
		echo "MEASURE-TIMING-HTML label=$label part=$n/$total ${b64:$(((n - 1) * 3000)):3000}"
	done
}

fail=0
head_commit=${OMP_REMOTE_HEAD_COMMIT:-$(git rev-parse HEAD)}
echo "MEASURE env head=${head_commit:0:10} dirty=${OMP_REMOTE_HEAD_DIRTY-unknown} runner_base=$(git rev-parse --short=10 HEAD) nproc=$(nproc) cargo_build_jobs=${CARGO_BUILD_JOBS-unset} $(cargo --version) $(rustc --version) avail_gb=$(disk_gb) sets=${want[*]}"
for label in "${want[@]}"; do
	flags=""
	for entry in "${sets[@]}"; do [ "${entry%%|*}" = "$label" ] && flags=${entry#*|}; done
	# shellcheck disable=SC2206
	fl=($flags)
	rm -rf "$tdir"
	t0=$(date +%s)
	rc=0
	timeout 36m cargo build --timings --locked -p omp-app --bin omp "${fl[@]}" >"$ldir/$label-cold.log" 2>&1 || rc=$?
	wall=$(( $(date +%s) - t0 ))
	finished=$(grep -a '^ *Finished' "$ldir/$label-cold.log" | tail -n 1 || true)
	# Counted after the build: cargo tree --offline needs the registry the build just populated.
	pkgs=$(cargo tree --config 'resolver.feature-unification="selected"' --locked --offline -p omp-app "${fl[@]}" -e normal,build --prefix none 2>/dev/null | sort -u | wc -l)
	echo "MEASURE label=$label phase=packages distinct_packages=$pkgs (cargo tree -e normal,build, Linux host)"
	if [ "$rc" -ne 0 ]; then
		grep -aE '^error' -A9 "$ldir/$label-cold.log" | head -n 40 || true
		echo "MEASURE label=$label phase=cold FAILED rc=$rc wall_s=$wall (124 = timeout)"
		timing_summary "$label" cold "$tdir/cargo-timings/cargo-timing.html"
		fail=1
		continue
	fi
	size=$(wc -c <"$tdir/debug/omp")
	echo "MEASURE label=$label phase=cold rc=0 wall_s=$wall binary_bytes=$size avail_gb=$(disk_gb)"
	echo "MEASURE label=$label phase=cold $finished"
	timing_summary "$label" cold "$tdir/cargo-timings/cargo-timing.html"
	timing_blob "$label" "$tdir/cargo-timings/cargo-timing.html"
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
	timing_summary "$label" incr "$tdir/cargo-timings/cargo-timing.html"
	[ "$rc2" -eq 0 ] || fail=1
done
echo "MEASURE done fail=$fail avail_gb=$(disk_gb)"
exit "$fail"
