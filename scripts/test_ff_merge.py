"""Tests for the fast-forward guard's decision; no network and no git."""
import unittest

import ff_merge

GOOD = dict(
    state="OPEN", draft=False, base="omp2", required=["Rust format", "Lint"],
    checks={"Rust format": "success", "Lint": "skipped"}, omp2_is_ancestor=True,
    signatures={"a" * 40: "G"}, tree="t" * 40, proved_tree="t" * 40,
)


def assess(**changes):
    return ff_merge.assess(**{**GOOD, **changes})


class AssessTests(unittest.TestCase):
    def test_a_green_signed_head_on_a_current_omp2_has_nothing_to_report(self):
        self.assertEqual(assess(), ([], []))

    def test_a_required_check_that_never_ran_blocks(self):
        blockers, _ = assess(checks={"Rust format": "success"})
        self.assertEqual(blockers, ["required check 'Lint' has not run on this commit"])

    def test_a_required_check_still_running_blocks_by_its_status(self):
        blockers, _ = assess(checks={"Rust format": "success", "Lint": "in_progress"})
        self.assertEqual(blockers, ["required check 'Lint' is in_progress"])

    def test_a_failed_required_check_blocks(self):
        blockers, _ = assess(checks={"Rust format": "failure", "Lint": "success"})
        self.assertEqual(blockers, ["required check 'Rust format' is failure"])

    def test_a_moved_omp2_blocks_because_a_fast_forward_is_impossible(self):
        blockers, _ = assess(omp2_is_ancestor=False)
        self.assertEqual(len(blockers), 1)
        self.assertIn("omp2 moved", blockers[0])

    def test_a_draft_a_closed_pull_request_and_a_foreign_base_each_block(self):
        self.assertEqual(len(assess(draft=True)[0]), 1)
        self.assertEqual(len(assess(state="MERGED")[0]), 1)
        self.assertIn("land the layer below it first", assess(base="feat/lower")[0][0])

    def test_an_unsigned_commit_is_noted_and_does_not_block(self):
        blockers, notes = assess(signatures={"a" * 40: "G", "b" * 40: "N"})
        self.assertEqual(blockers, [])
        self.assertEqual(len(notes), 1)
        self.assertIn("1 of 2 commits are not signed", notes[0])
        self.assertIn("b" * 10, notes[0])

    def test_a_tree_that_ci_did_not_prove_is_noted_and_does_not_block(self):
        blockers, notes = assess(proved_tree="x" * 40)
        self.assertEqual(blockers, [])
        self.assertIn("macOS jobs will run", notes[0])
        self.assertIn("no proved tree", assess(proved_tree=None)[1][0])


class LatestChecksTests(unittest.TestCase):
    def test_a_rerun_replaces_the_older_run_of_the_same_check(self):
        runs = [
            {"id": 1, "name": "Lint", "status": "completed", "conclusion": "failure"},
            {"id": 2, "name": "Lint", "status": "completed", "conclusion": "success"},
            {"id": 3, "name": "Docs", "status": "in_progress", "conclusion": None},
        ]
        outcomes, _ = ff_merge.latest_checks(runs)
        self.assertEqual(outcomes, {"Lint": "success", "Docs": "in_progress"})


if __name__ == "__main__":
    unittest.main()
