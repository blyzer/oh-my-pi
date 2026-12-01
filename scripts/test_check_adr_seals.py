"""Tests for the STATUS.md seal check: the grammar, then the git comparison."""
import importlib.util
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "check-adr-seals.py"
spec = importlib.util.spec_from_file_location("check_adr_seals", SCRIPT)
seals = importlib.util.module_from_spec(spec)
spec.loader.exec_module(seals)

COMMIT = "7667c71f95"


def row(seal, adr="0035"):
    return f"| [{adr}]({adr}-x.md) | Title | Partially implemented | Gap text. {seal} | Owner |\n"


def good(paths="crates/envd/**, tools/lintx/baselines/*.toml", commit=COMMIT):
    return (
        f"Verified: a ratchet run, open, `{commit}`, 2026-11-30; paths: {paths}; "
        "re-check: `gh run view <id> --log`."
    )


class ParseTests(unittest.TestCase):
    def one(self, text):
        found = seals.parse(text)
        self.assertEqual(len(found), 1, found)
        return found[0]

    def test_a_path_seal_parses_its_commit_date_paths_and_recheck(self):
        adr, seal, error = self.one(row(good()))
        self.assertEqual((adr, error), ("0035", None))
        self.assertEqual((seal.commit, seal.date, seal.ci_job), (COMMIT, "2026-11-30", ""))
        self.assertEqual(seal.paths, ("crates/envd/**", "tools/lintx/baselines/*.toml"))
        self.assertIn("gh run view", seal.recheck)

    def test_the_verdict_may_contain_a_semicolon(self):
        text = row(
            "Verified: a job, open (a still has sites; b at zero), `" + COMMIT + "`, 2026-11-30; "
            "paths: ci:Error-formatting ratchet (lintx); re-check: read the log."
        )
        _, seal, error = self.one(text)
        self.assertIsNone(error)
        self.assertEqual(seal.ci_job, "Error-formatting ratchet (lintx)")
        self.assertEqual(seal.paths, ())

    def test_backticks_around_paths_are_ignored(self):
        _, seal, _ = self.one(row(good("`crates/envd/**`, `docs/**`")))
        self.assertEqual(seal.paths, ("crates/envd/**", "docs/**"))

    def test_rows_and_prose_without_a_marker_are_not_seals(self):
        text = (
            "Seals. A row may end with a `Verified:` seal.\n"
            "| [0001](0001-x.md) | T | Implemented | no seal here | - |\n"
            "| ADR | Title | Status | Gap | Owner |\n"
        )
        self.assertEqual(seals.parse(text), [])

    def test_a_seal_missing_a_part_is_malformed_and_says_which_grammar(self):
        broken = {
            "no paths": f"Verified: a, b, `{COMMIT}`, 2026-11-30; re-check: x.",
            "no re-check": f"Verified: a, b, `{COMMIT}`, 2026-11-30; paths: docs/**.",
            "commit not backticked": "Verified: a, b, 7667c71f95, 2026-11-30; paths: docs/**; re-check: x.",
            "no date": f"Verified: a, b, `{COMMIT}`; paths: docs/**; re-check: x.",
            "date not last": f"Verified: a, `{COMMIT}`, 2026-11-30, open; paths: docs/**; re-check: x.",
            "empty path entry": good("docs/**, "),
            "empty ci job": good("ci:"),
        }
        for name, seal in broken.items():
            _, parsed, error = self.one(row(seal))
            self.assertIsNone(parsed, name)
            self.assertTrue(error, name)

    def test_two_cells_carrying_the_marker_are_malformed(self):
        text = f"| [0035](x.md) | T | S | {good()} | {good()} |\n"
        _, parsed, error = self.one(text)
        self.assertIsNone(parsed)
        self.assertIn("more than one cell", error)

    def test_the_checked_in_status_table_has_no_malformed_seal(self):
        text = (ROOT / seals.STATUS).read_text(encoding="utf-8")
        for adr, seal, error in seals.parse(text):
            self.assertIsNone(error, f"ADR {adr}: {error}")


class GitTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.env = {**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"}
        self.git("init", "-q", "-b", "main")

    def git(self, *args):
        done = subprocess.run(["git", *args], cwd=self.root, env=self.env, capture_output=True, text=True)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout.strip()

    def commit(self, files, message="c"):
        for name, text in files.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)
        return self.git("rev-parse", "HEAD")

    def sealed(self, paths):
        first = self.commit({"crates/envd/a.rs": "1", "docs/adr/STATUS.md": ""})
        self.commit({"docs/adr/STATUS.md": row(good(paths, commit=first))}, "seal")
        return first

    def report(self):
        lines, malformed = seals.run(self.root, "HEAD")
        return lines[0], malformed

    def test_current_when_only_files_outside_the_paths_changed_after_the_commit(self):
        self.sealed("crates/envd/**")
        self.commit({"crates/tools/b.rs": "2"})
        line, malformed = self.report()
        self.assertIn("CURRENT", line)
        self.assertEqual(malformed, 0)

    def test_stale_names_the_file_that_changed_under_the_paths(self):
        self.sealed("crates/envd/**")
        self.commit({"crates/envd/deep/c.rs": "3"})
        line, malformed = self.report()
        self.assertIn("STALE", line)
        self.assertIn("crates/envd/deep/c.rs", line)
        self.assertEqual(malformed, 0, "a stale seal must not fail the check")

    def test_double_star_reaches_nested_files_but_not_a_sibling_directory(self):
        self.sealed("crates/envd/**")
        self.commit({"crates/envd-extra/d.rs": "4"})
        self.assertIn("CURRENT", self.report()[0])

    def test_a_single_star_stays_inside_one_directory(self):
        # Plain git pathspecs let `*` cross `/`; the seal grammar means shell-style globs.
        first = self.commit({"docs/top.md": "1", "docs/adr/STATUS.md": ""})
        self.commit({"docs/adr/STATUS.md": row(good("docs/*.md", commit=first))}, "seal")
        self.commit({"docs/sub/deep.md": "2"})
        self.assertIn("CURRENT", self.report()[0])
        self.commit({"docs/new.md": "3"})
        self.assertIn("STALE", self.report()[0])

    def test_unknown_when_the_commit_is_not_in_the_clone(self):
        self.commit({"docs/adr/STATUS.md": row(good(commit="deadbeefdead"))})
        self.assertIn("UNKNOWN", self.report()[0])

    def test_unknown_when_the_commit_is_not_an_ancestor_of_head(self):
        self.commit({"docs/adr/STATUS.md": ""})
        self.git("checkout", "-q", "-b", "side")
        side = self.commit({"crates/envd/x.rs": "x"}, "side")
        self.git("checkout", "-q", "main")
        self.commit({"docs/adr/STATUS.md": row(good(commit=side))}, "seal")
        line, _ = self.report()
        self.assertIn("UNKNOWN", line)
        self.assertIn("not an ancestor", line)

    def test_live_for_a_ci_backed_seal_without_touching_git_history(self):
        self.commit({"docs/adr/STATUS.md": row(good("ci:Some job"))})
        self.assertIn("LIVE", self.report()[0])

    def test_a_malformed_seal_is_the_only_thing_that_fails(self):
        self.commit({"docs/adr/STATUS.md": row("Verified: nope")})
        line, malformed = self.report()
        self.assertIn("MALFORMED", line)
        self.assertEqual(malformed, 1)

    def test_no_sealed_rows_is_not_a_failure(self):
        self.commit({"docs/adr/STATUS.md": "| [0001](a.md) | T | S | g | o |\n"})
        self.assertEqual(seals.run(self.root, "HEAD"), (["no sealed rows"], 0))


if __name__ == "__main__":
    unittest.main()
