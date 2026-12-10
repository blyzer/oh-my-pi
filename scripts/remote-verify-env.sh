#!/usr/bin/env bash
# remote-verify-env.sh <just recipe> [args...]
# Prints the `--env=OMP_REMOTE_JUST_ARGS=...` argument that scripts/remote-verify.sh hands to `bb remote`.
#
# `bb remote` cuts an --env value at its first comma (checked 2026-12-10: `--env=P=a,b,c` reached the
# runner as P=a), so `just remote check-pkg-features omp-ai local-stt,local-tts` ran with local-stt only
# and no error. Escape `%` and `,` as `%25` and `%2C`; scripts/remote-verify-runner.sh undoes it.
# Arguments without a comma or a `%` pass through byte for byte.
set -euo pipefail
printf '%s\n' "--env=OMP_REMOTE_JUST_ARGS=$(printf '%s' "$*" | sed -e 's/%/%25/g' -e 's/,/%2C/g')"
