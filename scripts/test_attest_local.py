"""Tests for scripts/attest-local.py: the per-recipe runner split.

`just` and `git` are stubbed, so these run no build and touch no network or ledger.
"""
import importlib.util
import json
import os
import pathlib
import sys
import tempfile
import unittest
from unittest import mock

ROOT = pathlib.Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("attest_local", ROOT / "scripts" / "attest-local.py")
attest = importlib.util.module_from_spec(spec)
spec.loader.exec_module(attest)

URL = "https://app.buildbuddy.io/invocation/" + "0" * 8 + "-0000-0000-0000-" + "0" * 12


class FakeRun:
    """Stands in for subprocess.run for `just ...`; records every command."""

    def __init__(self, exits=None, remote_url=True):
        self.cmds = []
        self.exits = exits or {}
        self.remote_url = remote_url

    def __call__(self, cmd, stdout=None, stderr=None, env=None, **kw):
        self.cmds.append(cmd)
        recipe = cmd[2] if cmd[:2] == ["just", "remote"] else cmd[1]
        if stdout is not None:
            if cmd[:2] == ["just", "remote"] and self.remote_url:
                stdout.write(URL + "\n")
            stdout.write("Summary [ 1.0s] 3 tests run: 3 passed\n")
            stdout.flush()
        return mock.Mock(returncode=self.exits.get(recipe, 0))


class Split(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.ledger = pathlib.Path(self.tmp.name) / "omp2.jsonl"
        attest.LOCAL = False
        attest.REMOTE_RECIPES = set()

    def go(self, argv, fake):
        def git(*args):
            return {"rev-parse": "c" * 40, "status": ""}.get(args[0], "x")

        with mock.patch.object(sys, "argv", ["attest-local.py", *argv]), \
             mock.patch.object(attest, "git", git), \
             mock.patch.object(attest, "LEDGER", self.ledger), \
             mock.patch.object(attest.os, "chdir"), \
             mock.patch.object(attest.subprocess, "run", fake):
            code = attest.main()
        recs = [json.loads(l) for l in self.ledger.read_text().splitlines()] if self.ledger.exists() else []
        return code, recs

    def test_remote_recipe_goes_to_buildbuddy_and_the_rest_stay_local(self):
        fake = FakeRun()
        code, recs = self.go(["--local", "--remote-recipes", "remote-heavy"], fake)
        by = {r["recipe"]: r for r in recs}
        self.assertEqual(code, 0)
        self.assertEqual(by["remote-heavy"]["runner"], "buildbuddy")
        self.assertEqual(by["remote-heavy"]["invocation"], URL)
        self.assertEqual(by["fmt-check-rust"]["runner"], "local")
        self.assertIsNone(by["fmt-check-rust"]["invocation"])
        self.assertIn(["just", "remote", "remote-heavy"], fake.cmds)
        self.assertIn(["just", "fmt-check-rust"], fake.cmds)
        self.assertNotIn(["just", "remote-heavy-local"], fake.cmds)

    def test_plain_local_mode_is_unchanged(self):
        fake = FakeRun()
        code, recs = self.go(["--local"], fake)
        self.assertEqual(code, 0)
        self.assertTrue(all(r["runner"] == "local" and r["invocation"] is None for r in recs))
        self.assertIn(["just", "remote-heavy-local"], fake.cmds)
        self.assertFalse(any(c[:2] == ["just", "remote"] for c in fake.cmds))

    def test_a_remote_recipe_with_exit_zero_but_no_invocation_url_is_not_a_pass(self):
        code, recs = self.go(["--local", "--remote-recipes", "remote-heavy"], FakeRun(remote_url=False))
        self.assertEqual(code, 1)
        heavy = [r for r in recs if r["recipe"] == "remote-heavy"]
        self.assertEqual(len(heavy), 1, "exit 0 is not a failed attempt, so it is not retried")
        self.assertEqual(heavy[0]["exit"], 0)

    def test_a_remote_run_that_never_reached_buildbuddy_is_retried_once(self):
        code, recs = self.go(["--local", "--remote-recipes", "remote-heavy"],
                             FakeRun(exits={"remote-heavy": 1}, remote_url=False))
        self.assertEqual(code, 1)
        heavy = [r for r in recs if r["recipe"] == "remote-heavy"]
        self.assertEqual(len(heavy), 2)
        self.assertTrue(all(r["runner"] == "buildbuddy" for r in heavy))

    def test_a_failing_local_recipe_is_not_retried(self):
        _, recs = self.go(["--local", "--remote-recipes", "remote-heavy"], FakeRun(exits={"clippy": 1}))
        self.assertEqual(len([r for r in recs if r["recipe"] == "clippy"]), 1)

    def test_a_failing_local_recipe_fails_the_attestation(self):
        code, _ = self.go(["--local", "--remote-recipes", "remote-heavy"], FakeRun(exits={"clippy": 1}))
        self.assertEqual(code, 1)

    def test_an_unknown_recipe_name_is_refused_before_anything_runs(self):
        fake = FakeRun()
        code, recs = self.go(["--local", "--remote-recipes", "remote-havy"], fake)
        self.assertEqual(code, 2)
        self.assertEqual(fake.cmds, [])
        self.assertEqual(recs, [])

    def test_remote_recipes_without_local_is_refused(self):
        fake = FakeRun()
        code, _ = self.go(["--remote-recipes", "remote-heavy"], fake)
        self.assertEqual(code, 2)
        self.assertEqual(fake.cmds, [])

    def test_a_missing_value_is_refused(self):
        code, _ = self.go(["--local", "--remote-recipes"], FakeRun())
        self.assertEqual(code, 2)

    def test_linux_attestation_does_not_run_the_macos_objectives(self):
        fake = FakeRun()
        with mock.patch.object(attest, "macos_host", return_value=False):
            code, recs = self.go(["--local"], fake)
        self.assertEqual(code, 0)
        self.assertNotIn("macos-lint", {r["recipe"] for r in recs})
        self.assertNotIn(["just", "macos-rust"], fake.cmds)

    def test_darwin_attestation_runs_the_macos_objectives_locally_and_serially(self):
        fake = FakeRun()
        with mock.patch.object(attest, "macos_host", return_value=True):
            code, recs = self.go(["--local", "--remote-recipes", "remote-heavy"], fake)
        by = {r["recipe"]: r for r in recs}
        self.assertEqual(code, 0)
        self.assertEqual(by["macos-lint"]["runner"], "local")
        self.assertEqual(by["macos-rust"]["runner"], "local")
        self.assertIsNone(by["macos-rust"]["invocation"])
        self.assertIn(["just", "macos-lint"], fake.cmds)
        self.assertIn(["just", "macos-rust"], fake.cmds)
        self.assertNotIn(["just", "remote", "macos-rust"], fake.cmds)
        self.assertLess(fake.cmds.index(["just", "macos-lint"]), fake.cmds.index(["just", "macos-rust"]))
        self.assertEqual(fake.cmds[-2:], [["just", "macos-lint"], ["just", "macos-rust"]])

    def test_a_failing_macos_objective_fails_the_attestation(self):
        with mock.patch.object(attest, "macos_host", return_value=True):
            code, recs = self.go(["--local"], FakeRun(exits={"macos-rust": 1}))
        self.assertEqual(code, 1)
        self.assertEqual([r["exit"] for r in recs if r["recipe"] == "macos-rust"], [1])

    def test_macos_recipes_cannot_be_sent_to_buildbuddy(self):
        fake = FakeRun()
        with mock.patch.object(attest, "macos_host", return_value=True):
            code, recs = self.go(["--local", "--remote-recipes", "macos-rust"], fake)
        self.assertEqual(code, 2)
        self.assertEqual(fake.cmds, [])
        self.assertEqual(recs, [])


if __name__ == "__main__":
    unittest.main()
