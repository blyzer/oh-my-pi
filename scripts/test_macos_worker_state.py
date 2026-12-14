"""Guarded setup tests; no live tool installation or native Mac claim."""

import contextlib
import io
import os
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import macos_worker_state as state


def python_inputs():
    for name in state.PYTHON_INPUTS:
        path = Path(name)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("" if name.endswith("requirements.txt") else "fixture")


def python_outputs():
    for name in ("python", "python-release"):
        root = Path("vendor", name).resolve()
        root.mkdir(parents=True, exist_ok=True)
        (root / "libpython3.14t.a").write_bytes(b"fixture")
        executable = root / "python3.14t"
        executable.write_text("fixture")
        executable.chmod(0o755)
        (root / "stdlib.bin").write_bytes(b"fixture")
        (root / ".archive.stamp").write_text("fixture")
        (root / "pyo3-config.txt").write_text(f"lib_name=python3.14t\nlib_dir={root}\nexecutable={executable}\n")


class StateTests(unittest.TestCase):
    def test_refuses_non_native_and_unguarded_invocation(self):
        with patch.object(state.platform, "system", return_value="Linux"):
            with self.assertRaises(state.VerificationError):
                state.prepare({"MACOS_WORKER": "true"})
        with patch.object(state.platform, "system", return_value="Darwin"), patch.object(state.platform, "machine", return_value="arm64"):
            with self.assertRaises(state.VerificationError):
                state.prepare({})

    def test_hosted_preparation_scrubs_tokens_and_checks_linker(self):
        with tempfile.TemporaryDirectory() as temporary:
            previous = Path.cwd()
            try:
                os.chdir(temporary)
                python_inputs()
                calls = []
                def run(command, **kwargs):
                    calls.append(command)
                    self.assertNotIn("GH_TOKEN", kwargs["env"])
                    self.assertNotIn("GITHUB_TOKEN", kwargs["env"])
                    if command[:2] == ["bash", "crates/py/scripts/fetch-python.sh"]:
                        python_outputs()
                    class Result:
                        stdout = "LLD 22.1.2\n"
                    return Result()
                with patch.object(state.platform, "system", return_value="Darwin"), patch.object(state.platform, "machine", return_value="arm64"):
                    env = state.prepare({"MACOS_WORKER": "true", "RUNNER_ENVIRONMENT": "github-hosted",
                                         "GH_TOKEN": "fixture", "GITHUB_TOKEN": "fixture"}, run)
                self.assertEqual(calls[-1], ["bash", "crates/py/scripts/ld64.lld", "--version"])
                self.assertNotIn("GH_TOKEN", env)
            finally:
                os.chdir(previous)

    def _prepare_with_linker(self, shim_version):
        with tempfile.TemporaryDirectory() as temporary:
            previous = Path.cwd()
            try:
                os.chdir(temporary)
                python_inputs()
                calls = []
                def run(command, **kwargs):
                    calls.append(command)
                    if command[:2] == ["bash", "crates/py/scripts/fetch-python.sh"]:
                        python_outputs()
                    class Result:
                        # The unversioned Homebrew link drifted to a newer major.
                        stdout = ("Homebrew LLD 23.1.3\n" if command[0] == "/opt/homebrew/bin/ld64.lld"
                                  else shim_version)
                    return Result()
                with patch.object(state.platform, "system", return_value="Darwin"), patch.object(state.platform, "machine", return_value="arm64"):
                    state.prepare({"MACOS_WORKER": "true", "RUNNER_ENVIRONMENT": "github-hosted"}, run)
                return calls
            finally:
                os.chdir(previous)

    def test_linker_check_uses_the_build_shim_not_the_unversioned_link(self):
        calls = self._prepare_with_linker("Homebrew LLD 22.1.8\n")
        self.assertNotIn(["/opt/homebrew/bin/ld64.lld", "--version"], calls)
        self.assertIn(["bash", "crates/py/scripts/ld64.lld", "--version"], calls)

    def test_linker_check_refuses_a_shim_that_is_not_llvm22(self):
        with self.assertRaisesRegex(state.VerificationError, "LLVM22"):
            self._prepare_with_linker("Homebrew LLD 23.1.3\n")


    def test_hosted_cache_reuses_complete_matching_state_and_rebuilds_invalid_restores(self):
        with tempfile.TemporaryDirectory() as temporary:
            previous = Path.cwd()
            try:
                os.chdir(temporary)
                python_inputs()
                calls = []
                def fetch(command, **kwargs):
                    calls.append(command)
                    python_outputs()
                state.prepare_hosted_python({}, fetch)
                state.prepare_hosted_python({}, fetch)
                self.assertEqual(len(calls), 1)
                Path("crates/py/requirements.txt").write_text("# changed inputs\n")
                state.prepare_hosted_python({}, fetch)
                self.assertEqual(len(calls), 2)
                Path("vendor/python-release/stdlib.bin").unlink()
                state.prepare_hosted_python({}, fetch)
                self.assertEqual(len(calls), 3)
                config = Path("vendor/python/pyo3-config.txt")
                config.write_text(config.read_text().replace(str(Path.cwd()), "/different-workspace"))
                state.prepare_hosted_python({}, fetch)
                self.assertEqual(len(calls), 4)
                loop = Path("vendor/python/loop")
                loop.symlink_to("loop")
                config.write_text(config.read_text().replace("executable=", "ignored=") + f"executable={loop.absolute()}\n")
                state.prepare_hosted_python({}, fetch)
                self.assertEqual(len(calls), 5)
                state.PYTHON_MARKER.write_text("not JSON")
                state.prepare_hosted_python({}, fetch)
                self.assertEqual(len(calls), 6)
            finally:
                os.chdir(previous)

    def test_hosted_incomplete_preparation_cannot_publish_ready_marker(self):
        with tempfile.TemporaryDirectory() as temporary:
            previous = Path.cwd()
            try:
                os.chdir(temporary)
                python_inputs()
                with self.assertRaises(state.VerificationError):
                    state.prepare_hosted_python({}, lambda *args, **kwargs: None)
                self.assertFalse(state.PYTHON_MARKER.exists())
                Path("vendor").symlink_to(Path(temporary).parent, target_is_directory=True)
                with self.assertRaises(state.VerificationError):
                    state.prepare_hosted_python({}, lambda *args, **kwargs: None)
            finally:
                os.chdir(previous)

    def test_directory_does_not_follow_existing_symlink(self):
        with tempfile.TemporaryDirectory() as temporary:
            parent = Path(temporary).resolve()
            (parent / "target").mkdir()
            (parent / "link").symlink_to(parent / "target")
            with self.assertRaises(state.VerificationError):
                state.directory(parent / "link")

    def test_self_hosted_state_is_private_warm_and_does_not_delete_other_caches(self):
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary).resolve()
            source = home / "source"
            source.mkdir()
            previous = Path.cwd()
            try:
                os.chdir(source)
                for name in ("crates/py/scripts/fetch-python.sh", "crates/py/scripts/pack-pymodules.py",
                             "crates/py/scripts/gen-py-notices.py", "crates/py/requirements.txt",
                             "rust-toolchain.toml", "Cargo.lock"):
                    path = Path(name)
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text("fixture")
                other = home / "unrelated-cache"
                other.write_text("preserve")
                calls = []
                def run(command, **kwargs):
                    calls.append(command)
                    if command[:2] == ["bash", "crates/py/scripts/fetch-python.sh"]:
                        config = Path(command[2]) / "python/pyo3-config.txt"
                        config.parent.mkdir(parents=True)
                        config.write_text("fixture")
                    class Result:
                        stdout = "LLD 22.1.2"
                    return Result()
                env = {"MACOS_WORKER": "true", "RUNNER_ENVIRONMENT": "self-hosted", "RUNNER_NAME": "test-mac"}
                with patch.object(state.platform, "system", return_value="Darwin"), patch.object(state.platform, "machine", return_value="arm64"), patch.object(state.Path, "home", return_value=home), patch.object(state.shutil, "disk_usage") as disk:
                    disk.return_value.free = 100 * 1024**3
                    first = state.prepare(env, run)
                    second = state.prepare(env, run)
                fetches = [c for c in calls if c[:2] == ["bash", "crates/py/scripts/fetch-python.sh"]]
                self.assertEqual(len(fetches), 1)
                self.assertEqual(first["CARGO_TARGET_DIR"], second["CARGO_TARGET_DIR"])
                self.assertIn("omp-macos-worker", first["CARGO_TARGET_DIR"])
                self.assertEqual(other.read_text(), "preserve")
                self.assertTrue(Path("vendor/python").is_symlink())
            finally:
                os.chdir(previous)

    def _with_worker_home(self, body):
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary).resolve()
            source = home / "source"
            source.mkdir()
            previous = Path.cwd()
            try:
                os.chdir(source)
                for name in ("crates/py/scripts/fetch-python.sh", "crates/py/scripts/pack-pymodules.py",
                             "crates/py/scripts/gen-py-notices.py", "crates/py/requirements.txt",
                             "rust-toolchain.toml", "Cargo.lock"):
                    path = Path(name)
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text("fixture")
                body(home)
            finally:
                os.chdir(previous)

    def _self_hosted_prepare(self, home, free=None):
        # `free` is a callable returning free bytes for disk_usage; default ample space.
        free = free or (lambda: 100 * 1024**3)
        def run(command, **kwargs):
            if command[:2] == ["bash", "crates/py/scripts/fetch-python.sh"]:
                config = Path(command[2]) / "python/pyo3-config.txt"
                config.parent.mkdir(parents=True, exist_ok=True)
                config.write_text("fixture")
            class Result:
                stdout = "LLD 22.1.2"
            return Result()
        env = {"MACOS_WORKER": "true", "RUNNER_ENVIRONMENT": "self-hosted", "RUNNER_NAME": "test-mac"}
        with patch.object(state.platform, "system", return_value="Darwin"), patch.object(state.platform, "machine", return_value="arm64"), patch.object(state.Path, "home", return_value=home), patch.object(state.shutil, "disk_usage", side_effect=lambda path: SimpleNamespace(free=free())):
            return state.prepare(env, run)

    def _stale_dir(self, path, mtime=None):
        (path / "payload").mkdir(parents=True)
        (path / "payload" / "blob").write_bytes(b"x" * 10)
        if mtime is not None:
            os.utime(path, (mtime, mtime))
        return path

    def test_self_hosted_eviction_keeps_current_key_and_newest_other_key_per_kind(self):
        def body(home):
            state_dir = home / "Library/Caches/omp-macos-worker/test-mac"
            first = self._self_hosted_prepare(home)
            current_target = Path(first["CARGO_TARGET_DIR"])
            # The python key hashes different inputs than the target key: take the one it created.
            (current_python,) = list(state_dir.glob("python-*"))
            self.assertTrue(current_python.is_dir())
            stale_targets = [self._stale_dir(state_dir / ("target-" + digit * 64), mtime=mtime)
                             for digit, mtime in (("0", 3000), ("1", 2000), ("2", 1000))]
            stale_pythons = [self._stale_dir(state_dir / ("python-" + digit * 64), mtime=mtime)
                             for digit, mtime in (("3", 3000), ("4", 2000), ("5", 1000))]
            stderr = io.StringIO()
            with contextlib.redirect_stderr(stderr):
                self._self_hosted_prepare(home)
            self.assertEqual(state.WORKER_CACHE_KEEP, 2)
            self.assertTrue(current_target.is_dir())
            self.assertTrue(current_python.is_dir())
            # Two per kind: the current key plus the newest other key of that kind.
            self.assertTrue(stale_targets[0].is_dir())
            self.assertTrue(stale_pythons[0].is_dir())
            self.assertFalse(stale_targets[1].exists())
            self.assertFalse(stale_targets[2].exists())
            self.assertFalse(stale_pythons[1].exists())
            self.assertFalse(stale_pythons[2].exists())
            self.assertFalse(any(state_dir.glob(".trash-*")))
            self.assertIn("evicted stale worker cache target-" + "2" * 64, stderr.getvalue())
            self.assertIn("evicted stale worker cache python-" + "5" * 64, stderr.getvalue())
            self.assertNotIn("target-" + "0" * 64, stderr.getvalue())
            self.assertNotIn("python-" + "3" * 64, stderr.getvalue())
            self.assertIn("bytes", stderr.getvalue())
        self._with_worker_home(body)

    def test_self_hosted_eviction_ranks_other_keys_by_mtime_not_name(self):
        def body(home):
            state_dir = home / "Library/Caches/omp-macos-worker/test-mac"
            self._self_hosted_prepare(home)
            # Name order is the reverse of mtime order: the lexically largest key is the oldest.
            newest = self._stale_dir(state_dir / ("target-" + "0" * 64), mtime=2000)
            middle = self._stale_dir(state_dir / ("target-" + "7" * 64), mtime=1500)
            oldest = self._stale_dir(state_dir / ("target-" + "f" * 64), mtime=1000)
            self._self_hosted_prepare(home)
            self.assertTrue(newest.is_dir())
            self.assertFalse(middle.exists())
            self.assertFalse(oldest.exists())
        self._with_worker_home(body)

    def test_self_hosted_eviction_ranks_python_keys_by_mtime_not_name(self):
        def body(home):
            state_dir = home / "Library/Caches/omp-macos-worker/test-mac"
            self._self_hosted_prepare(home)
            newest = self._stale_dir(state_dir / ("python-" + "0" * 64), mtime=2000)
            middle = self._stale_dir(state_dir / ("python-" + "7" * 64), mtime=1500)
            oldest = self._stale_dir(state_dir / ("python-" + "f" * 64), mtime=1000)
            self._self_hosted_prepare(home)
            self.assertTrue(newest.is_dir())
            self.assertFalse(middle.exists())
            self.assertFalse(oldest.exists())
        self._with_worker_home(body)

    def test_recency_refresh_keeps_last_used_key_when_it_becomes_an_other(self):
        def body(home):
            state_dir = home / "Library/Caches/omp-macos-worker/test-mac"
            first = self._self_hosted_prepare(home)
            used_key = Path(first["CARGO_TARGET_DIR"])
            # Age the key so only the recency refresh can make it newest later.
            os.utime(used_key, (1, 1))
            older_stale = self._stale_dir(state_dir / ("target-" + "1" * 64), mtime=3000)
            newer_stale = self._stale_dir(state_dir / ("target-" + "2" * 64), mtime=2000)
            # Same lock: used_key is current and is refreshed; the newest other (mtime 3000) is kept.
            self._self_hosted_prepare(home)
            self.assertGreater(used_key.stat().st_mtime, 1000)
            self.assertTrue(older_stale.is_dir())
            self.assertFalse(newer_stale.exists())
            # New lock: used_key becomes an other. Its refreshed mtime keeps it over older_stale.
            Path("Cargo.lock").write_text("fixture-next")
            self._self_hosted_prepare(home)
            self.assertTrue(used_key.is_dir())
            self.assertFalse(older_stale.exists())
        self._with_worker_home(body)

    def test_eviction_runs_before_disk_budget_check_so_it_can_rescue_a_full_host(self):
        def body(home):
            state_dir = home / "Library/Caches/omp-macos-worker/test-mac"
            self._self_hosted_prepare(home)
            kept_other = self._stale_dir(state_dir / ("target-" + "4" * 64), mtime=2000)
            stale = self._stale_dir(state_dir / ("target-" + "3" * 64), mtime=1000)
            # Free space reads low until the stale key is gone: the check must run after eviction.
            free = lambda: 10 * 1024**3 if stale.exists() else 100 * 1024**3
            env = self._self_hosted_prepare(home, free=free)
            self.assertIn("CARGO_TARGET_DIR", env)
            self.assertFalse(stale.exists())
            self.assertTrue(kept_other.is_dir())
        self._with_worker_home(body)

    def test_disk_budget_still_refuses_growth_after_eviction(self):
        def body(home):
            state_dir = home / "Library/Caches/omp-macos-worker/test-mac"
            self._self_hosted_prepare(home)
            stale = self._stale_dir(state_dir / ("target-" + "3" * 64), mtime=1000)
            self._stale_dir(state_dir / ("target-" + "4" * 64), mtime=2000)
            with self.assertRaisesRegex(state.VerificationError, "after eviction; refusing further cache growth"):
                self._self_hosted_prepare(home, free=lambda: 10 * 1024**3)
            # Eviction ran before the refusal.
            self.assertFalse(stale.exists())
        self._with_worker_home(body)

    def test_recency_refresh_failure_is_only_a_warning(self):
        def body(home):
            self._self_hosted_prepare(home)
            stderr = io.StringIO()
            with patch.object(state.os, "utime", side_effect=OSError("read-only")), contextlib.redirect_stderr(stderr):
                env = self._self_hosted_prepare(home)
            self.assertIn("CARGO_TARGET_DIR", env)
            self.assertIn("could not refresh worker cache recency", stderr.getvalue())
            self.assertIn("read-only", stderr.getvalue())
        self._with_worker_home(body)

    def test_self_hosted_eviction_sweeps_leftover_trash_dirs(self):
        def body(home):
            state_dir = home / "Library/Caches/omp-macos-worker/test-mac"
            self._self_hosted_prepare(home)
            leftover = self._stale_dir(state_dir / (".trash-4242-target-" + "9" * 64))
            notes = state_dir / "notes.txt"
            notes.write_text("keep")
            self._self_hosted_prepare(home)
            self.assertFalse(leftover.exists())
            self.assertFalse(any(state_dir.glob(".trash-*")))
            self.assertEqual(notes.read_text(), "keep")
        self._with_worker_home(body)

    def test_trash_sweep_failure_is_only_a_warning(self):
        def body(home):
            state_dir = home / "Library/Caches/omp-macos-worker/test-mac"
            self._self_hosted_prepare(home)
            leftover = self._stale_dir(state_dir / (".trash-4242-python-" + "8" * 64))
            stderr = io.StringIO()
            with patch.object(state.shutil, "rmtree", side_effect=OSError("device busy")), contextlib.redirect_stderr(stderr):
                env = self._self_hosted_prepare(home)
            self.assertIn("CARGO_TARGET_DIR", env)
            self.assertTrue(leftover.is_dir())
            self.assertIn("could not sweep worker cache trash .trash-4242-python-" + "8" * 64, stderr.getvalue())
            self.assertIn("device busy", stderr.getvalue())
        self._with_worker_home(body)

    def test_self_hosted_eviction_leaves_other_hosts_and_lock_untouched(self):
        def body(home):
            caches = home / "Library/Caches/omp-macos-worker"
            self._self_hosted_prepare(home)
            other_host = self._stale_dir(caches / "other-host" / ("target-" + "0" * 64))
            other_python = self._stale_dir(caches / "other-host" / ("python-" + "1" * 64))
            lock = caches / "physical-host.lock"
            lock.write_text("")
            self._self_hosted_prepare(home)
            self.assertTrue(other_host.is_dir())
            self.assertTrue(other_python.is_dir())
            self.assertTrue(lock.is_file())
        self._with_worker_home(body)

    def test_self_hosted_eviction_leaves_non_matching_names_and_symlinks_untouched(self):
        def body(home):
            state_dir = home / "Library/Caches/omp-macos-worker/test-mac"
            self._self_hosted_prepare(home)
            kept = [
                self._stale_dir(state_dir / "targets-notes"),
                self._stale_dir(state_dir / "python"),
                self._stale_dir(state_dir / "cache-target-0"),
            ]
            notes = state_dir / "notes.txt"
            notes.write_text("keep")
            regular_file = state_dir / "target-file"
            regular_file.write_text("keep")
            outside = self._stale_dir(home / "elsewhere" / "target-linked")
            link = state_dir / ("target-" + "2" * 64)
            link.symlink_to(outside, target_is_directory=True)
            self._self_hosted_prepare(home)
            for path in kept:
                self.assertTrue(path.is_dir(), path)
            self.assertEqual(notes.read_text(), "keep")
            self.assertEqual(regular_file.read_text(), "keep")
            self.assertTrue(link.is_symlink())
            self.assertTrue((outside / "payload" / "blob").is_file())
        self._with_worker_home(body)

    def test_self_hosted_eviction_deletion_error_is_only_a_warning(self):
        def body(home):
            state_dir = home / "Library/Caches/omp-macos-worker/test-mac"
            self._self_hosted_prepare(home)
            stale = self._stale_dir(state_dir / ("target-" + "3" * 64), mtime=1000)
            self._stale_dir(state_dir / ("target-" + "4" * 64), mtime=2000)
            stderr = io.StringIO()
            with patch.object(state.shutil, "rmtree", side_effect=OSError("device busy")), contextlib.redirect_stderr(stderr):
                env = self._self_hosted_prepare(home)
            self.assertIn("CARGO_TARGET_DIR", env)
            self.assertFalse(stale.exists())
            self.assertIn("could not evict stale worker cache target-" + "3" * 64, stderr.getvalue())
            self.assertIn("device busy", stderr.getvalue())
            # The failed deletion left its .trash-* behind; the next eviction sweeps it.
            self.assertEqual(len(list(state_dir.glob(".trash-*"))), 1)
            self._self_hosted_prepare(home)
            self.assertFalse(any(state_dir.glob(".trash-*")))
        self._with_worker_home(body)

    def test_directory_refuses_shared_permissions(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary).resolve() / "shared"
            path.mkdir(mode=0o755)
            path.chmod(0o755)
            with self.assertRaises(state.VerificationError):
                state.directory(path)

    def test_cache_key_changes_with_content_and_input_identity(self):
        with tempfile.TemporaryDirectory() as temporary:
            a, b = Path(temporary) / "a", Path(temporary) / "b"
            a.write_bytes(b"one")
            b.write_bytes(b"one")
            first = state.key([str(a)])
            self.assertNotEqual(first, state.key([str(b)]))
            a.write_bytes(b"two")
            self.assertNotEqual(first, state.key([str(a)]))


if __name__ == "__main__":
    unittest.main()
