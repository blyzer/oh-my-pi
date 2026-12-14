#!/usr/bin/env python3
"""Prepare native state inside the worker's scrubbed, locked process group.

Unlike a composite action, this process can be supervised together with native
commands. Its cache namespace never touches another host's or workflow's state; it
only evicts older `target-*`/`python-*` keys inside this host's own directory,
keeping the current key and the newest other key of each kind, and sweeps leftover
`.trash-*` directories.
"""

import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import subprocess
import sys

from macos_fallback_common import VerificationError


PYTHON_INPUTS = [
    "scripts/macos_worker_state.py", "crates/py/scripts/fetch-python.sh",
    "crates/py/scripts/pack-pymodules.py", "crates/py/scripts/gen-py-notices.py",
    "crates/py/requirements.txt",
]
PYTHON_MARKER = Path("vendor/.omp-python-ready.json")


def python_identity():
    return {"version": 1, "inputs": key(PYTHON_INPUTS), "workspace": str(Path.cwd().resolve())}


def complete_python():
    """Check restored structure and absolute linker paths, not cache authority."""
    for name in ("python", "python-release"):
        root = Path("vendor", name)
        if root.is_symlink() or not root.is_dir():
            return False
        config = root / "pyo3-config.txt"
        if config.is_symlink() or not config.is_file() or config.stat().st_size > 16384:
            return False
        fields = dict(line.split("=", 1) for line in config.read_text().splitlines() if "=" in line)
        library_dir = Path(fields.get("lib_dir", ""))
        executable = Path(fields.get("executable", ""))
        lib_name = fields.get("lib_name", "")
        if not re.fullmatch(r"[A-Za-z0-9_.-]+", lib_name):
            return False
        library = library_dir / ("lib" + lib_name + ".a")
        for path in (library, executable, root / "stdlib.bin", root / ".archive.stamp"):
            if not path.resolve().is_relative_to(root.resolve()) or not path.is_file() or path.stat().st_size == 0:
                return False
        if not os.access(executable, os.X_OK):
            return False
        requirements = Path("crates/py/requirements.txt")
        if any(line.strip() and not line.lstrip().startswith("#") for line in requirements.read_text().splitlines()):
            stamp = root / "bundled/.requirements.stamp"
            if not stamp.is_file() or stamp.read_bytes() != requirements.read_bytes():
                return False
    return True


def prepare_hosted_python(env, run):
    """Validate cache identity inside the guard; rebuild partial/stale restores."""
    if Path("vendor").is_symlink():
        raise VerificationError("worker vendor directory cannot be a symlink")
    expected = python_identity()
    try:
        ready = (not PYTHON_MARKER.is_symlink() and PYTHON_MARKER.stat().st_size < 16384
                 and json.loads(PYTHON_MARKER.read_text()) == expected and complete_python())
    except (OSError, ValueError, UnicodeError, RuntimeError):
        ready = False
    if ready:
        print("guarded Python cache: validated reuse", flush=True)
        return
    print("guarded Python cache: missing or invalid; preparing", flush=True)
    for name in ("python", "python-release"):
        path = Path("vendor", name)
        if path.is_symlink() or path.is_file():
            path.unlink()
        elif path.exists():
            shutil.rmtree(path)
    if PYTHON_MARKER.is_symlink() or PYTHON_MARKER.exists():
        PYTHON_MARKER.unlink()
    run(["bash", "crates/py/scripts/fetch-python.sh"], check=True, env=env)
    if not complete_python():
        raise VerificationError("hosted embedded Python state is incomplete")
    PYTHON_MARKER.write_text(json.dumps(expected, sort_keys=True) + "\n")


def directory(path):
    path = Path(path)
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    info = path.lstat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise VerificationError("unsafe private worker cache directory")
    return path


def key(paths):
    digest = hashlib.sha256()
    for name in paths:
        data = Path(name).read_bytes()
        digest.update(name.encode() + b"\0" + len(data).to_bytes(8, "big") + data)
    return digest.hexdigest()


STALE_PREFIXES = ("target-", "python-")
# Keys kept per kind: the current key plus the most recently used other key.
WORKER_CACHE_KEEP = 2
# The eviction slice keeps WORKER_CACHE_KEEP - 1 other keys; a value below 1 would mis-slice the ranking.
assert WORKER_CACHE_KEEP >= 1, "WORKER_CACHE_KEEP must keep at least one other key"


def warn(message):
    print("warning: " + message, file=sys.stderr)


def tree_bytes(path):
    total = 0
    for root, _, names in os.walk(path):
        for name in names:
            try:
                total += os.lstat(os.path.join(root, name)).st_size
            except OSError:
                pass
    return total


def sweep_trash(state):
    """Delete `.trash-*` directories a crashed eviction left behind; failures are warnings."""
    try:
        entries = sorted(state.iterdir())
    except OSError as error:
        warn(f"cannot list worker cache for trash sweep: {error}")
        return
    for entry in entries:
        if not entry.name.startswith(".trash-"):
            continue
        try:
            if stat.S_ISDIR(entry.lstat().st_mode):
                shutil.rmtree(entry)
        except OSError as error:
            warn(f"could not sweep worker cache trash {entry.name}: {error}")


def evict_stale(state, current):
    """Delete this host's older keyed caches; failures are warnings.

    Runs inside the guard's physical-host lock. First sweeps leftover .trash-*
    directories. Then, separately for target-* and python-* keys, keeps the
    names in `current` and, with them, the most recently used other keys, so that
    WORKER_CACHE_KEEP keys of that kind survive; others are ranked by directory
    mtime. Only direct, non-symlink children of `state` are candidates. Each is
    renamed to a .trash-* name before deletion, so a crash never leaves a
    half-deleted directory under a live name.
    """
    sweep_trash(state)
    try:
        entries = sorted(state.iterdir())
    except OSError as error:
        warn(f"cannot list worker cache for eviction: {error}")
        return
    for prefix in STALE_PREFIXES:
        others = []
        for entry in entries:
            if entry.name in current or not entry.name.startswith(prefix):
                continue
            try:
                info = entry.lstat()
            except OSError as error:
                warn(f"could not inspect worker cache {entry.name}: {error}")
                continue
            if stat.S_ISDIR(info.st_mode):
                others.append((info.st_mtime_ns, entry.name, entry))
        others.sort(reverse=True)
        for _, _, entry in others[WORKER_CACHE_KEEP - 1:]:
            try:
                size = tree_bytes(entry)
                trash = state / f".trash-{os.getpid()}-{entry.name}"
                os.rename(entry, trash)
                shutil.rmtree(trash)
                print(f"evicted stale worker cache {entry.name} ({size} bytes)", file=sys.stderr)
            except OSError as error:
                warn(f"could not evict stale worker cache {entry.name}: {error}")


def prepare(env=None, run=subprocess.run):
    env = dict(os.environ if env is None else env)
    if (platform.system() != "Darwin" or platform.machine().lower() not in ("arm64", "aarch64")
            or env.get("MACOS_WORKER") != "true"):
        raise VerificationError("guarded native macOS worker required")
    env.pop("GH_TOKEN", None)
    env.pop("GITHUB_TOKEN", None)
    run(["rustup", "show", "active-toolchain"], check=True, env=env)
    if env.get("RUNNER_ENVIRONMENT") == "self-hosted":
        env["RUSTC_WRAPPER"] = ""
        run(["cargo", "nextest", "show-config", "version"], check=True, env=env)
        runner = env.get("RUNNER_NAME", "")
        if not re.fullmatch(r"[A-Za-z0-9_. -]{1,128}", runner) or runner in (".", ".."):
            raise VerificationError("invalid worker runner name")
        # The guard already validates the shared lock ancestors before launch.
        root = directory(Path.home() / "Library/Caches/omp-macos-worker")
        state = directory(root / runner)
        try:
            minimum = int(env.get("CI_MIN_FREE_GB", "60"))
        except ValueError as error:
            raise VerificationError("invalid minimum disk budget") from error
        if not 1 <= minimum <= 4096:
            raise VerificationError("invalid minimum disk budget")
        python_key = key([
            "crates/py/scripts/fetch-python.sh", "crates/py/scripts/pack-pymodules.py",
            "crates/py/scripts/gen-py-notices.py", "crates/py/requirements.txt",
        ])
        target_key = key(["rust-toolchain.toml", "Cargo.lock"])
        # Evict before the budget check so eviction can rescue a nearly full host;
        # the check then refuses only further growth.
        evict_stale(state, {"python-" + python_key, "target-" + target_key})
        if shutil.disk_usage(state).free < minimum * 1024**3:
            raise VerificationError("worker disk budget unavailable after eviction; refusing further cache growth")
        python_state = directory(state / ("python-" + python_key))
        target = directory(state / ("target-" + target_key))
        env["CARGO_TARGET_DIR"] = str(target)
        # Make recency real: the keys this run uses rank newest for the next eviction.
        for current in (python_state, target):
            try:
                os.utime(current)
            except OSError as error:
                warn(f"could not refresh worker cache recency {current.name}: {error}")
        vendor = Path("vendor")
        if vendor.is_symlink():
            raise VerificationError("worker vendor directory cannot be a symlink")
        vendor.mkdir(exist_ok=True)
        for name in ("python", "python-release"):
            link = vendor / name
            destination = python_state / name
            if link.is_symlink():
                if link.resolve() != destination.resolve():
                    raise VerificationError("unexpected worker Python symlink")
            elif link.exists():
                raise VerificationError("worker Python path already exists")
            else:
                link.symlink_to(destination)
        marker = python_state / ".ready"
        if marker.is_symlink():
            raise VerificationError("unexpected Python state marker symlink")
        if not marker.is_file() or not (python_state / "python/pyo3-config.txt").is_file():
            run(["bash", "crates/py/scripts/fetch-python.sh", str(python_state)], check=True, env=env)
            if not (python_state / "python/pyo3-config.txt").is_file():
                raise VerificationError("embedded Python state is incomplete")
            marker.touch()
    elif env.get("RUNNER_ENVIRONMENT") == "github-hosted":
        prepare_hosted_python(env, run)
    else:
        raise VerificationError("unrecognized native execution pool")
    if not Path("vendor/python/pyo3-config.txt").is_file():
        raise VerificationError("embedded Python was not prepared")
    # Check the linker the build invokes. The shim prefers the keg-only lld@22
    # because Homebrew's unversioned lld drifts to newer majors, so probing
    # /opt/homebrew/bin/ld64.lld refused hosts whose build would link correctly.
    linker = run(["bash", "crates/py/scripts/ld64.lld", "--version"], check=True, env=env,
                 capture_output=True, text=True)
    if not re.search(r"\b(?:LLD|LLVM)\s+22(?:\.|\b)", linker.stdout):
        raise VerificationError("native LLVM22 linker required")
    return env


def main(argv=None):
    command = list(sys.argv[1:] if argv is None else argv)
    if command[:1] == ["--"]:
        command.pop(0)
    if not command:
        raise VerificationError("native command required")
    env = prepare()
    os.execvpe(command[0], command, env)


if __name__ == "__main__":
    try:
        main()
    except (VerificationError, OSError, subprocess.SubprocessError):
        print("native worker state preparation refused", file=sys.stderr)
        sys.exit(1)
