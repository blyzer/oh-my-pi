#!/usr/bin/env bash
# Model-check the ADR 0034 elastic-slots TLA+ specs with a pinned TLC release.
#
# TLC runs the `ElasticSlots.cfg` and `ElasticSlotsBridges.cfg` configurations
# of docs/adr/0034/ElasticSlots.tla. The jar is downloaded once, verified by its
# SHA-256, and cached under target/tla. Any parse, semantic, invariant or
# property failure exits non-zero, and a run that reports no completed check
# also fails. Needs a JDK on PATH.
set -euo pipefail

TLC_VERSION=v1.8.0
TLC_SHA256=71c10e61d3ffe3b55549a9915142f5e2da106449d83119ee5418524ac719aae7

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SPEC_DIR="$ROOT/docs/adr/0034"
CACHE="${TLA_CACHE:-$ROOT/target/tla}"
JAR="$CACHE/tla2tools-$TLC_VERSION.jar"

command -v java >/dev/null 2>&1 || { echo "check-tla-models: java not found on PATH" >&2; exit 1; }
mkdir -p "$CACHE"

sha256_of() {
	python3 -c 'import hashlib, sys; print(hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest())' "$1"
}

if [ ! -f "$JAR" ] || [ "$(sha256_of "$JAR")" != "$TLC_SHA256" ]; then
	rm -f "$JAR"
	curl --fail --location --silent --show-error --max-time 300 \
		-o "$JAR.part" "https://github.com/tlaplus/tlaplus/releases/download/$TLC_VERSION/tla2tools.jar"
	mv "$JAR.part" "$JAR"
	actual=$(sha256_of "$JAR")
	if [ "$actual" != "$TLC_SHA256" ]; then
		rm -f "$JAR"
		echo "check-tla-models: tla2tools.jar sha256 $actual does not match the pin" >&2
		exit 1
	fi
fi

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
echo "check-tla-models: all configurations passed"
