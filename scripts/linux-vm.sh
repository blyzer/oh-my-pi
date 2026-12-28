#!/usr/bin/env bash
# Run one crate's tests on a real Linux kernel on this Mac, in a VM of Apple's `container` tool.
#
#   scripts/linux-vm.sh <crate> [nextest filter]
#
# The filter is a nextest expression when it contains `(`, else a part of a test name.
#
# The tests run as an ordinary user without capabilities. A live sandbox test that would skip fails
# instead (OMP_REQUIRE_LIVE_BUBBLEWRAP, OMP_REQUIRE_LIVE_LANDLOCK, OMP_REQUIRE_LIVE_RELAY).
#
# The VM sees a read-only directory that holds one archive of the files git knows or would add, so
# no ignored file, home directory, key or SSH agent reaches it, and nothing it does changes the
# checkout. The archive has no .git: a test that needs this repository's history fails there. The
# toolchain, the Cargo home and the target directory live in the volume `omp-linux-vm-cache`;
# `container volume rm omp-linux-vm-cache` drops them.
#
# One run at a time per user of this Mac: a second run waits for the lock, then gives up with 75.
#
# Settings: OMP_LINUX_VM_CPUS (6), OMP_LINUX_VM_MEMORY_GB (10, at most 10), OMP_LINUX_VM_LOCK_WAIT
# (seconds, 540), OMP_LINUX_VM_NEXTEST_ARGS (more `cargo nextest run` words, such as
# `--features x` or `--no-capture`). PROPTEST_RNG_SEED, PROPTEST_CASES and RUST_BACKTRACE pass
# through; no other variable does.
set -euo pipefail

name=omp-linux-vm
nextest_version=0.9.146
stamp() { echo "[linux-vm $(date +%T)] $*"; }
die() {
	echo "error: linux-vm: $1" >&2
	exit "${2:-1}"
}

# ── In the VM, as root ──────────────────────────────────────────────────────
if [ "${1-}" = --guest-root ]; then
	shift
	# The volume is mounted over the image's directory and starts out as root's.
	mkdir -p /cache/home /cache/src
	chown omp:omp /cache /cache/home /cache/src
	# The bounding set stays: a login user has it too, and Bubblewrap here is not setuid.
	exec setpriv --reuid omp --regid omp --init-groups --inh-caps=-all \
		env HOME=/cache/home USER=omp LOGNAME=omp bash /stage/linux-vm.sh --guest-user "$@"
fi

# ── In the VM, as the ordinary user ─────────────────────────────────────────
if [ "${1-}" = --guest-user ]; then
	crate=$2
	filter=${3-}
	[ "$(id -u)" -ne 0 ] || die "the tests would run as root"
	cd /cache/src
	# By content and without times: a file that changed gets the time of this copy and one that did
	# not keeps its own, so Cargo rebuilds the right crates even when another worktree ran last.
	unpacked=$(mktemp -d)
	tar -xf /stage/src.tar -C "$unpacked"
	rsync -rlp --checksum --delete --exclude=/vendor "$unpacked/" ./
	rm -rf "$unpacked"
	export CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup" CARGO_TARGET_DIR=/cache/target
	# gemm assembles half-precision instructions, which this target does not enable by itself and
	# every Apple CPU has. lld, the default on x86-64, finds the static Python's libraries in any
	# order; GNU ld does not.
	export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C target-feature=+fp16 -C link-arg=-fuse-ld=lld"
	# The compiler of a large test crate needs gigabytes: more jobs side by side get it killed.
	export CARGO_BUILD_JOBS="$OMP_LINUX_VM_JOBS"
	export PATH="$CARGO_HOME/bin:$HOME/.local/bin:$PATH"
	if [ ! -x "$CARGO_HOME/bin/rustup" ]; then
		stamp "installing rustup"
		curl --proto '=https' -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
	fi
	# rust-toolchain.toml pins the toolchain; another one makes the whole target dead weight.
	if ! cmp -s rust-toolchain.toml /cache/rust-toolchain.stamp; then
		stamp "installing the pinned toolchain"
		rm -rf /cache/target
		rustup show active-toolchain >/dev/null 2>&1 || rustup toolchain install
		cp rust-toolchain.toml /cache/rust-toolchain.stamp
	fi
	if ! cargo nextest --version 2>/dev/null | grep -qF "$nextest_version"; then
		stamp "installing nextest $nextest_version"
		curl -LsSf "https://get.nexte.st/$nextest_version/linux-arm" | tar -xzf - -C "$CARGO_HOME/bin"
	fi
	# .cargo/config.toml points PyO3 at vendor/python.
	mkdir -p /cache/vendor
	[ -L vendor ] || ln -s /cache/vendor vendor
	if [ ! -f vendor/python/pyo3-config.txt ]; then
		stamp "fetching Python"
		command -v uv >/dev/null || curl -LsSf https://astral.sh/uv/install.sh | sh
		crates/py/scripts/fetch-python.sh
	fi
	stamp "kernel $(uname -r) $(uname -m), $(bwrap --version), user $(id -un), $(df -h --output=avail /cache | tail -1 | tr -d ' ') free in the cache"
	args=(-p "$crate" --locked --no-fail-fast --status-level all --final-status-level fail)
	case $filter in
	'') ;;
	*'('*) args+=(-E "$filter") ;;
	*) args+=("$filter") ;;
	esac
	# shellcheck disable=SC2206 # words on purpose
	args+=(${OMP_LINUX_VM_NEXTEST_ARGS-})
	export NEXTEST_HIDE_PROGRESS_BAR=1 OMP_REQUIRE_LIVE_BUBBLEWRAP=1 OMP_REQUIRE_LIVE_LANDLOCK=1 \
		OMP_REQUIRE_LIVE_RELAY=1
	exec cargo nextest run "${args[@]}"
fi

# ── On the Mac ──────────────────────────────────────────────────────────────
# Bash reads a whole group before it runs it, so an edit of this file cannot change a started run.
{
[ $# -ge 1 ] && [ $# -le 2 ] && [ -n "$1" ] || die "usage: scripts/linux-vm.sh <crate> [nextest filter]" 2
crate=$1
filter=${2-}
[ "$(uname -s)" = Darwin ] || die "this needs macOS; on Linux run: cargo nextest run -p $crate"
command -v container >/dev/null ||
	die "Apple's \`container\` is not installed (https://github.com/apple/container); use: just remote remote-plain-test $crate"
container system status >/dev/null 2>&1 || die "the container service is down; run: container system start"

cpus=${OMP_LINUX_VM_CPUS:-6}
memory=${OMP_LINUX_VM_MEMORY_GB:-10}
case "$cpus$memory" in *[!0-9]*) die "OMP_LINUX_VM_CPUS and OMP_LINUX_VM_MEMORY_GB take whole numbers" 2 ;; esac
[ "$memory" -le 10 ] || die "OMP_LINUX_VM_MEMORY_GB is at most 10: this Mac needs the rest" 2

state="$HOME/Library/Caches/omp-linux-vm"
lock="$state/lock"
if [ -z "${OMP_LINUX_VM_LOCKED-}" ]; then
	mkdir -p "$state"
	wait=${OMP_LINUX_VM_LOCK_WAIT:-540}
	lockf -k -s -t 0 "$lock" true ||
		stamp "waiting up to ${wait}s for: $(cat "$state/holder" 2>/dev/null || echo 'another run')"
	status=0
	OMP_LINUX_VM_LOCKED=1 lockf -k -s -t "$wait" "$lock" "$0" "$@" || status=$?
	[ "$status" -ne 75 ] || die "still busy after ${wait}s with: $(cat "$state/holder" 2>/dev/null || echo 'another run'); nothing ran" 75
	exit "$status"
fi
echo "$crate ${filter:+($filter) }from $PWD, pid $$, since $(date +%T)" >"$state/holder"

cd "$(dirname "$0")/.."
stage=$(mktemp -d "${TMPDIR:-/tmp}/omp-linux-vm.XXXXXX")
started_builder=
client=
# shellcheck disable=SC2329 # the traps call it
cleanup() {
	trap - EXIT INT TERM HUP
	[ -z "$client" ] || container delete --force "$name" >/dev/null 2>&1 || true
	[ -z "$started_builder" ] || container builder stop >/dev/null 2>&1 || true
	rm -rf "$stage" "$state/holder"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP
# A run that was killed outright leaves its VM behind; the lock says nobody uses it.
container delete --force "$name" >/dev/null 2>&1 || true

mkdir "$stage/image" "$stage/mount"
cat >"$stage/image/Dockerfile" <<'EOF'
FROM docker.io/library/ubuntu:24.04@sha256:541f4bc68ba6724c7bbf055e3f8e9fd1be134f690a5521a22e7904249ed82f09
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        bubblewrap build-essential ca-certificates cmake curl git iproute2 lld ninja-build \
        openssh-client pkg-config procps python3 rsync zstd \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --no-create-home --home-dir /cache/home --shell /bin/bash omp
EOF
image="$name:$(shasum -a 256 "$stage/image/Dockerfile" | cut -c1-12)"
if ! container image inspect "$image" >/dev/null 2>&1; then
	stamp "building the image $image"
	container list | awk '$1 == "buildkit" {found = 1} END {exit !found}' || started_builder=1
	container build --progress plain -t "$image" "$stage/image" >"$stage/build.log" 2>&1 || {
		tail -40 "$stage/build.log" >&2
		die "the image did not build"
	}
	[ -z "$started_builder" ] || container builder stop >/dev/null 2>&1 || true
	started_builder=
fi
container volume inspect "$name-cache" >/dev/null 2>&1 || container volume create -s 80G "$name-cache" >/dev/null

# Tracked files plus new ones that are not ignored; a tracked file may be deleted in the worktree.
git ls-files -coz --exclude-standard |
	perl -0 -ne 'chomp; print "$_\0" if -l $_ || -e $_' |
	COPYFILE_DISABLE=1 tar --no-xattrs --null -T - -cf "$stage/mount/src.tar"
cp scripts/linux-vm.sh "$stage/mount/linux-vm.sh"

pass=(-e "OMP_LINUX_VM_JOBS=$((memory / 3 > 0 ? memory / 3 : 1))")
for variable in PROPTEST_RNG_SEED PROPTEST_CASES RUST_BACKTRACE OMP_LINUX_VM_NEXTEST_ARGS; do
	[ -z "${!variable-}" ] || pass+=(-e "$variable=${!variable}")
done
stamp "starting: $cpus CPUs, $memory GB, $crate ${filter:+($filter)}"
# The runtime masks parts of /proc by default, and the kernel then refuses a fresh /proc in
# Bubblewrap's user namespace. The VM holds nothing to protect from its own root.
container run --name "$name" --rm --init --progress none --cpus "$cpus" --memory "${memory}G" \
	--masked-path NONE --read-only-path NONE --ulimit nofile=16384:16384 \
	--mount "type=bind,source=$stage/mount,target=/stage,readonly" \
	--volume "$name-cache:/cache" ${pass[@]+"${pass[@]}"} \
	"$image" bash /stage/linux-vm.sh --guest-root "$crate" "$filter" </dev/null &
client=$!
status=0
wait "$client" || status=$?
stamp "exit $status after ${SECONDS}s"
exit "$status"
}
