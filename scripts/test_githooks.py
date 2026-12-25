#!/usr/bin/env python3
"""Behavioral tests for the .githooks guards (commit-msg, pre-commit, pre-push, reference-transaction) and the installer.

Every test runs real git in a throwaway repository, so the hooks are exercised the way git calls
them. Standard library only.
"""

import json
import os
import runpy
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HOOKS = ROOT / ".githooks"
INSTALLER = ROOT / "scripts/install-githooks.sh"
DELETE_MERGED = ROOT / "scripts/delete-merged-branch.sh"


def clean_env(**extra):
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("GIT_", "ALLOW_BRANCH_DELETE", "OMP_PUSH_UNATTESTED"))}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null", **extra)
    return env


class RepoCase(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="githooks-test-")
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.repo = Path(self.tmp) / "repo"
        self.repo.mkdir()
        self.git("init", "-q", "-b", "trunk")  # not a protected name
        self.git("config", "user.email", "t@example.com")
        self.git("config", "user.name", "t")
        self.git("commit", "-q", "--allow-empty", "-m", "init")

    def git(self, *args, env=None, check=True):
        result = subprocess.run(
            ["git", *args], cwd=self.repo, env=clean_env(**(env or {})), capture_output=True, text=True
        )
        if check and result.returncode != 0:
            self.fail(f"git {' '.join(args)} failed: {result.stderr}")
        return result

    def use_repo_hooks(self):
        self.git("config", "core.hooksPath", str(HOOKS))

    def branches(self):
        return self.git("branch", "--format=%(refname:short)").stdout.split()


class CommitMsgTests(RepoCase):
    def commit(self, message, *extra):
        return self.git("commit", "-q", "--allow-empty", *extra, "-m", message, check=False)

    def setUp(self):
        super().setUp()
        self.use_repo_hooks()

    def test_a_subject_of_exactly_72_characters_is_accepted(self):
        self.assertEqual(self.commit("x" * 72).returncode, 0)

    def test_a_subject_of_73_characters_is_rejected_with_its_length(self):
        result = self.commit("x" * 73)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("73 characters", result.stderr)

    def test_only_the_subject_counts_not_the_body(self):
        self.assertEqual(self.commit("short subject\n\n" + "y" * 200).returncode, 0)

    def test_no_verify_skips_the_hook(self):
        self.assertEqual(self.commit("x" * 90, "--no-verify").returncode, 0)

    def test_the_limit_can_be_changed_with_the_environment(self):
        result = self.git(
            "commit", "-q", "--allow-empty", "-m", "x" * 60, env={"GIT_SUBJECT_MAX": "50"}, check=False
        )
        self.assertNotEqual(result.returncode, 0)

    def test_generated_subjects_are_exempt(self):
        for subject in ("Merge branch 'a' into b", 'Revert "' + "x" * 80 + '"', "fixup! " + "x" * 80):
            with self.subTest(subject=subject[:20]):
                self.assertEqual(self.commit(subject).returncode, 0)

    def test_comment_lines_are_not_the_subject(self):
        message = self.repo / "msg.txt"
        message.write_text("# " + "c" * 200 + "\nreal subject\n")
        result = self.git("commit", "-q", "--allow-empty", "-F", str(message), check=False)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_multibyte_subject_is_counted_in_characters_when_a_utf8_locale_exists(self):
        listing = subprocess.run(["locale", "-a"], capture_output=True, text=True).stdout.lower()
        if "c.utf-8" not in listing and "en_us.utf-8" not in listing:
            self.skipTest("no UTF-8 locale installed")
        self.assertEqual(self.commit("é" * 72).returncode, 0)


class ReferenceTransactionTests(RepoCase):
    def setUp(self):
        super().setUp()
        self.git("branch", "feat")
        self.use_repo_hooks()

    def test_branch_force_delete_is_refused_and_the_branch_survives(self):
        result = self.git("branch", "-D", "feat", check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("refusing to delete local branch: feat", result.stderr)
        self.assertIn("feat", self.branches())

    def test_safe_delete_of_a_merged_branch_is_refused_too(self):
        self.assertNotEqual(self.git("branch", "-d", "feat", check=False).returncode, 0)
        self.assertIn("feat", self.branches())

    def test_update_ref_delete_is_refused(self):
        self.assertNotEqual(self.git("update-ref", "-d", "refs/heads/feat", check=False).returncode, 0)
        self.assertIn("feat", self.branches())

    def test_the_environment_override_allows_the_delete(self):
        self.git("branch", "-D", "feat", env={"ALLOW_BRANCH_DELETE": "1"})
        self.assertNotIn("feat", self.branches())

    def test_rename_is_refused_because_git_renames_by_deleting_then_creating(self):
        self.assertNotEqual(self.git("branch", "-m", "feat", "feature", check=False).returncode, 0)
        self.assertIn("feat", self.branches())

    def test_rename_works_with_the_override(self):
        self.git("branch", "-m", "feat", "feature", env={"ALLOW_BRANCH_DELETE": "1"})
        self.assertEqual(sorted(self.branches()), ["feature", "trunk"])

    def test_delete_with_an_expected_old_value_is_refused_too(self):
        head = self.git("rev-parse", "feat").stdout.strip()
        self.assertNotEqual(self.git("update-ref", "-d", "refs/heads/feat", head, check=False).returncode, 0)
        self.assertIn("feat", self.branches())

    def test_housekeeping_that_packs_refs_is_not_blocked(self):
        self.git("pack-refs", "--all", "--prune")
        self.git("-C", str(self.repo), "pack-refs", "--all")
        self.git("gc", "-q")
        task = self.git("maintenance", "run", "--task=pack-refs", check=False)
        self.assertNotIn("refusing to delete", task.stderr)  # older git has no pack-refs task
        self.assertEqual(sorted(self.branches()), ["feat", "trunk"])

    def test_a_branch_named_pack_refs_is_still_protected(self):
        self.git("branch", "pack-refs")
        self.assertNotEqual(self.git("branch", "-D", "pack-refs", check=False).returncode, 0)
        self.assertIn("pack-refs", self.branches())

    def test_creating_switching_committing_and_fast_forwarding_are_allowed(self):
        self.git("switch", "-q", "-c", "work")
        self.git("commit", "-q", "--allow-empty", "-m", "on work")
        self.git("switch", "-q", "trunk")
        self.git("merge", "-q", "--ff-only", "work")
        self.assertIn("work", self.branches())

    def test_tags_remote_tracking_refs_and_stash_are_not_blocked(self):
        head = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("tag", "v1")
        self.git("tag", "-d", "v1")
        self.git("update-ref", "refs/remotes/origin/gone", head)
        self.git("update-ref", "-d", "refs/remotes/origin/gone")

    def test_a_hook_that_is_not_installed_does_not_block(self):
        self.git("config", "--unset", "core.hooksPath")
        self.git("branch", "-D", "feat")


class PreCommitTests(RepoCase):
    def setUp(self):
        super().setUp()
        self.use_repo_hooks()

    def commit(self, **env):
        return self.git("commit", "-q", "--allow-empty", "-m", "work", env=env, check=False)

    def test_committing_on_main_or_master_is_refused(self):
        self.git("switch", "-q", "-c", "main")
        result = self.commit()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("'main' is a protected branch", result.stderr)
        self.git("switch", "-q", "-c", "master")
        self.assertNotEqual(self.commit().returncode, 0)

    def test_committing_on_another_branch_is_allowed(self):
        self.git("switch", "-q", "-c", "work")
        self.assertEqual(self.commit().returncode, 0)

    def test_a_detached_head_is_allowed(self):
        self.git("switch", "-q", "--detach")
        self.assertEqual(self.commit().returncode, 0)

    def test_amend_on_main_is_refused_too(self):
        self.git("switch", "-q", "-c", "main")
        self.assertNotEqual(
            self.git("commit", "-q", "--amend", "--no-edit", "--allow-empty", check=False).returncode, 0
        )

    def test_the_override_and_no_verify_allow_it(self):
        self.git("switch", "-q", "-c", "main")
        self.assertEqual(self.commit(ALLOW_PROTECTED_BRANCH="1").returncode, 0)
        self.assertEqual(
            self.git("commit", "-q", "--allow-empty", "--no-verify", "-m", "x", check=False).returncode, 0
        )

    def test_the_protected_list_comes_from_the_environment_or_git_config(self):
        self.git("switch", "-q", "-c", "omp2")
        self.assertEqual(self.commit().returncode, 0)  # not in the default list
        self.git("config", "omp.protectedBranches", "main omp2")
        self.assertNotEqual(self.commit().returncode, 0)
        self.git("switch", "-q", "-c", "main")
        self.assertNotEqual(self.commit().returncode, 0)
        self.assertEqual(self.commit(GIT_PROTECTED_BRANCHES="other").returncode, 0)  # env wins


class PrePushTests(RepoCase):
    def setUp(self):
        super().setUp()
        self.remote = Path(self.tmp) / "remote.git"
        subprocess.run(["git", "init", "-q", "--bare", "-b", "main", str(self.remote)], env=clean_env(), check=True)
        self.git("remote", "add", "origin", str(self.remote))
        self.git("branch", "-m", "trunk", "main")
        self.git("push", "-q", "origin", "main")  # before the hooks are in place
        self.git("switch", "-q", "-c", "feature")
        (self.repo / "scripts").mkdir()
        shutil.copy(ROOT / "scripts/attest-local.py", self.repo / "scripts/attest-local.py")
        self.git("add", "scripts/attest-local.py")
        self.git("commit", "-q", "-m", "work")
        self.use_repo_hooks()

    def push(self, *refs, **env):
        return self.git("push", "-q", "origin", *refs, env=env, check=False)

    def remote_branches(self):
        out = subprocess.run(
            ["git", "-C", str(self.remote), "branch", "--format=%(refname:short)"],
            env=clean_env(), capture_output=True, text=True,
        ).stdout
        return out.split()

    def test_pushing_a_topic_branch_is_allowed(self):
        self.assertEqual(self.push("feature").returncode, 0)
        self.assertIn("feature", self.remote_branches())

    def test_pushing_to_main_is_refused_whatever_the_local_name(self):
        for ref in ("feature:main", "feature:refs/heads/main"):
            with self.subTest(ref=ref):
                result = self.push(ref)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("protected branch: main", result.stderr)

    def test_updating_main_from_main_is_refused(self):
        self.git("switch", "-q", "main")
        self.git("commit", "-q", "--allow-empty", "-m", "on main", env={"ALLOW_PROTECTED_BRANCH": "1"})
        self.assertNotEqual(self.push("main").returncode, 0)

    def test_deleting_main_on_the_remote_is_refused(self):
        self.assertNotEqual(self.push("--delete", "main").returncode, 0)
        self.assertIn("main", self.remote_branches())

    def test_the_override_allows_it(self):
        self.assertEqual(self.push("feature:main", ALLOW_PROTECTED_BRANCH="1").returncode, 0)

    def test_tags_are_not_blocked(self):
        self.git("tag", "v1")
        self.assertEqual(self.push("v1").returncode, 0)

    def test_the_protected_list_can_be_extended_with_git_config(self):
        self.git("config", "omp.protectedBranches", "main release")
        self.assertNotEqual(self.push("feature:release").returncode, 0)
        self.assertEqual(self.push("feature:other").returncode, 0)

    def test_a_replacement_cannot_attest_a_ledgerless_push(self):
        clone = Path(self.tmp) / "clone"
        self.git("clone", "-q", str(self.remote), str(clone))
        self.repo = clone
        self.git("config", "user.email", "t@example.com")
        self.git("config", "user.name", "t")
        (self.repo / "scripts").mkdir()
        shutil.copy(ROOT / "scripts/attest-local.py", self.repo / "scripts/attest-local.py")
        self.git("add", "scripts/attest-local.py")
        self.git("commit", "-q", "-m", "unattested work")
        original = self.git("rev-parse", "HEAD").stdout.strip()
        self.attested_tip()
        replacement = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("replace", original, replacement)
        # Git normally sees the forged ledger, but the verifier must read the real tree.
        self.assertIn(original, self.git("show", f"{original}:docs/attestations/omp2.jsonl").stdout)
        self.use_repo_hooks()
        result = self.push(f"{original}:refs/heads/omp2")
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertIn("is not in the tree of", result.stderr)
        self.assertNotIn("omp2", self.remote_branches())

    def attested_tip(self):
        checker = runpy.run_path(str(ROOT / "scripts/attest-local.py"))
        commit = self.git("rev-parse", "HEAD").stdout.strip()
        ledger = self.repo / "docs/attestations/omp2.jsonl"
        ledger.parent.mkdir(parents=True, exist_ok=True)
        with ledger.open("a") as out:
            for recipe in checker["PUSH_REQUIRED"]:
                out.write(json.dumps({"commit": commit, "recipe": recipe, "runner": "local", "exit": 0,
                                      "invocation": None, "attestation": "hook-test", "utc": "2026-12-25T00:00:00Z"}) + "\n")
        self.git("add", "docs/attestations/omp2.jsonl")
        self.git("commit", "-q", "-m", "record attestation")
        return self.git("rev-parse", "HEAD").stdout.strip()

    def test_blocks_an_unattested_omp2_push(self):
        result = self.push("feature:omp2", OMP_PUSH_UNATTESTED="")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("refusing unattested omp2 push", result.stderr)
        self.assertNotIn("omp2", self.remote_branches())
        # The main/master override does not bypass the omp2 attestation check.
        result = self.push("feature:omp2", ALLOW_PROTECTED_BRANCH="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("refusing unattested omp2 push", result.stderr)

    def test_allows_an_attested_omp2_push_using_the_pushed_sha_not_head(self):
        tip = self.attested_tip()
        (self.repo / "later.txt").write_text("not attested\n")
        self.git("add", "later.txt")
        self.git("commit", "-q", "-m", "later work")
        result = self.push(f"{tip}:refs/heads/omp2")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("omp2", self.remote_branches())
        # A passing ledger in HEAD's ancestry does not cover the code change above.
        result = self.push("feature:omp2")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("refusing unattested omp2 push", result.stderr)

    def test_ignores_other_refs(self):
        # No ledger exists; even a branch/tag named like omp2 must not trigger the check.
        self.git("tag", "omp2")
        for ref in ("feature:topic", "feature:omp2-topic", "refs/tags/omp2:refs/tags/omp2"):
            with self.subTest(ref=ref):
                result = self.push(ref)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertNotIn("--check-push", result.stdout + result.stderr)

    def test_ignores_omp2_deletions(self):
        self.git("push", "-q", "--no-verify", "origin", "feature:omp2")
        result = self.push("--delete", "omp2")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("omp2", self.remote_branches())
        self.assertNotIn("--check-push", result.stdout + result.stderr)

    def test_override_allows_with_a_warning_naming_the_reason(self):
        reason = "owner emergency recovery, ticket 42"
        result = self.push("feature:omp2", OMP_PUSH_UNATTESTED=reason)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"WARNING: allowing unattested omp2 push: OMP_PUSH_UNATTESTED={reason}", result.stderr)
        self.assertIn("omp2", self.remote_branches())

    def test_checks_each_pushed_ref_even_when_a_topic_ref_comes_first(self):
        result = self.push("feature:topic", "feature:omp2")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("refusing unattested omp2 push", result.stderr)
        self.assertNotIn("omp2", self.remote_branches())


class InstallerTests(RepoCase):
    NAMES = ("commit-msg", "pre-commit", "pre-push", "reference-transaction")

    def setUp(self):
        super().setUp()
        (self.repo / ".githooks").mkdir()
        (self.repo / "scripts").mkdir()
        for name in self.NAMES:
            shutil.copy2(HOOKS / name, self.repo / ".githooks" / name)
        shutil.copy2(INSTALLER, self.repo / "scripts/install-githooks.sh")
        self.hooks = self.repo / ".git/hooks"

    def run_installer(self):
        return subprocess.run(
            ["bash", str(self.repo / "scripts/install-githooks.sh")],
            cwd=self.repo, env=clean_env(), capture_output=True, text=True,
        )

    def test_installs_every_hook_executable_and_they_then_work(self):
        result = self.run_installer()
        self.assertEqual(result.returncode, 0, result.stderr)
        for name in self.NAMES:
            self.assertTrue(os.access(self.hooks / name, os.X_OK), name)
        self.git("switch", "-q", "-c", "feat")
        self.assertNotEqual(self.git("branch", "-D", "trunk", check=False).returncode, 0)
        self.assertNotEqual(
            self.git("commit", "-q", "--allow-empty", "-m", "x" * 80, check=False).returncode, 0
        )
        self.git("switch", "-q", "-c", "main")
        self.assertNotEqual(self.git("commit", "-q", "--allow-empty", "-m", "ok", check=False).returncode, 0)

    def test_is_idempotent(self):
        self.run_installer()
        again = self.run_installer()
        self.assertEqual(again.returncode, 0)
        self.assertEqual(again.stdout.count("up to date"), len(self.NAMES))

    def test_updates_an_older_copy_of_its_own_hook(self):
        self.run_installer()
        stale = self.hooks / "commit-msg"
        stale.write_text("#!/bin/sh\n# omp-githooks: commit-msg\n# old version\nexit 0\n")
        self.assertEqual(self.run_installer().returncode, 0)
        self.assertIn("subject", stale.read_text())

    def test_a_foreign_reference_transaction_is_refused_and_left_alone(self):
        self.hooks.mkdir(exist_ok=True)
        foreign = self.hooks / "reference-transaction"
        foreign.write_text("#!/bin/sh\n# someone else's hook\nexit 0\n")
        result = self.run_installer()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("refusing to overwrite", result.stderr)
        self.assertIn("someone else's hook", foreign.read_text())
        self.assertTrue((self.hooks / "pre-push").exists())  # the others still installed

    def test_a_foreign_pre_push_is_kept_and_runs_after_ours_with_the_same_input(self):
        self.hooks.mkdir(exist_ok=True)
        record = Path(self.tmp) / "lfs-record"
        lfs = self.hooks / "pre-push"
        lfs.write_text(f'#!/bin/sh\n{{ echo "args: $*"; cat; }} > "{record}"\n')
        lfs.chmod(0o755)
        other = self.hooks / "post-commit"  # an unrelated hook must stay untouched
        other.write_text("#!/bin/sh\n# git-lfs post-commit\n")
        result = self.run_installer()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("pre-push.chained", result.stdout)
        self.assertTrue((self.hooks / "pre-push.chained").exists())
        self.assertIn("git-lfs", other.read_text())
        # a push of a topic branch reaches the chained hook with git's arguments and stdin
        remote = Path(self.tmp) / "remote.git"
        subprocess.run(["git", "init", "-q", "--bare", str(remote)], env=clean_env(), check=True)
        self.git("remote", "add", "origin", str(remote))
        self.git("switch", "-q", "-c", "topic")
        self.git("commit", "-q", "--allow-empty", "-m", "t", env={"ALLOW_PROTECTED_BRANCH": "1"})
        self.assertEqual(self.git("push", "-q", "origin", "topic", check=False).returncode, 0)
        recorded = record.read_text()
        self.assertIn("args: origin ", recorded)
        self.assertIn("refs/heads/topic", recorded)
        # a push to main is refused by ours before the chained hook runs
        record.unlink()
        self.assertNotEqual(self.git("push", "-q", "origin", "topic:main", check=False).returncode, 0)
        self.assertFalse(record.exists())

    def test_a_foreign_commit_msg_is_chained_and_still_runs(self):
        self.hooks.mkdir(exist_ok=True)
        record = Path(self.tmp) / "cm-record"
        foreign = self.hooks / "commit-msg"
        foreign.write_text(f'#!/bin/sh\necho ran > "{record}"\n')
        foreign.chmod(0o755)
        self.assertEqual(self.run_installer().returncode, 0)
        self.git("switch", "-q", "-c", "feat")
        self.assertEqual(self.git("commit", "-q", "--allow-empty", "-m", "ok", check=False).returncode, 0)
        self.assertTrue(record.exists())
        record.unlink()
        self.git("commit", "-q", "--allow-empty", "-m", "x" * 80, check=False)  # ours refuses first
        self.assertFalse(record.exists())

    def test_installs_into_core_hooks_path_when_it_is_set(self):
        custom = Path(self.tmp) / "custom-hooks"
        self.git("config", "core.hooksPath", str(custom))
        self.assertEqual(self.run_installer().returncode, 0)
        self.assertTrue((custom / "commit-msg").exists())
        self.assertFalse((self.hooks / "commit-msg").exists())


class DeleteMergedBranchTests(RepoCase):
    """scripts/delete-merged-branch.sh: `gh` is a stub that prints the merged PRs the test hands it."""

    def setUp(self):
        super().setUp()
        origin = Path(self.tmp) / "origin.git"
        subprocess.run(["git", "init", "-q", "--bare", "-b", "trunk", str(origin)], check=True, env=clean_env())
        self.git("remote", "add", "origin", str(origin))
        self.git("push", "-q", "origin", "trunk")
        bindir = Path(self.tmp) / "bin"
        bindir.mkdir()
        stub = bindir / "gh"
        stub.write_text('#!/bin/sh\nprintf "%s\\n" "$STUB_PRS"\n')
        stub.chmod(0o755)
        self.bindir = bindir
        self.git("switch", "-q", "-c", "feat")
        self.git("commit", "-q", "--allow-empty", "-m", "work")
        self.tip = self.git("rev-parse", "feat").stdout.strip()
        self.git("switch", "-q", "trunk")
        self.use_repo_hooks()

    def merge_feat(self):
        self.git("merge", "-q", "--no-ff", "-m", "Merge feat", "feat")
        self.git("push", "-q", "origin", "trunk")

    def run_script(self, *args, prs="", protected=None):
        env = clean_env(PATH=f"{self.bindir}{os.pathsep}{os.environ['PATH']}", STUB_PRS=prs, OMP_GH_REPO="o/r")
        if protected is not None:
            env["GIT_PROTECTED_BRANCHES"] = protected
        return subprocess.run(
            ["bash", str(DELETE_MERGED), *args], cwd=self.repo, env=env, capture_output=True, text=True
        )

    def test_a_branch_merged_with_the_same_commit_is_deleted_even_though_the_hook_refuses_a_plain_delete(self):
        self.merge_feat()
        self.assertNotEqual(self.git("branch", "-D", "feat", check=False).returncode, 0)
        result = self.run_script("feat", prs=f"7 {self.tip} trunk")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("deleted: feat", result.stdout)
        self.assertNotIn("feat", self.branches())

    def test_dry_run_deletes_nothing(self):
        self.merge_feat()
        result = self.run_script("--dry-run", "feat", prs=f"7 {self.tip} trunk")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("would delete: feat", result.stdout)
        self.assertIn("feat", self.branches())

    def test_a_branch_that_moved_after_its_merged_pr_is_refused(self):
        self.merge_feat()
        self.git("switch", "-q", "feat")
        self.git("commit", "-q", "--allow-empty", "-m", "after the merge")
        self.git("switch", "-q", "trunk")
        result = self.run_script("feat", prs=f"7 {self.tip} trunk")
        self.assertEqual(result.returncode, 1)
        self.assertIn("the branch moved after it", result.stderr)
        self.assertIn("feat", self.branches())

    def test_a_branch_without_a_merged_pull_request_is_refused(self):
        self.merge_feat()
        result = self.run_script("feat", prs="")
        self.assertEqual(result.returncode, 1)
        self.assertIn("no merged pull request", result.stderr)
        self.assertIn("feat", self.branches())

    def test_a_commit_that_is_not_on_the_remote_base_is_refused(self):
        # The PR claims the commit was merged, but origin/trunk never received it.
        result = self.run_script("feat", prs=f"7 {self.tip} trunk")
        self.assertEqual(result.returncode, 1)
        self.assertIn("is not on origin/trunk", result.stderr)
        self.assertIn("feat", self.branches())

    def test_a_protected_branch_and_a_checked_out_branch_are_refused(self):
        self.merge_feat()
        self.assertEqual(self.run_script("trunk", prs=f"7 {self.tip} trunk", protected="trunk").returncode, 1)
        self.git("switch", "-q", "feat")
        result = self.run_script("feat", prs=f"7 {self.tip} trunk")
        self.assertEqual(result.returncode, 1)
        self.assertIn("checked out in a worktree", result.stderr)
        self.assertIn("feat", self.branches())

    def test_one_refusal_does_not_stop_the_other_branches(self):
        self.merge_feat()
        self.git("branch", "other")
        result = self.run_script("other", "feat", prs=f"7 {self.tip} trunk")
        self.assertEqual(result.returncode, 1)
        self.assertIn("deleted: feat", result.stdout)
        self.assertIn("other", self.branches())
        self.assertNotIn("feat", self.branches())


if __name__ == "__main__":
    unittest.main()
