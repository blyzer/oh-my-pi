#!/usr/bin/env bash
# ADR 0085 LP1: does a BuildBuddy Run API job see the caller's API key?
#
# One POST to the Run API runs `just remote-key-probe` on the pinned runner. That recipe prints only
# the key's length and an 8-character SHA-256 prefix as the runner sees it, never the value. This
# script then prints the host's own prefix so the two can be compared by eye. A runner that holds the
# key prints "present" with the same prefix; one that does not prints "ABSENT".
#
# The key is never put in argv (visible in `ps`) and never printed. curl reads its headers from a
# config on stdin. The key is read from BUILDBUDDY_API_KEY or else from the macOS Keychain service
# named by OMP_REMOTE_KEYCHAIN_SERVICE (default `buildbuddy-omp`), as scripts/remote-verify.sh does.
# The request does not pass the key in `env`: LP1 asks whether the runner has it anyway.
#
# Cost bound: the job is one `just` recipe with a 5 minute timeout. Owner authorisation
# (ADR 0085 D7 item 4, 2026-12-22): spend cap USD 5, the one runner below, LP1 and LP3 only.
#
# Usage: scripts/remote-run-api-probe.sh [COMMIT]   (default: origin/omp2 head, which must be pushed)
set -euo pipefail

api=https://app.buildbuddy.io/api/v1
repo=${OMP_REMOTE_REPO:-https://github.com/blyzer/oh-my-pi.git}
# The runner ADR 0085 D7 item 4 names: the properties scripts/remote-verify.sh fixes.
image=docker://ghcr.io/blyzer/omp-reapi@sha256:375faaa9dc58b46bf367c593fb2c4be3c5ff7b36d5230cc5b00b8c991ac588bf

if [ -z "${BUILDBUDDY_API_KEY-}" ]; then
    service=${OMP_REMOTE_KEYCHAIN_SERVICE:-buildbuddy-omp}
    if ! BUILDBUDDY_API_KEY=$(security find-generic-password -s "$service" -w 2>/dev/null); then
        echo "error: no BuildBuddy API key: set BUILDBUDDY_API_KEY or store one in the Keychain" \
            "(service $service)" >&2
        exit 2
    fi
fi

commit=${1:-$(git ls-remote origin refs/heads/omp2 | cut -f1)}
if ! [[ $commit =~ ^[0-9a-f]{40}$ ]]; then
    echo "error: could not resolve a 40-hex commit (got '$commit')" >&2
    exit 2
fi

# The host's prefix, taken from the variable so no key value enters a command line.
host_prefix=$(printf '%s' "$BUILDBUDDY_API_KEY" | shasum -a 256 | cut -c1-8)

# curl reads the key header from stdin, so it never appears in argv.
call() { # call RPC JSON_BODY
    printf 'header = "x-buildbuddy-api-key: %s"\n' "$BUILDBUDDY_API_KEY" |
        curl --silent --show-error --fail-with-body --max-time 120 --config - \
            -H 'Content-Type: application/json' -d "$2" "$api/$1"
}

body=$(python3 - "$repo" "$commit" "$image" <<'PY'
import json, sys
repo, commit, image = sys.argv[1:4]
print(json.dumps({
    "repo": repo,
    "commit_sha": commit,
    "steps": [{"run": "just remote-key-probe"}],
    "timeout": "5m",
    "wait_until": "COMPLETED",
    "platform_properties": {
        "OSFamily": "linux", "Arch": "amd64", "container-image": image,
        "EstimatedCPU": "8", "EstimatedMemory": "16GB", "EstimatedFreeDiskBytes": "60GB",
        "remote-snapshot-save-policy": "none-available", "snapshot-read-policy": "local-first",
    },
}))
PY
)

echo "lp1: submitting the Run API job for ${commit:0:10}"
response=$(call Run "$body")
invocation=$(python3 -c '
import json, sys
body = json.load(sys.stdin)
print(body.get("invocationId") or body.get("invocation_id") or "")
' <<<"$response" 2>/dev/null || true)
if [ -z "$invocation" ]; then
    # Never echo the response: it is the server's text, not ours, but print only its field names.
    echo "error: no invocationId in the Run response (fields: $(python3 -c 'import json,sys; print(sorted(json.load(sys.stdin)))' <<<"$response" 2>/dev/null))" >&2
    exit 1
fi
echo "lp1: invocation $invocation  (https://app.buildbuddy.io/invocation/$invocation)"

log=$(call GetLog "$(python3 -c 'import json,sys; print(json.dumps({"selector":{"invocationId":sys.argv[1]}}))' "$invocation")")
runner_line=$(python3 -c '
import json, sys
body = json.load(sys.stdin)
log = body.get("log") or {}
text = log.get("contents") or log.get("content") or ""
print("\n".join(l for l in str(text).splitlines() if l.lstrip().startswith("lp1:")))
' <<<"$log" 2>/dev/null || true)

echo "lp1: host sha256 prefix $host_prefix"
if [ -z "$runner_line" ]; then
    echo "lp1: no 'lp1:' line in the runner log; read it at the invocation URL above" >&2
    exit 1
fi
printf '%s\n' "$runner_line"
