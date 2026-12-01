"""Tests for the ADR bookkeeping check: the decision, then the git plumbing."""
import importlib.util
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "check-adr-bookkeeping.py"
spec = importlib.util.spec_from_file_location("check_adr_bookkeeping", SCRIPT)
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)

ADR_PATH = "docs/adr/0035-rust-for-the-engine.md"
OTHER = "docs/adr/0002-complexity-has-one-owner.md"
TABLE = "| [0002](0002-x.md) | t |\n| [0035](0035-x.md) | t |\n"


def assess(changed, adrs=(ADR_PATH, OTHER), table=TABLE, notes=""):
    return check.assess(set(changed), list(adrs), table, notes)


class AssessTests(unittest.TestCase):
    def test_a_change_that_touches_no_adr_has_nothing_to_report(self):
        self.assertEqual(assess({"crates/tools/src/ask.rs", "docs/research/a.md"}), [])

    def test_an_adr_changed_without_the_status_table_blocks_and_names_the_file(self):
        blockers = assess({ADR_PATH})
        self.assertEqual(len(blockers), 1)
        self.assertIn("0035-rust-for-the-engine.md", blockers[0])
        self.assertIn("ADR-status: unchanged", blockers[0])

    def test_an_adr_changed_with_the_status_table_passes(self):
        self.assertEqual(assess({ADR_PATH, "docs/adr/STATUS.md"}), [])

    def test_the_opt_out_needs_a_reason_and_must_start_a_line(self):
        for notes in ("ADR-status: unchanged", "ADR-status: unchanged   ", "see ADR-status: unchanged typo"):
            self.assertEqual(len(assess({ADR_PATH}, notes=notes)), 1, notes)
        for notes in ("ADR-status: unchanged typo in a link", "fix\n\nADR-status: unchanged wording only\n"):
            self.assertEqual(assess({ADR_PATH}, notes=notes), [], notes)

    def test_the_ledger_files_themselves_are_not_decision_records(self):
        for path in ("docs/adr/TASKS.md", "docs/adr/README.md", "docs/adr/STATUS.md", "docs/adr/notes.md"):
            self.assertEqual(assess({path}), [], path)

    def test_an_adr_without_a_row_blocks_even_when_the_table_changed(self):
        blockers = assess({ADR_PATH, "docs/adr/STATUS.md"}, table="| [0002](0002-x.md) | t |\n")
        self.assertEqual(blockers, [f"{ADR_PATH} has no `| [0035]` row in docs/adr/STATUS.md."])

    def test_a_row_must_start_the_line_and_match_the_number(self):
        self.assertEqual(len(assess({ADR_PATH, "docs/adr/STATUS.md"}, table="see | [0035] and [0002]\n")), 2)

    def test_every_adr_in_this_tree_has_a_status_row(self):
        adrs = [str(path.relative_to(ROOT)) for path in sorted((ROOT / "docs/adr").glob("[0-9][0-9][0-9][0-9]-*.md"))]
        table = (ROOT / "docs/adr/STATUS.md").read_text()
        self.assertEqual(check.assess({ADR_PATH, "docs/adr/STATUS.md"}, adrs, table, ""), [])


class GitTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.repo = Path(self.tmp.name)
        self.addCleanup(self.tmp.cleanup)
        (self.repo / "docs/adr").mkdir(parents=True)
        (self.repo / "docs/adr/0001-first.md").write_text("one\n")
        (self.repo / "docs/adr/STATUS.md").write_text("| [0001](0001-first.md) | t |\n")
        self.git("init", "-q", "-b", "main")
        self.commit("base")

    def git(self, *args):
        env = {**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull}
        done = subprocess.run(["git", "-C", str(self.repo), "-c", "user.name=t", "-c", "user.email=t@t",
                               "-c", "commit.gpgsign=false", *args], capture_output=True, text=True, env=env)
        self.assertEqual(done.returncode, 0, done.stderr)

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)

    def run_check(self, body=""):
        env = {k: v for k, v in os.environ.items() if k != "PR_BODY"}
        if body:
            env["PR_BODY"] = body
        done = subprocess.run(["python3", str(SCRIPT), "--base", self.base, "--head", "HEAD"],
                              cwd=self.repo, capture_output=True, text=True, env=env)
        return done.returncode, done.stderr

    def start_branch(self):
        self.base = "main"
        self.git("checkout", "-q", "-b", "work")

    def test_an_adr_edit_alone_fails_and_with_the_table_passes(self):
        self.start_branch()
        (self.repo / "docs/adr/0001-first.md").write_text("two\n")
        self.commit("edit the record")
        code, err = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn("0001-first.md changed but docs/adr/STATUS.md did not", err)
        (self.repo / "docs/adr/STATUS.md").write_text("| [0001](0001-first.md) | t2 |\n")
        self.commit("update the row")
        self.assertEqual(self.run_check()[0], 0)

    def test_a_commit_message_opt_out_and_a_body_opt_out_both_pass(self):
        self.start_branch()
        (self.repo / "docs/adr/0001-first.md").write_text("two\n")
        self.commit("fix a link\n\nADR-status: unchanged link only")
        self.assertEqual(self.run_check()[0], 0)
        self.git("commit", "-q", "--amend", "-m", "fix a link")
        self.assertEqual(self.run_check()[0], 1)
        self.assertEqual(self.run_check(body="ADR-status: unchanged link only")[0], 0)

    def test_a_missing_base_fails_closed(self):
        self.start_branch()
        self.base = "no-such-ref"
        self.assertNotEqual(self.run_check()[0], 0)


if __name__ == "__main__":
    unittest.main()
