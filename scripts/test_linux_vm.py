"""The Mac side of scripts/linux-vm.sh against a stub `container` (no VM, no network)."""

import os
import shutil
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# Logs every call, lists the VMs named in $STUB/vms and keeps the archive that a VM would get.
STUB = r"""#!/bin/bash
echo "$*" >>"$STUB/calls"
case "$1" in
list | ls) cat "$STUB/vms" 2>/dev/null ;;
run)
	for word in "$@"; do
		case "$word" in type=bind,source=*)
			mount=${word#type=bind,source=}
			cp "${mount%%,*}/src.tar" "$STUB/src.tar"
			;;
		esac
	done
	;;
esac
exit 0
"""


@unittest.skipUnless(shutil.which("lockf"), "linux-vm.sh runs on macOS only")
class LinuxVmTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.stub = self.root / "stub"
        self.repo = self.root / "repo"
        self.lock = self.root / "home/Library/Caches/omp-linux-vm/lock"
        self.lock.parent.mkdir(parents=True)
        self.stub.mkdir()
        (self.stub / "container").write_text(STUB)
        (self.stub / "container").chmod(0o755)
        for name in [
            "scripts/linux-vm.sh",
            "rust-toolchain.toml",
            "crates/py/requirements.txt",
            "crates/py/scripts/fetch-python.sh",
            "crates/py/scripts/pack-pymodules.py",
        ]:
            (self.repo / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / name, self.repo / name)
        self.git(self.repo, "init", "-q")

    def git(self, repo, *args):
        subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True)

    def run_script(self, *args, **variables):
        env = {
            "PATH": f"{self.stub}:/usr/bin:/bin:/usr/sbin:/sbin",
            "HOME": str(self.root / "home"),
            "TMPDIR": str(self.root),
            "STUB": str(self.stub),
            "OMP_LINUX_VM_LOCK_WAIT": "1",
            **variables,
        }
        return subprocess.run(
            [str(self.repo / "scripts/linux-vm.sh"), *args],
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )

    def calls(self, verb):
        log = self.stub / "calls"
        lines = log.read_text().splitlines() if log.exists() else []
        return [line for line in lines if line.split()[0] == verb]

    def archive(self):
        with tarfile.open(self.stub / "src.tar") as tar:
            return [name.removeprefix("./").rstrip("/") for name in tar.getnames()]

    def hold_lock(self):
        holder = subprocess.Popen(
            ["lockf", "-k", str(self.lock), "sh", "-c", "echo held; exec cat"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
        )
        self.assertEqual(holder.stdout.readline(), b"held\n")
        self.addCleanup(holder.communicate)

    def test_the_archive_holds_no_ignored_file_of_this_or_a_nested_repository(self):
        nested = self.repo / "nested"
        for repo in [self.repo, nested]:
            repo.mkdir(exist_ok=True)
            (repo / ".gitignore").write_text("secret\n")
            (repo / "secret").write_text("key")
        (self.repo / "new").write_text("untracked")
        self.git(nested, "init", "-q")
        run = self.run_script("some-crate")
        self.assertEqual(run.returncode, 0, run.stderr)
        names = self.archive()
        self.assertIn("new", names)
        self.assertIn("scripts/linux-vm.sh", names)
        self.assertEqual([name for name in names if "secret" in name or ".git/" in name], [])

    def test_a_preset_variable_does_not_skip_the_lock(self):
        self.hold_lock()
        run = self.run_script("some-crate", OMP_LINUX_VM_LOCKED="1")
        self.assertEqual(run.returncode, 75, run.stdout + run.stderr)
        self.assertEqual(self.calls("run") + self.calls("delete"), [])

    def test_the_locked_argument_needs_a_held_lock(self):
        run = self.run_script("--locked", "some-crate")
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(self.calls("run") + self.calls("delete"), [])

    def test_the_vm_of_another_run_is_left_alone(self):
        (self.stub / "vms").write_text("omp-linux-vm-1-1\n")
        run = self.run_script("some-crate")
        self.assertEqual(self.calls("run") + self.calls("delete"), [])
        self.assertEqual(run.returncode, 75, run.stdout + run.stderr)
        self.assertIn("omp-linux-vm-1-1", run.stderr)

    def test_a_run_deletes_the_vm_that_it_created_and_no_other(self):
        self.assertEqual(self.run_script("some-crate").returncode, 0)
        (started,) = self.calls("run")
        words = started.split()
        created = words[words.index("--name") + 1]
        self.assertEqual([call.split()[-1] for call in self.calls("delete")], [created])


if __name__ == "__main__":
    unittest.main()
