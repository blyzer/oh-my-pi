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
# checkout. The archive has no .git: a test that needs this repository's history fails there.
#
# The network is there for the build only: before the tests start it is cut, down to loopback.
#
# The toolchain, nextest and the static Python are in the image, owned by root, and the build of the
# image checks each download against a SHA-256 below (rustup checks the toolchain against the
# manifest that it fetches). The volume `omp-linux-vm-cache` holds what Cargo downloads and builds, which
# the tests can write; `container volume rm omp-linux-vm-cache` drops it.
#
# One run at a time per user of this Mac: a second run waits for the lock, then gives up with 75.
#
# Settings: OMP_LINUX_VM_CPUS (6), OMP_LINUX_VM_MEMORY_GB (10, at most 10), OMP_LINUX_VM_LOCK_WAIT
# (seconds, 540), OMP_LINUX_VM_NEXTEST_ARGS (more `cargo nextest run` words, such as
# `--features x` or `--no-capture`). PROPTEST_RNG_SEED, PROPTEST_CASES and RUST_BACKTRACE pass
# through; no other variable does.
set -euo pipefail

name=omp-linux-vm
stamp() { echo "[linux-vm $(date +%T)] $*"; }
die() {
	echo "error: linux-vm: $1" >&2
	exit "${2:-1}"
}

# ── In the VM, as root ──────────────────────────────────────────────────────
if [ "${1-}" = --guest-root ]; then
	shift
	mkdir -p /cache/home/.cargo /cache/src
	chown -h omp:omp /cache /cache/home /cache/home/.cargo /cache/src
	# Without CAP_NET_ADMIN, which this root needs below. The rest of the bounding set stays: a login
	# user has it too, and Bubblewrap here is not setuid.
	# Of the home directory, which it can write, only Cargo's downloads stay from one phase to the
	# next: Cargo prefers a program or a configuration there to the image's.
	as_user() {
		find /cache/home -mindepth 1 -maxdepth 1 ! -name .cargo -exec rm -rf {} +
		find /cache/home/.cargo -mindepth 1 -maxdepth 1 ! -name registry ! -name git -exec rm -rf {} +
		setpriv --reuid omp --regid omp --init-groups --inh-caps=-all --bounding-set=-net_admin \
			env HOME=/cache/home USER=omp LOGNAME=omp bash /stage/linux-vm.sh "$@"
	}
	as_user --guest-build "$@"
	for link in /sys/class/net/*; do
		[ "${link##*/}" = lo ] || ip link set "${link##*/}" down
	done
	[ -z "$(ip route show table main; ip -6 route show table main)" ] || die "the VM still has a network"
	as_user --guest-test "$@"
	exit
fi

# ── In the VM, as the ordinary user ─────────────────────────────────────────
if [ "${1-}" = --guest-build ] || [ "${1-}" = --guest-test ]; then
	phase=$1
	crate=$2
	filter=${3-}
	[ "$(id -u)" -ne 0 ] || die "the tests would run as root"
	cd /cache/src
	export CARGO_HOME="$HOME/.cargo" RUSTUP_HOME=/opt/rustup CARGO_TARGET_DIR=/cache/target
	export PATH="/opt/cargo/bin:$PATH"
	# gemm assembles half-precision instructions, which this target does not enable by itself and
	# every Apple CPU has. lld, the default on x86-64, finds the static Python's libraries in any
	# order; GNU ld does not.
	export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C target-feature=+fp16 -C link-arg=-fuse-ld=lld"
	# The compiler of a large test crate needs gigabytes: more jobs side by side get it killed.
	export CARGO_BUILD_JOBS="$OMP_LINUX_VM_JOBS" NEXTEST_HIDE_PROGRESS_BAR=1
	# shellcheck disable=SC2206 # words on purpose
	args=(-p "$crate" --locked ${OMP_LINUX_VM_NEXTEST_ARGS-})
	if [ "$phase" = --guest-build ]; then
		# By content and without times: a file that changed gets the time of this copy and one that
		# did not keeps its own, so Cargo rebuilds the right crates even when another worktree ran
		# last.
		unpacked=$(mktemp -d)
		tar -xf /stage/src.tar -C "$unpacked"
		rsync -rlp --checksum --delete --exclude=/vendor "$unpacked/" ./
		rm -rf "$unpacked"
		ln -sfn /opt/vendor vendor # .cargo/config.toml points PyO3 at vendor/python
		# Another toolchain makes the whole target dead weight.
		if ! cmp -s rust-toolchain.toml /cache/rust-toolchain.stamp; then
			rm -rf /cache/target
			cp rust-toolchain.toml /cache/rust-toolchain.stamp
		fi
		stamp "kernel $(uname -r) $(uname -m), $(bwrap --version), user $(id -un), $(df -h --output=avail /cache | tail -1 | tr -d ' ') free in the cache"
		exec cargo nextest run --no-run "${args[@]}"
	fi
	args+=(--offline --no-fail-fast --status-level all --final-status-level fail)
	case $filter in
	'') ;;
	*'('*) args+=(-E "$filter") ;;
	*) args+=("$filter") ;;
	esac
	stamp "built; the tests run without a network"
	export OMP_REQUIRE_LIVE_BUBBLEWRAP=1 OMP_REQUIRE_LIVE_LANDLOCK=1 OMP_REQUIRE_LIVE_RELAY=1
	exec cargo nextest run "${args[@]}"
fi

# ── On the Mac ──────────────────────────────────────────────────────────────
# Bash reads a whole group before it runs it, so an edit of this file cannot change a started run.
{
locked=
if [ "${1-}" = --locked ]; then # this script calls itself so, under the lock
	locked=1
	shift
fi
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
wait=${OMP_LINUX_VM_LOCK_WAIT:-540}
if [ -z "$locked" ]; then
	mkdir -p "$state"
	lockf -k -s -t 0 "$lock" true ||
		stamp "waiting up to ${wait}s for: $(cat "$state/holder" 2>/dev/null || echo 'another run')"
	status=0
	lockf -k -s -t "$wait" "$lock" "$0" --locked "$@" || status=$?
	[ "$status" -ne 75 ] || die "still busy after ${wait}s with: $(cat "$state/holder" 2>/dev/null || echo 'another run'); nothing ran" 75
	exit "$status"
fi
! lockf -k -s -t 0 "$lock" true || die "--locked is for this script itself: nobody holds the lock" 2
echo "$crate ${filter:+($filter) }from $PWD, pid $$, since $(date +%T)" >"$state/holder"

cd "$(dirname "$0")/.."
stage=$(mktemp -d "${TMPDIR:-/tmp}/omp-linux-vm.XXXXXX")
started_builder=
client=
vm="$name-$$-$(date +%s)"
# shellcheck disable=SC2329 # the traps call it
cleanup() {
	trap - EXIT INT TERM HUP
	[ -z "$client" ] || container delete --force "$vm" >/dev/null 2>&1 || true
	[ -z "$started_builder" ] || container builder stop >/dev/null 2>&1 || true
	rm -rf "$stage" "$state/holder"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP
# A run that was killed outright leaves its VM, which goes away when its tests end. It may not be
# this run's to delete, and two VMs cannot share the cache.
while other=$(container list --all --quiet | grep -m1 "^$name"); do
	[ "$SECONDS" -lt "$wait" ] ||
		die "the VM $other of an earlier run is still there; if nobody uses it: container delete --force $other" 75
	sleep 2
done

mkdir "$stage/image" "$stage/mount"
# Tracked files plus new ones that are not ignored; a tracked file may be deleted in the worktree.
# git names a nested repository by its directory alone: without recursion nothing in it is packed.
git ls-files -coz --exclude-standard |
	perl -0 -ne 'chomp; print "$_\0" if -l $_ || -e $_' |
	COPYFILE_DISABLE=1 tar --no-xattrs --no-recursion --null -T - -cf "$stage/mount/src.tar"
# Flat, because the builder of `container` 1.4.1 loses the files of nested directories.
unpack() { tar -xf "$stage/mount/src.tar" -C "$stage/image" --strip-components "$@"; }
unpack 0 rust-toolchain.toml
unpack 2 crates/py/requirements.txt
unpack 3 crates/py/scripts/fetch-python.sh crates/py/scripts/pack-pymodules.py
cat >"$stage/image/Dockerfile" <<'EOF'
FROM docker.io/library/ubuntu:24.04@sha256:541f4bc68ba6724c7bbf055e3f8e9fd1be134f690a5521a22e7904249ed82f09
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        bubblewrap build-essential ca-certificates cmake curl git iproute2 lld ninja-build \
        openssh-client pkg-config procps python3 rsync zstd \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --no-create-home --home-dir /cache/home --shell /bin/bash omp
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:/usr/sbin:/usr/bin:/sbin:/bin
WORKDIR /tmp/build
RUN fetch() { curl --proto '=https' -sSfL -o "$2" "$3" && echo "$1  $2" | sha256sum -c -; } \
    && fetch 62688ed6e38d7331725d3d7d6029811188350be85d74f07f6edf22929a8a9125 rustup-init \
        https://static.rust-lang.org/rustup/archive/1.29.4/aarch64-unknown-linux-gnu/rustup-init \
    && fetch b2e33d7c72de7ade0ff7b3a948ac37516b24f8a836b7a8870c1f634a94be9de9 nextest.tar.gz \
        https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-0.9.146/cargo-nextest-0.9.146-aarch64-unknown-linux-gnu.tar.gz \
    && fetch 8c02faed8eca1fba99194a9ee56c4795ff78d894bb28559cc2898257d7a88fef uv.tar.gz \
        https://github.com/astral-sh/uv/releases/download/0.14.0/uv-aarch64-unknown-linux-gnu.tar.gz \
    && chmod +x rustup-init \
    && ./rustup-init -y --profile minimal --default-toolchain none --no-modify-path \
    && tar -xzf nextest.tar.gz --no-same-owner -C /opt/cargo/bin \
    && tar -xzf uv.tar.gz --no-same-owner -C /opt/cargo/bin --strip-components 1 \
    && rm -rf /tmp/build/*
COPY rust-toolchain.toml ./
RUN rustup toolchain install
# fetch-python.sh does not check its archive, but it keeps one that is already there. A new TAG or
# VER in it needs the new SHA-256 here.
COPY requirements.txt py/
COPY fetch-python.sh pack-pymodules.py py/scripts/
RUN script=py/scripts/fetch-python.sh \
    && tag=$(sed -n 's/^TAG=//p' $script) && version=$(sed -n 's/^VER=//p' $script) \
    && name="cpython-$version+$tag-aarch64-unknown-linux-gnu-freethreaded+debug-full" \
    && curl --proto '=https' -sSfL -o python.tar.zst \
        "https://github.com/astral-sh/python-build-standalone/releases/download/$tag/$name.tar.zst" \
    && echo '0430a4a413456215f3e6f44249822ed513820dacf081a70ca0dd1e6f764b743c  python.tar.zst' | sha256sum -c - \
    && mkdir -p /opt/vendor && zstd -dc python.tar.zst | tar -x --no-same-owner -C /opt/vendor \
    && echo "$name" >/opt/vendor/python/.archive.stamp \
    && $script /opt/vendor \
    && chmod -R a+rX,go-w /opt/vendor \
    && rm -rf /tmp/build/* /root/.cache
RUN foreign=$(find /opt ! -type l '(' ! -user root -o -perm /022 ')') \
    && { [ -z "$foreign" ] || { echo "the test user could write: $foreign"; exit 1; }; }
WORKDIR /
EOF
image="$name:$(cd "$stage/image" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 shasum -a 256 | shasum -a 256 | cut -c1-12)"
if ! container image inspect "$image" >/dev/null 2>&1; then
	stamp "building the image $image (some minutes, once)"
	container list | awk '$1 == "buildkit" {found = 1} END {exit !found}' || started_builder=1
	container build --progress plain -t "$image" "$stage/image" >"$stage/build.log" 2>&1 || {
		tail -40 "$stage/build.log" >&2
		die "the image did not build"
	}
	[ -z "$started_builder" ] || container builder stop >/dev/null 2>&1 || true
	started_builder=
fi
container volume inspect "$name-cache" >/dev/null 2>&1 || container volume create -s 80G "$name-cache" >/dev/null

cp scripts/linux-vm.sh "$stage/mount/linux-vm.sh"

pass=(-e "OMP_LINUX_VM_JOBS=$((memory / 3 > 0 ? memory / 3 : 1))")
for variable in PROPTEST_RNG_SEED PROPTEST_CASES RUST_BACKTRACE OMP_LINUX_VM_NEXTEST_ARGS; do
	[ -z "${!variable-}" ] || pass+=(-e "$variable=${!variable}")
done
stamp "starting: $cpus CPUs, $memory GB, $crate ${filter:+($filter)}"
# The runtime masks parts of /proc by default, and the kernel then refuses a fresh /proc in
# Bubblewrap's user namespace. The VM holds nothing to protect from its own root.
container run --name "$vm" --rm --init --cap-add CAP_NET_ADMIN --progress none --cpus "$cpus" --memory "${memory}G" \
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
