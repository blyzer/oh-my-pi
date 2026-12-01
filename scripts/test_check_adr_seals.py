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


def good(paths="crates/envd/**, tools/lintx/baselines/*.toml", commit=COMMIT, tests=""):
    return (
        f"Verified: a ratchet run, open, `{commit}`, 2026-11-30; paths: {paths}; "
        f"{'tests: ' + tests + '; ' if tests else ''}re-check: `gh run view <id> --log`."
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


class TestsFieldParseTests(unittest.TestCase):
    def one(self, tests):
        found = seals.parse(row(good("ci:Job", tests=tests)))
        self.assertEqual(len(found), 1, found)
        return found[0]

    def test_a_seal_without_tests_has_none(self):
        _, seal, error = self.one("")
        self.assertIsNone(error)
        self.assertEqual(seal.tests, ())

    def test_named_tests_parse_in_order_and_ignore_backticks(self):
        _, seal, error = self.one("`crates/a/tests/t.rs::proves_it`, scripts/test_x.py::test_y")
        self.assertIsNone(error)
        self.assertEqual(seal.tests, (("crates/a/tests/t.rs", "proves_it"), ("scripts/test_x.py", "test_y")))

    def test_a_bad_entry_is_malformed(self):
        bad = {
            "no function": "crates/a/t.rs",
            "empty function": "crates/a/t.rs::",
            "function not an identifier": "crates/a/t.rs::a-b",
            "empty entry": "crates/a/t.rs::x, ",
            "absolute path": "/etc/t.rs::x",
            "parent path": "crates/../t.rs::x",
            "unsupported file": "crates/a/t.toml::x",
        }
        for name, tests in bad.items():
            _, seal, error = self.one(tests)
            self.assertIsNone(seal, name)
            self.assertIn("tests:", error, name)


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

    def sealed_tests(self, tests, files):
        first = self.commit({"docs/adr/STATUS.md": "", **files})
        self.commit({"docs/adr/STATUS.md": row(good("ci:Some job", commit=first, tests=tests))}, "seal")

    def test_a_named_rust_test_that_exists_is_found(self):
        self.sealed_tests("crates/x/tests/t.rs::proves_it", {"crates/x/tests/t.rs": "#[test]\nfn proves_it() {}\n"})
        line, failing = self.report()
        self.assertIn("LIVE", line)
        self.assertIn("tests: 1/1 found", line)
        self.assertEqual(failing, 0)

    def test_a_missing_function_or_file_breaks_the_seal_and_fails(self):
        for tests, files in (
            ("crates/x/t.rs::gone", {"crates/x/t.rs": "#[test]\nfn other() {}\n"}),
            ("crates/x/missing.rs::proves_it", {"crates/x/t.rs": "#[test]\nfn proves_it() {}\n"}),
        ):
            with self.subTest(tests=tests):
                self.setUp()
                self.sealed_tests(tests, files)
                line, failing = self.report()
                self.assertIn("BROKEN", line)
                self.assertEqual(failing, 1)

    def test_a_function_without_a_test_attribute_is_not_a_test(self):
        self.sealed_tests("crates/x/t.rs::proves_it", {"crates/x/t.rs": "fn proves_it() {}\n"})
        line, failing = self.report()
        self.assertIn("BROKEN", line)
        self.assertIn("not a test", line)
        self.assertEqual(failing, 1)

    def test_the_attribute_of_the_previous_item_does_not_leak_to_the_next_function(self):
        self.sealed_tests("crates/x/t.rs::proves_it", {"crates/x/t.rs": "#[test]\nfn other() {}\nfn proves_it() {}\n"})
        line, failing = self.report()
        self.assertIn("BROKEN", line)
        self.assertEqual(failing, 1)

    def test_comments_are_never_read_as_attributes(self):
        cases = {
            "commented-out attribute": ("// #[test]\nfn proves_it() {}\n", "BROKEN"),
            "doc comment that mentions one": ("/// run with #[test] later\nfn proves_it() {}\n", "BROKEN"),
            "block comment": ("/* #[test] */\nfn proves_it() {}\n", "BROKEN"),
            "multi-line block comment": ("/*\n * #[test]\n */\nfn proves_it() {}\n", "BROKEN"),
            "a live test with a commented-out ignore": ("#[test]\n// #[ignore]\nfn proves_it() {}\n", "tests: 1/1 found"),
            "a live test with an ignore in a doc comment": ("#[test]\n/// #[ignore] would skip it\nfn proves_it() {}\n", "tests: 1/1 found"),
            "a comment ending in a semicolon between attribute and fn": ("#[test]\n// note;\nfn proves_it() {}\n", "tests: 1/1 found"),
            "a trailing comment on the attribute line": ("#[test] // #[ignore]\nfn proves_it() {}\n", "tests: 1/1 found"),
        }
        for name, (source, expected) in cases.items():
            with self.subTest(name):
                self.setUp()
                self.sealed_tests("crates/x/t.rs::proves_it", {"crates/x/t.rs": source})
                self.assertIn(expected, self.report()[0])

    def test_a_url_in_an_attribute_is_not_cut_as_a_trailing_comment(self):
        # Cutting at the first `//` would drop the `#[test]` that follows the URL on this line.
        source = '#[doc = "https://example.test/x"] #[test]\nfn proves_it() {}\n'
        self.sealed_tests("crates/x/t.rs::proves_it", {"crates/x/t.rs": source})
        self.assertIn("tests: 1/1 found", self.report()[0])

    def test_a_commented_decorator_does_not_skip_a_python_test(self):
        source = "import unittest\n\n\nclass T(unittest.TestCase):\n    # @unittest.skip('later')\n    def test_it(self):\n        pass\n"
        self.sealed_tests("scripts/test_x.py::test_it", {"scripts/test_x.py": source})
        line = self.report()[0]
        self.assertIn("tests: 1/1 found", line)
        self.assertNotIn("ignored or skipped", line)

    def test_a_conditional_or_custom_skip_mark_does_not_hide_a_running_python_test(self):
        for decorator in ("@unittest.skipIf(False, 'x')", "@unittest.skipUnless(True, 'x')",
                          "@pytest.mark.skipif(False, reason='x')", "@pytest.mark.skipper"):
            with self.subTest(decorator=decorator):
                self.setUp()
                source = f"import unittest\n\n\nclass T(unittest.TestCase):\n    {decorator}\n    def test_it(self):\n        pass\n"
                self.sealed_tests("scripts/test_x.py::test_it", {"scripts/test_x.py": source})
                line = self.report()[0]
                self.assertIn("tests: 1/1 found", line)
                self.assertNotIn("ignored or skipped", line)
    def test_a_skip_on_the_previous_python_function_does_not_leak_into_the_next(self):
        source = ("import unittest\n\n\nclass T(unittest.TestCase):\n    @unittest.skip('later')\n"
                  "    def test_a(self):\n        pass\n    def test_b(self):\n        pass\n")
        self.sealed_tests("scripts/test_x.py::test_b", {"scripts/test_x.py": source})
        line = self.report()[0]
        self.assertIn("tests: 1/1 found", line)
        self.assertNotIn("ignored or skipped", line)
        self.setUp()
        self.sealed_tests("scripts/test_x.py::test_a", {"scripts/test_x.py": source})
        self.assertIn("ignored or skipped", self.report()[0])
    def test_a_skip_on_the_enclosing_python_class_skips_its_methods(self):
        cases = {
            "an unconditional class skip, method right below": (
                "import unittest\n\n\n@unittest.skip('later')\nclass T(unittest.TestCase):\n    def test_it(self):\n        pass\n", True),
            "an unconditional class skip, method after another method": (
                "import unittest\n\n\n@unittest.skip('later')\nclass T(unittest.TestCase):\n    def test_a(self):\n        pass\n\n    def test_it(self):\n        pass\n", True),
            "a pytest class mark": (
                "import pytest\n\n\n@pytest.mark.skip(reason='later')\nclass TestT:\n    def test_it(self):\n        pass\n", True),
            "a conditional class skip": (
                "import unittest\n\n\n@unittest.skipIf(False, 'x')\nclass T(unittest.TestCase):\n    def test_it(self):\n        pass\n", False),
            "a skipped class that ended before a module-level test": (
                "import unittest\n\n\n@unittest.skip('later')\nclass T(unittest.TestCase):\n    def test_a(self):\n        pass\n\n\ndef test_it():\n    pass\n", False),
        }
        for label, (source, skipped) in cases.items():
            with self.subTest(label):
                self.setUp()
                self.sealed_tests("scripts/test_x.py::test_it", {"scripts/test_x.py": source})
                line = self.report()[0]
                if skipped:
                    self.assertIn("ignored or skipped", line)
                else:
                    self.assertIn("tests: 1/1 found", line)
                    self.assertNotIn("ignored or skipped", line)
    def test_a_skip_on_a_class_with_a_wrapped_header_skips_its_methods(self):
        source = ("import unittest\n\n\n@unittest.skip('later')\nclass T(\n    unittest.TestCase,\n):\n"
                  "    def test_it(self):\n        pass\n")
        self.sealed_tests("scripts/test_x.py::test_it", {"scripts/test_x.py": source})
        self.assertIn("ignored or skipped", self.report()[0])
    def test_rust_block_comments_hide_nothing_and_reveal_nothing(self):
        cases = {
            "a test commented out in a block comment": ("/*\n#[test]\nfn proves_it() {}\n*/\n", "BROKEN"),
            "an ignore commented out in a block comment": ("#[test]\n/*\n#[ignore]\n*/\nfn proves_it() {}\n", "tests: 1/1 found"),
            "a block comment before the fn on its line": ("#[test]\n/* note */ fn proves_it() {}\n", "tests: 1/1 found"),
            "a comment marker inside an attribute string": ('#[doc = "/* not a comment"]\n#[test]\nfn proves_it() {}\n', "tests: 1/1 found"),
            "a nested block comment": ("#[test]\n/* a /* b */ #[ignore] */\nfn proves_it() {}\n", "tests: 1/1 found"),
        }
        for label, (source, expected) in cases.items():
            with self.subTest(label):
                self.setUp()
                self.sealed_tests("crates/x/t.rs::proves_it", {"crates/x/t.rs": source})
                line = self.report()[0]
                self.assertIn(expected, line)
                if expected != "BROKEN":
                    self.assertNotIn("ignored or skipped", line)
    def test_a_longer_name_does_not_satisfy_a_shorter_one(self):
        self.sealed_tests("crates/x/t.rs::proves_it", {"crates/x/t.rs": "#[test]\nfn proves_it_more() {}\n"})
        self.assertIn("BROKEN", self.report()[0])

    def test_attribute_forms_a_real_test_can_have(self):
        sources = {
            "tokio": '#[tokio::test(\n    flavor = "multi_thread"\n)]\nasync fn proves_it() {}\n',
            "doc comment between": "#[test]\n/// what it proves\nfn proves_it() {}\n",
            "inside a module, after a helper of the same name": "fn proves_it() {}\n\n#[cfg(test)]\nmod t {\n    #[test]\n    fn proves_it() {}\n}\n",
            "pub fn": "#[test]\npub fn proves_it() {}\n",
        }
        for name, source in sources.items():
            with self.subTest(name):
                self.setUp()
                self.sealed_tests("crates/x/t.rs::proves_it", {"crates/x/t.rs": source})
                self.assertIn("tests: 1/1 found", self.report()[0])

    def test_an_ignored_test_is_noted_and_does_not_fail(self):
        self.sealed_tests("crates/x/t.rs::proves_it", {"crates/x/t.rs": "#[test]\n#[ignore = \"slow\"]\nfn proves_it() {}\n"})
        line, failing = self.report()
        self.assertIn("ignored or skipped", line)
        self.assertIn("tests: 0/1 found", line)
        self.assertEqual(failing, 0)

    def test_python_tests_need_a_test_prefix_and_may_be_skipped(self):
        ok = "import unittest\n\n\nclass T(unittest.TestCase):\n    def test_it(self):\n        pass\n"
        self.sealed_tests("scripts/test_x.py::test_it", {"scripts/test_x.py": ok})
        self.assertIn("tests: 1/1 found", self.report()[0])
        self.setUp()
        self.sealed_tests("scripts/test_x.py::helper", {"scripts/test_x.py": "def helper():\n    pass\n"})
        self.assertIn("BROKEN", self.report()[0])
        self.setUp()
        skipped = "import unittest\n\n\nclass T(unittest.TestCase):\n    @unittest.skip('later')\n    def test_it(self):\n        pass\n"
        self.sealed_tests("scripts/test_x.py::test_it", {"scripts/test_x.py": skipped})
        line, failing = self.report()
        self.assertIn("ignored or skipped", line)
        self.assertEqual(failing, 0)

    def test_the_test_is_read_from_the_committed_tree_not_the_working_copy(self):
        self.sealed_tests("crates/x/t.rs::proves_it", {"crates/x/t.rs": "#[test]\nfn proves_it() {}\n"})
        (self.root / "crates/x/t.rs").write_text("fn renamed() {}\n", encoding="utf-8")
        self.assertIn("tests: 1/1 found", self.report()[0])

    def test_no_sealed_rows_is_not_a_failure(self):
        self.commit({"docs/adr/STATUS.md": "| [0001](a.md) | T | S | g | o |\n"})
        self.assertEqual(seals.run(self.root, "HEAD"), (["no sealed rows"], 0))


if __name__ == "__main__":
    unittest.main()
