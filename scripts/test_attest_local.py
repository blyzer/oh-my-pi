"""Tests for scripts/attest-local.py: the per-recipe runner split, record reuse and local speed-ups.

`just` and `git` are stubbed, so these run no build and touch no network or ledger.
The CheckPush tests and one helper test build throwaway git repositories in a temp dir and
run real git there.
"""
import contextlib
import importlib.util
import io
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = pathlib.Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("attest_local", ROOT / "scripts" / "attest-local.py")
attest = importlib.util.module_from_spec(spec)
spec.loader.exec_module(attest)

URL = "https://app.buildbuddy.io/invocation/" + "0" * 8 + "-0000-0000-0000-" + "0" * 12
HEAD = "c" * 40  # the commit under attestation (what the stubbed `git rev-parse` returns)
OLDER = "a" * 40
MIDDLE = "b" * 40
HOST = {"machine": "mac-1", "os": "macOS 15.2", "rustc": "rustc 1.91.0-nightly (0123456789 2026-08-07)"}


class FakeRun:
    """Stands in for subprocess.run for `just ...`; records every command."""

    def __init__(self, exits=None, remote_url=True):
        self.cmds = []  # without the `--no-dotenv` flag, which Dotenv checks on `raw`
        self.raw = []
        self.envs = {}  # recipe name as run (`remote-heavy-local` for the local heavy run) -> its environment
        self.exits = exits or {}
        self.remote_url = remote_url

    def __call__(self, cmd, stdout=None, stderr=None, env=None, **kw):
        self.raw.append(cmd)
        cmd = [arg for arg in cmd if arg != "--no-dotenv"]
        self.cmds.append(cmd)
        recipe = cmd[2] if cmd[:2] == ["just", "remote"] else cmd[1]
        self.envs[recipe] = env
        if stdout is not None:
            if cmd[:2] == ["just", "remote"] and self.remote_url:
                stdout.write(URL + "\n")
            stdout.write("Summary [ 1.0s] 3 tests run: 3 passed\n")
            stdout.flush()
        return mock.Mock(returncode=self.exits.get(recipe, 0))


class Harness(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.ledger = pathlib.Path(self.tmp.name) / "omp2.jsonl"
        attest.LOCAL = False
        attest.REMOTE_RECIPES = set()
        attest.DROPPED_ENV = frozenset()

    def go(self, argv, fake, ledger=(), ancestors=(), diffs=None, host=HOST, macos=None, env_file=None):
        """Run main(). `ledger` is written first; only the records this run appended are returned.

        `ancestors` are the commits git reports as ancestors of HEAD, `diffs` maps such a
        commit to the paths that differ from HEAD. `env_file` is the local env file the run
        finds (none by default, whatever the developer's checkout holds). The console output
        lands in self.out, and every stubbed `git` call in self.git_calls.
        """
        self.git_calls = []

        def git(*args):
            self.git_calls.append(args)
            return {"rev-parse": HEAD, "status": ""}.get(args[0], "x")

        if ledger:
            self.ledger.write_text("".join(json.dumps(r) + "\n" for r in ledger))
        out = io.StringIO()
        with contextlib.ExitStack() as stack:
            if macos is not None:
                stack.enter_context(mock.patch.object(attest, "macos_host", return_value=macos))
            stack.enter_context(mock.patch.object(sys, "argv", ["attest-local.py", *argv]))
            stack.enter_context(mock.patch.object(attest, "git", git))
            stack.enter_context(mock.patch.object(attest, "LEDGER", self.ledger))
            stack.enter_context(mock.patch.object(attest.os, "chdir"))
            stack.enter_context(mock.patch.object(attest, "host_info", lambda: host))
            stack.enter_context(mock.patch.object(attest, "local_env_file", lambda: env_file))
            stack.enter_context(mock.patch.object(attest, "is_ancestor", lambda older, newer: older in ancestors))
            stack.enter_context(mock.patch.object(attest, "changed_paths", lambda older, newer: (diffs or {}).get(older)))
            stack.enter_context(mock.patch.object(attest.subprocess, "run", fake))
            stack.enter_context(contextlib.redirect_stdout(out))
            code = attest.main()
        self.out = out.getvalue()
        recs = [json.loads(l) for l in self.ledger.read_text().splitlines()] if self.ledger.exists() else []
        return code, recs[len(ledger):]


class Split(Harness):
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


class Cli(Harness):
    """An argument the script does not know is refused before git or any recipe runs."""

    def refused(self, argv):
        fake = FakeRun()
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            code, recs = self.go(argv, fake)
        self.assertEqual((code, fake.cmds, recs, self.git_calls), (2, [], [], []), argv)
        return err.getvalue()

    def test_an_unknown_option_is_refused(self):
        for argv in (["--locl"], ["--local", "--affected"], ["-n", "HEAD"], ["--check-push=HEAD"], ["--", "HEAD"]):
            with self.subTest(argv=argv):
                unknown = next(a for a in argv if a.startswith("-") and a != "--local")
                self.assertIn(f"unknown argument {unknown}", self.refused(argv))

    def test_a_second_commit_is_refused(self):
        self.assertIn("one commit at most, got: HEAD HEAD~1", self.refused(["--local", "HEAD", "HEAD~1"]))

    def test_check_push_takes_one_commit_and_no_other_argument(self):
        self.assertIn("--check-push needs a commit", self.refused(["--check-push"]))
        for argv in (["--check-push", "HEAD", "--local"], ["--no-reuse", "--check-push", "HEAD"],
                     ["--check-push", "HEAD", "HEAD"], ["--check-push", "HEAD", "--check-push", "HEAD~1"]):
            with self.subTest(argv=argv):
                self.assertIn("--check-push takes one commit and no other argument", self.refused(argv))

    def test_the_commit_reaches_git_after_end_of_options(self):
        for argv, revision in ((["--local"], "HEAD"), (["--local", "topic"], "topic")):
            with self.subTest(argv=argv):
                code, _ = self.go(argv, FakeRun(), macos=False)
                self.assertEqual(code, 0)
                self.assertIn(("rev-parse", "--verify", "--end-of-options", revision + "^{commit}"), self.git_calls)


def passing_attestation(attestation="src000000001", commit=OLDER, utc="2026-12-20T00:00:00Z", host=HOST, extra=()):
    """Ledger records of one earlier local attestation in which every required recipe passed."""
    names = ["remote-heavy", *extra, *attest.LINT_SET, *attest.MACOS_RECIPES]
    return [{"commit": commit, "recipe": name, "invocation": None, "runner": "local", "summary": [],
             "exit": 0, "utc": utc, "attestation": attestation, **({"host": host} if host else {})}
            for name in names]


def record_of(records, recipe):
    return next(r for r in records if r["recipe"] == recipe)


def reused(records):
    return {r["recipe"] for r in records if r["runner"] == "reused"}


ELIGIBLE = {"remote-heavy", "macos-rust", "macos-lint", "clippy", "fmt-check-rust", "ci-runtime-spec"}
LEDGER_ONLY = {OLDER: ["docs/attestations/omp2.jsonl"]}  # what a commit that records an attestation changes


class LatestAttempts(Harness):
    def test_main_uses_the_last_attempt_in_both_orders(self):
        for exits, expected in (((0, 1), 1), ((1, 0), 0)):
            with self.subTest(exits=exits):
                results = [{"recipe": "clippy", "invocation": None, "summary": [], "exit": code,
                            "utc": f"2026-12-25T00:00:0{i}Z", "log": "unused.log"}
                           for i, code in enumerate(exits)]
                with mock.patch.object(attest, "required_recipes", return_value=[["clippy"]]), \
                        mock.patch.object(attest, "run", return_value=results):
                    code, _ = self.go(["--local", "--no-reuse"], FakeRun())
                self.assertEqual(code, expected, self.out)
                self.assertIn(f"{'PASS' if expected == 0 else 'FAIL'} clippy", self.out)


class Reuse(Harness):
    """Every case starts from one passing source attestation of OLDER and attests HEAD on Darwin."""

    def attest(self, ledger, argv=("--local",), ancestors=(OLDER,), diffs=LEDGER_ONLY, host=HOST, fake=None):
        self.fake = fake or FakeRun()
        return self.go(list(argv), self.fake, ledger=ledger, ancestors=ancestors, diffs=diffs, host=host, macos=True)

    def test_an_ancestor_with_only_the_attestation_ledger_changed_is_reused(self):
        code, recs = self.attest(passing_attestation())
        self.assertEqual(code, 0)
        self.assertEqual(reused(recs), ELIGIBLE)
        self.assertEqual(set(attest.REUSE_RECIPES), ELIGIBLE)
        for name in ("clippy", "fmt-check-rust", "ci-runtime-spec", "macos-lint", "macos-rust", "remote-heavy-local"):
            self.assertNotIn(["just", name], self.fake.cmds)

    def test_a_non_markdown_docs_change_is_reused(self):
        _, recs = self.attest(passing_attestation(),
                              diffs={OLDER: ["docs/adr/x.json", "docs/research/table.tsv", "docs/attestations/omp2.jsonl"]})
        self.assertEqual(reused(recs), ELIGIBLE)

    def test_a_docs_markdown_change_blocks_reuse(self):
        # crates/tools/build.rs embeds every docs *.md into omp-tools.
        for path in ("docs/adr/0084-placement.md", "docs/BRANCH_PROTECTION.md", "docs/a/b/c/deep.md"):
            with self.subTest(path=path):
                _, recs = self.attest(passing_attestation(), diffs={OLDER: ["docs/attestations/omp2.jsonl", path]})
                self.assertEqual(reused(recs), set())
                self.ledger.unlink()

    def test_a_docs_py_change_blocks_reuse(self):
        # macos-rust's python-examples step checks docs/py.
        for path in ("docs/py/examples/devices.py", "docs/py/snippets.json"):
            with self.subTest(path=path):
                _, recs = self.attest(passing_attestation(), diffs={OLDER: [path]})
                self.assertEqual(reused(recs), set())
                self.ledger.unlink()

    def test_the_same_commit_is_reused(self):
        source = passing_attestation(commit=HEAD)
        _, recs = self.attest(source, ancestors=(HEAD,), diffs={HEAD: []})
        self.assertEqual(reused(recs), ELIGIBLE)

    def test_non_ancestor_blocks_reuse(self):
        code, recs = self.attest(passing_attestation(), ancestors=())
        self.assertEqual(code, 0)
        self.assertEqual(reused(recs), set())
        self.assertIn(["just", "clippy"], self.fake.cmds)

    def test_failed_source_blocks_reuse(self):
        source = passing_attestation()
        record_of(source, "clippy")["exit"] = 1
        _, recs = self.attest(source)
        self.assertNotIn("clippy", reused(recs))
        self.assertIn(["just", "clippy"], self.fake.cmds)

    def test_source_from_an_attestation_with_a_failing_record_blocks_reuse(self):
        source = passing_attestation()
        record_of(source, "adr-seals")["exit"] = 1  # clippy's own record passed
        _, recs = self.attest(source)
        self.assertEqual(reused(recs), set())

    def test_source_from_an_attestation_missing_a_required_recipe_blocks_reuse(self):
        source = [r for r in passing_attestation() if r["recipe"] != "check-e2e-wiring"]
        _, recs = self.attest(source)
        self.assertEqual(reused(recs), set())

    def test_source_from_an_attestation_with_a_subset_scope_record_blocks_reuse(self):
        source = passing_attestation()
        record_of(source, "adr-seals")["scope"] = "subset"  # a peer; clippy's own record has no scope
        _, recs = self.attest(source)
        self.assertEqual(reused(recs), set())
        _, recs = self.attest([{**r, "scope": "full"} for r in passing_attestation()])
        self.assertEqual(reused(recs), ELIGIBLE)

    def test_buildbuddy_runner_source_blocks_reuse(self):
        source = passing_attestation()
        record_of(source, "clippy").update(runner="buildbuddy", invocation=URL)
        _, recs = self.attest(source)
        self.assertEqual(reused(recs), ELIGIBLE - {"clippy"})

    def test_a_source_whose_commit_is_not_a_full_commit_id_is_skipped(self):
        for bad in ("a" * 39, "a" * 41, "A" * 40, "HEAD", "--output=/tmp/x", "a" * 40 + "\n"):
            with self.subTest(commit=bad):  # git would be told it is an ancestor with a docs-only diff
                _, recs = self.attest(passing_attestation(commit=bad), ancestors=(bad,), diffs={bad: LEDGER_ONLY[OLDER]})
                self.assertEqual(reused(recs), set())
                self.ledger.unlink()

    def test_reused_source_blocks_reuse_so_records_do_not_chain(self):
        origin = {"attestation": "older0000001", "commit": "d" * 40, "utc": "2026-12-01T00:00:00Z"}
        for runner in ("reused", "local"):  # the `reused_from` field alone is enough to refuse
            with self.subTest(runner=runner):
                source = passing_attestation()
                record_of(source, "clippy").update(runner=runner, reused_from=origin)
                _, recs = self.attest(source)
                self.assertEqual(reused(recs), ELIGIBLE - {"clippy"})
                self.ledger.unlink()

    def test_a_crates_change_blocks_reuse(self):
        _, recs = self.attest(passing_attestation(), diffs={OLDER: ["docs/attestations/omp2.jsonl", "crates/app/src/main.rs"]})
        self.assertEqual(reused(recs), set())

    def test_a_justfile_change_blocks_reuse(self):
        _, recs = self.attest(passing_attestation(), diffs={OLDER: ["justfile"]})
        self.assertEqual(reused(recs), set())

    def test_a_cargo_lock_change_blocks_reuse(self):
        _, recs = self.attest(passing_attestation(), diffs={OLDER: ["Cargo.lock"]})
        self.assertEqual(reused(recs), set())

    def test_an_unreadable_diff_blocks_reuse(self):
        _, recs = self.attest(passing_attestation(), diffs={})
        self.assertEqual(reused(recs), set())

    def test_different_host_blocks_reuse(self):
        for field, value in (("machine", "mac-2"), ("os", "macOS 15.3"), ("rustc", "rustc 1.92.0-nightly")):
            with self.subTest(field=field):
                _, recs = self.attest(passing_attestation(host={**HOST, field: value}))
                self.assertEqual(reused(recs), set())
                self.ledger.unlink()

    def test_source_without_host_blocks_reuse(self):
        _, recs = self.attest(passing_attestation(host=None))
        self.assertEqual(reused(recs), set())

    def test_an_unknown_current_host_blocks_reuse(self):
        unknown = {**HOST, "rustc": None}
        _, recs = self.attest(passing_attestation(host=unknown), host=unknown)
        self.assertEqual(reused(recs), set())

    def test_ineligible_recipe_adr_seals_is_never_reused(self):
        _, recs = self.attest(passing_attestation())
        for name in set(attest.LINT_SET) - ELIGIBLE:
            self.assertEqual(record_of(recs, name)["runner"], "local", name)
            self.assertIn(["just", name], self.fake.cmds)
        self.assertIn(["just", "adr-seals"], self.fake.cmds)

    def test_remote_plain_test_is_never_reused(self):
        plain = "remote-plain-test omp-core"
        with mock.patch.dict(os.environ, {"ATTEST_PLAIN_CRATES": "omp-core"}):
            _, recs = self.attest(passing_attestation(extra=[plain]))
        self.assertEqual(reused(recs), ELIGIBLE)
        self.assertEqual(record_of(recs, plain)["runner"], "local")
        self.assertIn(["just", "remote-plain-test", "omp-core"], self.fake.cmds)

    def test_a_recipe_sent_to_buildbuddy_is_run_there_not_reused(self):
        code, recs = self.attest(passing_attestation(), argv=("--local", "--remote-recipes", "clippy"))
        self.assertEqual(code, 0)
        self.assertEqual(record_of(recs, "clippy")["runner"], "buildbuddy")
        self.assertIn(["just", "remote", "clippy"], self.fake.cmds)

    def test_no_reuse_flag_disables_reuse(self):
        code, recs = self.attest(passing_attestation(), argv=("--local", "--no-reuse"))
        self.assertEqual(code, 0)
        self.assertEqual(reused(recs), set())
        self.assertIn(["just", "remote-heavy-local"], self.fake.cmds)
        self.assertIn(["just", "macos-rust"], self.fake.cmds)

    def test_newest_eligible_source_is_chosen(self):
        ledger = [
            *passing_attestation("old000000001", OLDER, "2026-12-10T00:00:00Z"),
            *passing_attestation("mid000000002", MIDDLE, "2026-12-20T00:00:00Z"),
            *passing_attestation("new000000003", "e" * 40, "2026-12-24T00:00:00Z"),  # not an ancestor
        ]
        _, recs = self.attest(ledger, ancestors=(OLDER, MIDDLE), diffs={OLDER: ["docs/a.json"], MIDDLE: []})
        self.assertEqual(reused(recs), ELIGIBLE)
        for name in ELIGIBLE:
            self.assertEqual(record_of(recs, name)["reused_from"],
                             {"attestation": "mid000000002", "commit": MIDDLE, "utc": "2026-12-20T00:00:00Z"})

    def test_reused_record_shape_and_console_line(self):
        many = [f"docs/audits/{n:04}.json" for n in range(40)]
        code, recs = self.attest(passing_attestation(), diffs={OLDER: many})
        rec = record_of(recs, "clippy")
        self.assertEqual(code, 0)
        self.assertEqual(set(rec), {"commit", "recipe", "invocation", "runner", "exit", "reused_from",
                                    "summary", "utc", "attestation", "host"})
        self.assertEqual(rec["commit"], HEAD)
        self.assertEqual(rec["runner"], "reused")
        self.assertEqual(rec["exit"], 0)
        self.assertIsNone(rec["invocation"])
        self.assertEqual(rec["reused_from"],
                         {"attestation": "src000000001", "commit": OLDER, "utc": "2026-12-20T00:00:00Z"})
        self.assertEqual(rec["host"], HOST)
        self.assertEqual(rec["attestation"], record_of(recs, "adr-seals")["attestation"])
        self.assertNotEqual(rec["attestation"], "src000000001")
        self.assertEqual(len(rec["summary"]), 1)
        self.assertIn("src000000001", rec["summary"][0])
        self.assertIn("docs/audits/0000.json", rec["summary"][0])
        self.assertIn("(+35 more)", rec["summary"][0])
        self.assertLessEqual(len(rec["summary"][0]), attest.REUSE_SUMMARY_CHARS)
        self.assertIn(f"REUSED clippy from src000000001 at {OLDER[:10]}\n", self.out)
        self.assertNotIn("PASS clippy", self.out)
        self.assertIn("PASS adr-seals", self.out)

    def test_a_fresh_local_record_carries_the_host_and_a_buildbuddy_record_does_not(self):
        _, recs = self.attest([], argv=("--local", "--remote-recipes", "remote-heavy"))
        self.assertEqual(record_of(recs, "clippy")["host"], HOST)
        self.assertNotIn("host", record_of(recs, "remote-heavy"))
        self.assertNotIn("reused_from", record_of(recs, "clippy"))


class LocalSpeedups(Harness):
    """The environment attest-local gives each recipe."""

    def run_darwin(self, argv, ledger=(), exits=None, environ=None, **kw):
        self.fake = FakeRun(exits=exits)
        attest.REMOTE_RECIPES = set()  # main() keeps the last value when the flag is absent
        with mock.patch.dict(os.environ, {"HOME": "/home/tester", **(environ or {})}):
            for key in ("CARGO_TARGET_DIR", *attest.INCREMENTAL_ENV, *(() if environ else (attest.WORKSPACE_DONE_ENV,))):
                os.environ.pop(key, None)
            return self.go(argv, self.fake, ledger=ledger, macos=True, **kw)

    def has_done(self):
        return {name for name, env in self.fake.envs.items() if env[attest.WORKSPACE_DONE_ENV] != "0"}

    def test_workspace_done_is_set_for_macos_rust_when_remote_heavy_ran_fresh_and_passed(self):
        code, _ = self.run_darwin(["--local"])
        self.assertEqual(code, 0)
        self.assertEqual(self.fake.envs["macos-rust"][attest.WORKSPACE_DONE_ENV], "1")
        self.assertEqual(self.has_done(), {"macos-rust"})

    def test_a_macos_rust_record_that_skipped_the_workspace_blocks_says_so(self):
        _, recs = self.run_darwin(["--local"])
        rec = record_of(recs, "macos-rust")
        self.assertEqual(rec["workspace_skipped_for"], {"recipe": "remote-heavy", "attestation": rec["attestation"]})
        self.assertEqual([r["recipe"] for r in recs if "workspace_skipped_for" in r], ["macos-rust"])
        line = next(l for l in self.out.splitlines() if l.startswith("PASS macos-rust"))
        self.assertIn("workspace tests and doctests skipped: remote-heavy ran them in attestation "
                      + rec["attestation"], line)
        self.ledger.unlink()
        _, recs = self.run_darwin(["--local"], exits={"remote-heavy-local": 1})
        self.assertFalse(any("workspace_skipped_for" in r for r in recs))
        self.assertNotIn("skipped", self.out)

    def test_workspace_done_is_not_set_when_remote_heavy_was_reused(self):
        source = passing_attestation()
        record_of(source, "macos-rust")["host"] = {**HOST, "machine": "mac-2"}  # so macos-rust itself runs
        _, recs = self.run_darwin(["--local"], ledger=source, ancestors=(OLDER,), diffs=LEDGER_ONLY)
        self.assertEqual(record_of(recs, "remote-heavy")["runner"], "reused")
        self.assertEqual(record_of(recs, "macos-rust")["runner"], "local")
        self.assertEqual(self.has_done(), set())

    def test_workspace_done_is_not_set_when_remote_heavy_failed(self):
        code, _ = self.run_darwin(["--local"], exits={"remote-heavy-local": 1})
        self.assertEqual(code, 1)
        self.assertIn(["just", "macos-rust"], self.fake.cmds)
        self.assertEqual(self.has_done(), set())

    def test_workspace_done_is_not_set_when_remote_heavy_ran_on_buildbuddy(self):
        self.run_darwin(["--local", "--remote-recipes", "remote-heavy"])
        self.assertEqual(self.has_done(), set())
        self.run_darwin([])
        self.assertEqual(self.has_done(), set())

    def test_an_inherited_workspace_done_variable_is_overwritten(self):
        self.run_darwin(["--local"], exits={"remote-heavy-local": 1}, environ={attest.WORKSPACE_DONE_ENV: "1"})
        self.assertEqual(self.has_done(), set())

    def test_inherited_selection_variables_are_overwritten_for_every_recipe(self):
        inherited = {"AFFECTED_SCOPE": "subset", "AFFECTED_ARGS": "-p omp-core", "AFFECTED_DOC_ARGS": "-p omp-core"}
        self.run_darwin(["--local", "--remote-recipes", "clippy"], environ=inherited)
        self.assertIn("clippy", self.fake.envs)
        self.assertIn("macos-rust", self.fake.envs)
        for name, env in self.fake.envs.items():
            self.assertEqual({k: env.get(k) for k in inherited},
                             {"AFFECTED_SCOPE": "full", "AFFECTED_ARGS": "", "AFFECTED_DOC_ARGS": ""}, name)

    def test_every_selection_variable_the_macos_objective_reads_is_always_set(self):
        script = (ROOT / "scripts" / "ci-macos-objective.sh").read_text()
        names = set(re.findall(r"\bAFFECTED_[A-Z0-9_]+", script))
        self.assertIn("AFFECTED_SCOPE", names)
        self.assertLessEqual(names, attest.ALWAYS_SET_ENV)
        self.assertLessEqual(names, set(attest.FULL_SCOPE_ENV))

    def test_macos_lint_gets_the_shared_clippy_target_dir(self):
        self.run_darwin(["--local"])
        shared = "/home/tester/.cache/omp-target-clippy"
        self.assertEqual(self.fake.envs["macos-lint"]["CARGO_TARGET_DIR"], shared)
        self.assertEqual({n for n, env in self.fake.envs.items() if "CARGO_TARGET_DIR" in env}, {"macos-lint"})
        self.run_darwin([])  # macos-lint is local in BuildBuddy mode too
        self.assertEqual(self.fake.envs["macos-lint"]["CARGO_TARGET_DIR"], shared)
        justfile = (ROOT / "justfile").read_text()
        clippy = justfile.split("\nclippy:\n", 1)[1].split("\n\n", 1)[0]
        heavy_local = justfile.split("\nremote-heavy-local:\n", 1)[1].split("\n\n", 1)[0]
        self.assertEqual(clippy.strip(),
                         'CARGO_TARGET_DIR="$HOME/.cache/omp-target-clippy" cargo clippy --workspace --all-targets --locked')
        self.assertEqual(heavy_local.count('CARGO_TARGET_DIR="$HOME/.cache/omp-target-clippy" cargo clippy '), 2)
        self.assertEqual(heavy_local.count("cargo clippy "), 2)

    def test_incremental_env_vars_are_set_only_for_local_recipes(self):
        def incremental():
            return {n for n, env in self.fake.envs.items() if any(k in env for k in attest.INCREMENTAL_ENV)}

        self.run_darwin(["--local", "--remote-recipes", "remote-heavy,clippy"])
        ran = set(self.fake.envs)
        self.assertEqual(incremental(), ran - {"remote-heavy", "clippy"})
        self.assertIn("macos-rust", incremental())
        for key in attest.INCREMENTAL_ENV:
            self.assertEqual(self.fake.envs["fmt-check-rust"][key], "true")
        self.run_darwin(["--local"])
        self.assertEqual(incremental(), set(self.fake.envs))
        self.assertIn("remote-heavy-local", incremental())
        self.run_darwin([])  # BuildBuddy mode: nothing changes, the local macOS recipes included
        self.assertEqual(incremental(), set())


class Dotenv(Harness):
    """A local `.just.local.env` never changes what an attested recipe sees."""

    def test_every_just_run_disables_the_local_env_file(self):
        fake = FakeRun()
        self.go(["--local", "--remote-recipes", "clippy"], fake, macos=True)
        self.assertIn(["just", "--no-dotenv", "remote", "clippy"], fake.raw)
        self.assertIn(["just", "--no-dotenv", "remote-heavy-local"], fake.raw)
        for cmd in fake.raw:
            self.assertEqual(cmd[:2], ["just", "--no-dotenv"], cmd)
        self.assertEqual({env["JUST_NO_DOTENV"] for env in fake.envs.values()}, {"true"})

    def test_keys_of_the_local_env_file_are_removed_from_every_recipe_environment(self):
        env_file = pathlib.Path(self.tmp.name) / ".just.local.env"
        env_file.write_text(
            "# local opt-in\nRUSTFLAGS=-Dwarnings\nexport CARGO_TARGET_DIR=/from-env-file\n"
            "CARGO_PROFILE_DEV_INCREMENTAL=false\nOMP_ATTEST_WORKSPACE_DONE=1\nNOT_IN_THE_ENVIRONMENT=x\n")
        # What `just attest-local` leaves in this script's environment, plus one variable of the user's own.
        loaded = {"RUSTFLAGS": "-Dwarnings", "CARGO_TARGET_DIR": "/from-env-file", "HOME": "/home/tester",
                  "CARGO_PROFILE_DEV_INCREMENTAL": "false", "OMP_ATTEST_WORKSPACE_DONE": "1", "KEPT": "mine"}
        fake = FakeRun(exits={"remote-heavy-local": 1})
        with mock.patch.dict(os.environ, loaded):
            self.go(["--local", "--remote-recipes", "clippy"], fake, macos=True, env_file=env_file)
            self.assertEqual({name for name, env in fake.envs.items() if "RUSTFLAGS" in env}, set())
            self.assertEqual({env["KEPT"] for env in fake.envs.values()}, {"mine"})
            # The variables attest-local sets itself carry its values, never the file's.
            self.assertEqual({name: env["CARGO_TARGET_DIR"] for name, env in fake.envs.items() if "CARGO_TARGET_DIR" in env},
                             {"macos-lint": "/home/tester/.cache/omp-target-clippy"})
            self.assertEqual({name: env.get("CARGO_PROFILE_DEV_INCREMENTAL") for name, env in fake.envs.items()},
                             {name: None if name == "clippy" else "true" for name in fake.envs})
            self.assertEqual({env[attest.WORKSPACE_DONE_ENV] for env in fake.envs.values()}, {"0"})
            self.assertIn(f"attest-local: {env_file} is ignored; removed from every recipe's environment: "
                          "CARGO_PROFILE_DEV_INCREMENTAL, CARGO_TARGET_DIR, RUSTFLAGS\n", self.out)
            self.ledger.unlink()
            self.go(["--local"], fake, macos=True)  # no env file: the user's own variables pass through
            self.assertEqual({env["RUSTFLAGS"] for env in fake.envs.values()}, {"-Dwarnings"})
            self.assertNotIn("is ignored", self.out)

    def test_the_local_env_file_is_the_first_one_from_the_working_directory_upwards(self):
        top = pathlib.Path(self.tmp.name).resolve()
        (top / "repo" / "inner").mkdir(parents=True)
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(top / "repo" / "inner")
        (top / ".just.local.env").write_text("A=1\n")
        self.assertEqual(attest.local_env_file(), top / ".just.local.env")
        (top / "repo" / ".just.local.env").write_text("export B = 2\n# C=3\n\nnot a line\n  D=4\n")
        self.assertEqual(attest.local_env_file(), top / "repo" / ".just.local.env")
        self.assertEqual(attest.env_file_keys(attest.local_env_file()), {"B", "D"})

    @unittest.skipUnless(shutil.which("just"), "just is not installed")
    def test_a_real_env_file_does_not_reach_a_recipe_attest_local_runs(self):
        setting = 'set dotenv-filename := ".just.local.env"'
        self.assertIn(f"\n{setting}\n", (ROOT / "justfile").read_text())
        tmp = pathlib.Path(self.tmp.name)
        (tmp / "justfile").write_text(
            setting + '\nshow:\n    @echo "done=${OMP_ATTEST_WORKSPACE_DONE:-unset} target=${CARGO_TARGET_DIR:-unset}"\n'
            "nested:\n    @just show\n")
        (tmp / ".just.local.env").write_text("OMP_ATTEST_WORKSPACE_DONE=1\nCARGO_TARGET_DIR=/from-env-file\n")
        plain = {k: v for k, v in os.environ.items()
                 if k not in (attest.WORKSPACE_DONE_ENV, "CARGO_TARGET_DIR") and not k.startswith("JUST_")}

        def show(cmd, recipe, env):
            done = subprocess.run([*cmd, recipe], cwd=tmp, env=env, capture_output=True, text=True)
            self.assertEqual(done.returncode, 0, done.stderr)
            return done.stdout.strip()

        self.assertEqual(show(["just"], "show", plain), "done=1 target=/from-env-file", "the file is live")
        with mock.patch.dict(os.environ, plain, clear=True):
            refused = attest.recipe_env(["macos-rust"])
            allowed = attest.recipe_env(["macos-rust"], workspace_done=True)
        for recipe in ("show", "nested"):  # `nested` starts its own `just`, without the flag
            self.assertEqual(show(attest.JUST, recipe, refused), "done=0 target=unset", recipe)
        self.assertEqual(show(attest.JUST, "show", allowed), "done=1 target=unset")
        self.assertEqual(show(attest.JUST, "show", plain), "done=unset target=unset", "the flag alone is enough")


class Objective(unittest.TestCase):
    """scripts/ci-macos-objective.sh rust, with cargo, python3, git and the ssh fixture stubbed."""

    WORKSPACE = "cargo nextest run --profile ci --workspace --exclude omp-e2e --locked"
    DOCTESTS = "cargo test --doc --workspace --exclude omp-e2e --locked"
    SKIPPED = "Skipping the workspace tests and doctests: they ran in remote-heavy-local of the same attestation"

    def rust(self, **env):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = pathlib.Path(tmp.name)
        (root / "scripts").mkdir()
        (root / "bin").mkdir()
        shutil.copy(ROOT / "scripts" / "ci-macos-objective.sh", root / "scripts")
        stubs = {"scripts/ssh-loopback-fixture.sh": 'echo "fixture $*"', "bin/cargo": 'echo "cargo $*"',
                 "bin/python3": 'echo "python3 $*"', "bin/git": "echo tree"}
        for name, body in stubs.items():
            (root / name).write_text(f"#!/bin/sh\n{body}\n")
            (root / name).chmod(0o755)
        done = subprocess.run(["bash", "scripts/ci-macos-objective.sh", "rust"], cwd=root, capture_output=True,
                              text=True, env={"PATH": f"{root / 'bin'}:/usr/bin:/bin", **env})
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout.splitlines()

    def test_the_skip_drops_only_the_workspace_tests_and_doctests(self):
        full = self.rust()
        at = full.index(self.WORKSPACE)
        self.assertEqual(full[at + 1], self.DOCTESTS)
        self.assertEqual(self.rust(OMP_ATTEST_WORKSPACE_DONE="1"), [*full[:at], self.SKIPPED, *full[at + 2:]])
        self.assertEqual(len(full), 10)

    def test_github_actions_ignores_the_skip(self):
        full = self.rust(GITHUB_ACTIONS="true")
        self.assertIn(self.WORKSPACE, full)
        self.assertEqual(self.rust(GITHUB_ACTIONS="true", OMP_ATTEST_WORKSPACE_DONE="1"), full)

    def test_any_other_value_runs_the_workspace_blocks(self):
        full = self.rust()
        for value in ("0", "", "true"):
            self.assertEqual(self.rust(OMP_ATTEST_WORKSPACE_DONE=value), full, value)


class Helpers(unittest.TestCase):
    def test_only_docs_files_that_are_neither_markdown_nor_under_docs_py_have_no_effect(self):
        for path in ("docs/attestations/omp2.jsonl", "docs/adr/x.json", "docs/x", "docs/python/a.txt",
                     "docs/notes.md.bak", "docs/pyx/a.json"):
            self.assertTrue(attest.no_effect(path), path)
        for path in ("docs/adr/0001.md", "docs/README.md", "docs/a/b/c.md", "docs/x.MD", "docs/py/a.json",
                     "docs/py/00-overview.md", "docs/PY/a.json", "docsx/a.json", "crates/docs/a.json", "docs",
                     "Docs/a.json", "justfile", "Cargo.lock", "AGENTS.md"):
            self.assertFalse(attest.no_effect(path), path)

    @unittest.skipUnless(shutil.which("git"), "git is not installed")
    def test_git_helpers_against_a_real_repository(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        repo = pathlib.Path(tmp.name)
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}

        def git(*args):
            return subprocess.run(
                ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.hooksPath=/dev/null",
                 "-c", "commit.gpgsign=false", *args],
                cwd=repo, env=env, check=True, capture_output=True, text=True).stdout.strip()

        def commit(message):
            git("add", "-A")
            git("commit", "-q", "-m", message)
            return git("rev-parse", "HEAD")

        git("init", "-q", "-b", "main")
        (repo / "crates").mkdir()
        (repo / "docs").mkdir()
        (repo / "crates" / "guide.md").write_text("a guide long enough for rename detection\n" * 5)
        first = commit("first")
        (repo / "docs" / "note.md").write_text("note\n")
        docs_only = commit("docs only")
        git("mv", "crates/guide.md", "docs/guide.md")
        moved = commit("move a crate file under docs")

        cwd = os.getcwd()
        self.addCleanup(os.chdir, cwd)
        os.chdir(repo)
        with mock.patch.dict(os.environ, env, clear=True):
            self.assertTrue(attest.is_ancestor(first, docs_only))
            self.assertTrue(attest.is_ancestor(docs_only, docs_only))
            self.assertFalse(attest.is_ancestor(moved, first), "a descendant is not an ancestor")
            self.assertFalse(attest.is_ancestor("f" * 40, moved), "an unknown commit is not an ancestor")
            self.assertEqual(attest.changed_paths(first, docs_only), ["docs/note.md"])
            self.assertEqual(attest.changed_paths(docs_only, docs_only), [])
            self.assertEqual(sorted(attest.changed_paths(docs_only, moved)), ["crates/guide.md", "docs/guide.md"],
                             "a rename out of crates/ must list the old name")
            self.assertIsNone(attest.changed_paths("f" * 40, moved))
            # A value that looks like an option is read as a revision, never as an option.
            self.assertIsNone(attest.changed_paths("--output=leak", moved))
            self.assertFalse((repo / "leak").exists())


@unittest.skipUnless(shutil.which("git"), "git is not installed")
class CheckPush(unittest.TestCase):
    """`--check-push`, run the way the pre-push hook runs it, in a throwaway repository with real git.

    `self.code` is the commit under attestation. `record` commits ledger lines and nothing else.
    A repository whose ledger holds one good attestation of `self.code` passes every later
    ledger-only tip, so a test that expects a failure never records a good one first.
    """

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo = pathlib.Path(tmp.name)
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        self.git("init", "-q", "-b", "omp2")
        self.code = self.change("pub fn f() {}\n")

    def git(self, *args):
        return subprocess.run(
            ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.hooksPath=/dev/null",
             "-c", "commit.gpgsign=false", *args],
            cwd=self.repo, env=self.env, check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)
        return self.git("rev-parse", "HEAD")

    def change(self, text, path="crates/lib.rs"):
        """Commit a change to a file that is not the ledger; returns the commit."""
        (self.repo / path).parent.mkdir(parents=True, exist_ok=True)
        (self.repo / path).write_text(text)
        return self.commit(f"change {path}")

    def write_ledger(self, records, raw=""):
        ledger = self.repo / attest.LEDGER_PATH
        ledger.parent.mkdir(parents=True, exist_ok=True)
        with ledger.open("a") as out:
            out.write(raw + "".join(json.dumps(r) + "\n" for r in records))

    def record(self, records, raw=""):
        """Append `records` to the ledger and commit that file alone; returns the new tip."""
        self.write_ledger(records, raw)
        return self.commit("record")

    def check(self, rev):
        done = subprocess.run([sys.executable, str(ROOT / "scripts" / "attest-local.py"), "--check-push", rev],
                              cwd=self.repo, env=self.env, capture_output=True, text=True)
        out = done.stdout + done.stderr
        self.assertNotIn("Traceback", out)
        self.assertIn(done.returncode, (0, 1), out)
        return done.returncode, out

    def passes(self, tip):
        code, out = self.check(tip)
        self.assertEqual(code, 0, out)
        return out

    def refused(self, records, reason):
        """Record `records` on a new ledger-only tip; the check must fail and say `reason`."""
        code, out = self.check(self.record(records))
        self.assertEqual(code, 1, out)
        self.assertIn(reason, out)

    def test_a_tip_that_only_adds_the_ledger_passes(self):
        tip = self.record(passing_attestation("good00000001", commit=self.code), raw="not json\n[1, 2]\n\n")
        self.assertIn(f"attestation good00000001 of {self.code}", self.passes(tip))
        self.passes("omp2")  # a branch name resolves to its commit
        code, out = self.check(self.code)  # the ledger is read from the pushed commit's own tree
        self.assertEqual(code, 1, out)
        self.assertIn("is not in the tree of", out)
        # The usual chain: the commit that records one attestation is the next one attested.
        second = self.record(passing_attestation("good00000002", commit=tip, utc="2026-12-21T00:00:00Z"))
        self.assertIn(f"attestation good00000002 of {tip}", self.passes(second))

    def test_a_failed_attempt_then_a_passing_retry_in_the_same_attestation_passes(self):
        records = passing_attestation("retry0000001", commit=self.code)
        heavy = record_of(records, "remote-heavy")
        heavy.pop("host")
        heavy.update(runner="buildbuddy", invocation=URL)
        never_started = {**heavy, "exit": 1, "invocation": None, "utc": "2026-12-19T23:00:00Z"}
        self.passes(self.record([never_started, *records]))

    def test_a_failed_attestation_then_a_later_full_attestation_passes(self):
        failed = passing_attestation("failed000001", commit=self.code)
        record_of(failed, "clippy")["exit"] = 101
        tip = self.record(failed)
        code, out = self.check(tip)
        self.assertEqual(code, 1, out)
        self.assertIn("attestation failed000001: it has no passing record of clippy (exit 101)", out)
        # The same commit attested again, and the failure record commit attested: either proves its tip.
        again = self.record(passing_attestation("again0000001", commit=self.code, utc="2026-12-21T00:00:00Z"))
        self.assertIn("attestation again0000001", self.passes(again))
        later = self.record(passing_attestation("later0000001", commit=again, utc="2026-12-22T00:00:00Z"))
        self.assertIn("attestation later0000001", self.passes(later))

    def test_a_tip_that_touches_any_other_path_fails(self):
        self.write_ledger(passing_attestation(commit=self.code))
        (self.repo / "docs" / "notes.json").write_text("{}\n")  # reuse accepts this path; a push does not
        code, out = self.check(self.commit("record and one more file"))
        self.assertEqual(code, 1, out)
        self.assertIn(f"outside {attest.LEDGER_PATH}: docs/notes.json", out)
        code, out = self.check(self.change("pub fn g() {}\n"))  # a later commit on top of the records
        self.assertEqual(code, 1, out)
        self.assertIn("crates/lib.rs, docs/notes.json", out)

    def test_a_passing_attempt_then_a_failed_retry_in_the_same_attestation_fails(self):
        records = passing_attestation("retryfailed1", commit=self.code)
        failed = {**record_of(records, "clippy"), "exit": 1}
        self.refused([*records, failed], "it has no passing record of clippy (exit 1)")

    def test_fresh_records_with_mixed_hosts_fail(self):
        records = passing_attestation("mixedhosts01", commit=self.code)
        record_of(records, "clippy")["host"] = {**HOST, "machine": "another-machine"}
        self.refused(records, "fresh records name more than one host")

    def test_a_missing_recipe_fails(self):
        for name in ("remote-heavy", "adr-seals", "macos-lint", "macos-rust"):
            with self.subTest(recipe=name):
                records = [r for r in passing_attestation(f"no-{name}", commit=self.code) if r["recipe"] != name]
                self.refused(records, f"attestation no-{name}: it has no record of {name}")

    def test_an_attestation_made_off_darwin_fails_on_every_host(self):
        linux = [r for r in passing_attestation("linux0000001", commit=self.code)
                 if r["recipe"] not in attest.MACOS_RECIPES]
        with mock.patch.object(attest, "macos_host", return_value=False), \
                mock.patch.dict(os.environ, {"ATTEST_PLAIN_CRATES": ""}):
            # Everything a Linux run requires of itself is there, and it is still not enough.
            self.assertEqual({rc[0] for rc in attest.required_recipes()}, {r["recipe"] for r in linux})
            self.assertEqual(attest.records_gap(linux, linux), "it has no record of macos-lint, macos-rust")
        self.refused(linux, "it has no record of macos-lint, macos-rust")

    def test_a_non_zero_exit_fails(self):
        records = passing_attestation("exit00000001", commit=self.code)
        record_of(records, "adr-seals")["exit"] = 1
        self.refused(records, "it has no passing record of adr-seals (exit 1)")
        extra = passing_attestation("exit00000002", commit=self.code, extra=["remote-plain-test omp-core"])
        record_of(extra, "remote-plain-test omp-core")["exit"] = 1  # not in the push set, but this run failed
        self.refused(extra, "it has no passing record of remote-plain-test omp-core (exit 1)")
        not_a_number = passing_attestation("exit00000003", commit=self.code)
        record_of(not_a_number, "clippy")["exit"] = False
        self.refused(not_a_number, "it has no passing record of clippy")

    def test_a_buildbuddy_record_without_an_invocation_url_fails(self):
        def remote(attestation, invocation, runner="buildbuddy"):
            records = passing_attestation(attestation, commit=self.code)
            clippy = record_of(records, "clippy")
            clippy.pop("host")
            clippy.update(invocation=invocation, runner=runner)
            if runner is None:  # a record from before the field existed
                clippy.pop("runner")
            return records

        reason = "it has no passing record of clippy (exit 0 but no invocation URL)"
        self.refused(remote("nourl0000001", None), reason)
        self.refused(remote("nourl0000002", None, runner=None), reason)
        self.refused(remote("nourl0000003", "https://example.invalid/invocation/1"), reason)
        self.passes(self.record(remote("url000000001", URL, runner=None)))

    def test_recipes_split_across_two_attestations_fail(self):
        records = passing_attestation("half0000000a", commit=self.code)
        for r in records[len(records) // 2:]:
            r["attestation"] = "half0000000b"
        code, out = self.check(self.record(records))
        self.assertEqual(code, 1, out)
        self.assertIn("attestation half0000000a: it has no record of", out)
        self.assertIn("attestation half0000000b: it has no record of remote-heavy", out)

    def test_an_attestation_of_a_commit_that_is_not_an_ancestor_fails(self):
        self.git("switch", "-q", "-c", "side")
        side = self.change("pub fn side() {}\n")
        self.git("switch", "-q", "omp2")
        self.refused(passing_attestation(commit=side), f"{side[:10]} is neither")

    def test_a_malformed_or_unknown_attested_commit_fails(self):
        malformed = "which is not a full 40-character commit id"
        cases = [(self.code[:12], malformed), (self.code + "0", malformed), ("HEAD", malformed), (None, malformed),
                 (7, malformed), ("f" * 40, f"{'f' * 40} is not a commit in this repository")]
        for n, (named, reason) in enumerate(cases):
            with self.subTest(named=named):
                self.refused(passing_attestation(f"bad{n:09}", commit=named), reason)
        absent = [{k: v for k, v in r.items() if k != "commit"} for r in passing_attestation("absent000001")]
        self.refused(absent, malformed)

    def test_an_attested_object_id_must_name_a_commit_not_an_annotated_tag_or_tree(self):
        self.git("tag", "-a", "--no-sign", "-m", "tag", "tagged", self.code)
        for n, rev in enumerate(("refs/tags/tagged", self.code + "^{tree}")):
            named = self.git("rev-parse", rev)
            with self.subTest(rev=rev):
                self.refused(passing_attestation(f"object{n:06}", commit=named),
                             f"{named} is not a commit in this repository")

    def test_records_of_one_attestation_that_name_two_commits_fail(self):
        second = self.change("pub fn g() {}\n")
        records = passing_attestation("mixed0000001", commit=second)
        record_of(records, "clippy")["commit"] = self.code
        self.refused(records, "attestation mixed0000001: its records name more than one commit")

    def test_a_record_with_a_scope_other_than_full_fails(self):
        for n, scope in enumerate(("subset", "none", None, "")):
            with self.subTest(scope=scope):
                records = passing_attestation(f"scope{n:07}", commit=self.code)
                record_of(records, "macos-rust")["scope"] = scope
                self.refused(records, f"attestation scope{n:07}: a record has a `scope` other than")
        full = [{**r, "scope": "full"} for r in passing_attestation("scopefull001", commit=self.code)]
        self.passes(self.record(full))

    def test_a_reused_record_needs_its_source_record_in_the_same_ledger(self):
        source = passing_attestation("src000000001", commit=self.code)
        self.record(source)
        work = self.change("pub fn g() {}\n")  # so the source attestation itself does not prove the tips below

        def reusing(identity, **named):
            records = passing_attestation(identity, commit=work, utc="2026-12-21T00:00:00Z")
            record_of(records, "clippy").update(runner="reused", reused_from={
                "attestation": "src000000001", "commit": self.code, "utc": "2026-12-20T00:00:00Z", **named})
            return records

        reason = "the reused record of clippy names a source record that is not in the ledger"
        self.refused(reusing("reuse0000001", attestation="gone00000000"), reason)
        self.refused(reusing("reuse0000002", utc="2026-01-01T00:00:00Z"), reason)
        self.refused(reusing("reuse0000003", commit=work), reason)
        no_source = reusing("reuse0000004")
        del record_of(no_source, "clippy")["reused_from"]
        self.refused(no_source, reason)
        self.passes(self.record(reusing("reuse0000005")))

    def test_a_reuse_source_attestation_must_have_full_scope_on_every_record(self):
        work = self.change("pub fn g() {}\n")
        for recipe in ("clippy", "macos-rust"):
            for scope in ("subset", "none", None, ""):
                with self.subTest(recipe=recipe, scope=scope):
                    identity = f"source-{recipe}-{scope!r}"
                    source = passing_attestation(identity, commit=self.code)
                    record_of(source, recipe)["scope"] = scope
                    records = passing_attestation(f"reuse-{identity}", commit=work)
                    record_of(records, "clippy").update(runner="reused", reused_from={
                        k: record_of(source, "clippy")[k] for k in ("attestation", "commit", "utc")})
                    self.refused([*source, *records], "the reused record of clippy names a source record")
        source = passing_attestation("full-source", commit=self.code)
        for record in source:
            record["scope"] = "full"
        records = passing_attestation("full-reuse", commit=work)
        record_of(records, "clippy").update(runner="reused", reused_from={
            k: record_of(source, "clippy")[k] for k in ("attestation", "commit", "utc")})
        self.passes(self.record([*source, *records]))

    def test_a_graft_cannot_make_the_attested_commit_an_ancestor(self):
        attested = self.record(passing_attestation("graft0000001", commit=self.code))
        orphan = self.git("commit-tree", f"{attested}^{{tree}}", "-m", "orphan with the attested tree")
        grafts = pathlib.Path(self.git("rev-parse", "--git-path", "info/grafts"))
        grafts = grafts if grafts.is_absolute() else self.repo / grafts
        grafts.parent.mkdir(parents=True, exist_ok=True)
        grafts.write_text(f"{orphan} {self.code}\n")
        self.git("merge-base", "--is-ancestor", self.code, orphan)  # git itself follows the graft
        code, out = self.check(orphan)
        self.assertEqual(code, 1, out)
        self.assertIn("nor an ancestor", out)

    def test_a_reuse_source_must_come_from_the_host_of_the_fresh_records(self):
        work = self.change("pub fn g() {}\n")
        for identity, host, ok in (("otherhost001", {**HOST, "machine": "mac-2"}, False),
                                   ("samehost0001", HOST, True)):
            with self.subTest(host=host["machine"]):
                source = passing_attestation(identity, commit=self.code, host=host)
                records = passing_attestation(f"r-{identity}", commit=work)
                record_of(records, "clippy").update(runner="reused", reused_from={
                    k: record_of(source, "clippy")[k] for k in ("attestation", "commit", "utc")})
                if ok:
                    self.passes(self.record([*source, *records]))
                else:
                    self.refused([*source, *records], "the reused record of clippy names a source record from another host")

    def test_a_revision_that_is_not_a_commit_fails_and_is_never_read_as_an_option(self):
        self.record(passing_attestation(commit=self.code))
        for rev in ("no-such-branch", "--output=leak", "-h", "", "HEAD^{tree}"):
            with self.subTest(rev=rev):
                code, out = self.check(rev)
                self.assertEqual(code, 1, out)
                self.assertIn("is not a commit in this repository", out)
        self.assertFalse((self.repo / "leak").exists())
        self.passes("HEAD")

    def test_it_needs_no_clean_tree_or_matching_head_and_changes_nothing(self):
        tip = self.record(passing_attestation(commit=self.code))
        later = self.change("later\n", "README")  # HEAD is no longer the pushed commit
        (self.repo / "crates" / "lib.rs").write_text("an uncommitted change\n")
        (self.repo / "untracked.txt").write_text("x\n")
        self.write_ledger([{"attestation": "uncommitted", "recipe": "clippy", "exit": 1}])

        def state():
            files = {str(p.relative_to(self.repo)): p.read_bytes()
                     for p in sorted(self.repo.rglob("*")) if p.is_file() and ".git" not in p.parts}
            return (files, self.git("status", "--porcelain"), self.git("rev-parse", "HEAD"),
                    self.git("for-each-ref"), self.git("stash", "list"))

        before = state()
        self.assertIn(attest.LEDGER_PATH, before[0])
        self.passes(tip)
        code, out = self.check(later)
        self.assertEqual(code, 1, out)
        self.assertIn(f"outside {attest.LEDGER_PATH}: README", out)
        self.assertEqual(state(), before)


if __name__ == "__main__":
    unittest.main()
