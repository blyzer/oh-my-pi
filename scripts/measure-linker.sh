#!/usr/bin/env bash
# MEASUREMENT ONLY, not CI. Linker shim for scripts/measure-test-build.sh: runs cc with the same arguments,
# then appends "<millis> <exit code> <output path>" to $OMP_MEASURE_LINK_LOG.
out=""
prev=""
rsp=""
for a in "$@"; do
	if [ "$prev" = "-o" ]; then out=$a; fi
	case $a in @*) rsp=${a#@} ;; esac
	prev=$a
done
if [ -z "$out" ] && [ -n "$rsp" ] && [ -r "$rsp" ]; then
	out=$(awk 'p { gsub(/^"|"$/, ""); print; exit } /^"?-o"?$/ { p = 1 }' "$rsp")
fi
start=$(date +%s%N)
rc=0
cc "$@" || rc=$?
end=$(date +%s%N)
printf '%s %s %s\n' $(( (end - start) / 1000000 )) "$rc" "${out:-unknown}" >>"${OMP_MEASURE_LINK_LOG:-/dev/null}"
exit "$rc"
