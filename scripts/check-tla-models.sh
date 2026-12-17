#!/usr/bin/env bash
# Model-check the ADR 0034 elastic-slots TLA+ specs with TLC built from a pinned
# upstream commit.
#
# TLC runs the `ElasticSlots.cfg`, `ElasticSlotsBridges.cfg`, `ElasticSlotsGeometry.cfg`,
# `ElasticSlotsLive.cfg` and `ElasticSlotsLiveResize.cfg` configurations of
# docs/adr/0034/ElasticSlots.tla. The last two check the live-surface layer (add, settle,
# replay; ADR 0034 "Live TSP surfaces"); the first three set MaxSurfaceEpochs = 0, which
# switches that layer off. The jar is built once from the pinned
# tlaplus/tlaplus commit and cached under target/tla. Any fetch, build, parse,
# semantic, invariant or property failure exits non-zero, and a run that reports
# no completed check also fails. Needs a JDK, git and Apache Ant on PATH (all
# preinstalled on ubuntu-24.04 runners).
#
# Why the jar is built instead of downloaded: no upstream release artefact is
# immutable. The specs need TLC 1.8 (v1.7.4, the last final release, cannot
# parse their Unicode operators), and the v1.8.0 release is a rolling
# pre-release whose tla2tools.jar upstream deletes and re-uploads on every
# master push, so any hash pinned on it rots within days (tlaplus/tlaplus#1380).
# Maven Central carries no tla2tools; the Sonatype snapshot repository keeps
# only the latest build. A git commit is content-addressed, so fetching it by
# full sha and checking `rev-parse HEAD` is the pin.
#
# The built jar is deliberately not hash-pinned: two builds of the same commit
# differ in bytes. Measured: they differ only in the MANIFEST.MF Build-TimeStamp,
# every other entry is identical. To move the pin, set
# TLC_COMMIT to the full 40-char sha of a tlaplus/tlaplus master commit whose
# jar passes both configurations. The jar is built with upstream's customBuild.xml
# targets `compile compile-test dist` (what its CI runs before packaging); the
# `info` target is skipped because its jgit step needs full history, and the
# git manifest properties are passed explicitly instead.
set -euo pipefail

TLC_COMMIT=ee917f66ce5cd75fe18845f5fdd9aa0dbdf41e9c
TLC_REPO=https://github.com/tlaplus/tlaplus.git

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SPEC_DIR="$ROOT/docs/adr/0034"
CACHE="${TLA_CACHE:-$ROOT/target/tla}"
JAR="$CACHE/tla2tools-$TLC_COMMIT.jar"
SRC="$CACHE/tlaplus-src"

fail() {
	echo "check-tla-models: $*" >&2
	exit 1
}

for tool in java git; do
	command -v "$tool" >/dev/null 2>&1 || fail "$tool not found on PATH"
done
mkdir -p "$CACHE"

build_tlc() {
	command -v ant >/dev/null 2>&1 || fail "ant not found on PATH (needed to build TLC $TLC_COMMIT)"
	local log="$CACHE/tla-build.log" built="$SRC/tlatools/org.lamport.tlatools/dist/tla2tools.jar"
	rm -rf "$SRC" "$JAR.part"
	mkdir -p "$SRC"
	echo "== fetching tlaplus/tlaplus@$TLC_COMMIT"
	git -C "$SRC" init --quiet
	GIT_TERMINAL_PROMPT=0 git -C "$SRC" fetch --quiet --depth 1 "$TLC_REPO" "$TLC_COMMIT" ||
		fail "could not fetch $TLC_COMMIT from $TLC_REPO"
	git -C "$SRC" -c advice.detachedHead=false checkout --quiet --detach FETCH_HEAD
	[ "$(git -C "$SRC" rev-parse HEAD)" = "$TLC_COMMIT" ] || fail "fetched commit is not $TLC_COMMIT"
	echo "== building tla2tools.jar (ant compile compile-test dist)"
	if ! (cd "$SRC/tlatools/org.lamport.tlatools" && ant -f customBuild.xml \
		-Dgit.branch=pinned -Dgit.tag=pinned -Dgit.revision="$TLC_COMMIT" \
		-Dgit.shortRevision="${TLC_COMMIT:0:7}" -Dgit.commitsCount=0 \
		compile compile-test dist) >"$log" 2>&1; then
		tail -n 60 "$log" >&2
		fail "ant build of $TLC_COMMIT failed; full log: $log"
	fi
	[ -s "$built" ] || fail "ant build of $TLC_COMMIT produced no tla2tools.jar; full log: $log"
	cp "$built" "$JAR.part"
	mv "$JAR.part" "$JAR"
	rm -rf "$SRC"
}

[ -s "$JAR" ] || build_tlc

run_cfg() {
	local cfg=$1 name=$2 log="$CACHE/$2.log"
	echo "== TLC $cfg"
	(cd "$SPEC_DIR" && java -XX:+UseParallelGC -cp "$JAR" tlc2.TLC \
		-workers auto -metadir "$CACHE/states-$name" -config "$cfg" ElasticSlots.tla) 2>&1 | tee "$log"
	if ! grep -q 'Model checking completed. No error has been found.' "$log"; then
		echo "check-tla-models: $cfg did not report a clean model check" >&2
		exit 1
	fi
}

run_cfg ElasticSlots.cfg main
run_cfg ElasticSlotsBridges.cfg bridges
run_cfg ElasticSlotsGeometry.cfg geometry
run_cfg ElasticSlotsLive.cfg live
run_cfg ElasticSlotsLiveResize.cfg liveresize
echo "check-tla-models: all configurations passed"
