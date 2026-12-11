"""Operations tests: real local processes behind the loopback fake."""

from __future__ import annotations

import asyncio
import os
import shutil
import subprocess
import tempfile
import unittest

import support  # noqa: F401  installs the omp stand-in and the import paths
from fake_e2b import FakeE2B
from omp_e2b import runs
from omp_e2b.client import E2BClient
from omp_e2b.errors import E2BError, PauseRefused
from support import loopback_transport, no_sleep


class OperationCase(unittest.IsolatedAsyncioTestCase):
    max_log_bytes = runs.MAX_LOG_BYTES

    async def asyncSetUp(self) -> None:
        self.tmp = tempfile.mkdtemp(prefix="e2b-runs-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.fake = FakeE2B(self.tmp).start()
        self.addCleanup(self.fake.close)
        self.now = [0.0]
        self.client = E2BClient(
            api_url=self.fake.url,
            sandbox_url=self.fake.url,
            transport=loopback_transport(api_key=None),
            retries=0,
            backoff_s=0,
            sleep=no_sleep,
        )
        self.ops = runs.Operations(
            self.client,
            template="tpl-ok",
            base_dir=os.path.join(self.tmp, "exec"),
            timeout_s=30,
            clock=lambda: self.now[0],
            max_log_bytes=self.max_log_bytes,
        )

    async def settle(self, operation: str, *, budget: int = 200) -> tuple[dict, str]:
        """Poll until settled, collecting output from a byte cursor as a host would."""
        cursor: str | None = None
        collected: list[str] = []
        result: dict = {"state": "running"}
        for _ in range(budget):
            result = await self.ops.poll(operation)
            log = await self.ops.get_log(operation, cursor)
            collected.append(log["output"])
            cursor = log["nextCursor"]
            if result["state"] != "running":
                break
            await asyncio.sleep(0.05)
        final = await self.ops.get_log(operation, cursor)
        collected.append(final["output"])
        return result, "".join(collected)

    def _record(self, operation: str) -> runs._Operation:
        return self.ops._ops[operation]

    async def _alive(self, operation: str) -> bool:
        """True while the recorded process exists and is not a zombie."""
        pid = await self.ops._pid(self._record(operation))
        if pid is None:
            return False
        try:
            os.kill(int(pid), 0)
        except ProcessLookupError:
            return False
        state = subprocess.run(
            ["ps", "-o", "stat=", "-p", pid], capture_output=True, text=True
        ).stdout.strip()
        return bool(state) and not state.startswith("Z")

    async def _gone(self, operation: str) -> bool:
        for _ in range(100):
            if not await self._alive(operation):
                return True
            await asyncio.sleep(0.05)
        return False


class ExecutionTests(OperationCase):
    async def test_output_streams_and_a_clean_exit_succeeds(self) -> None:
        operation = await self.ops.start("echo one; sleep 0.3; echo two")
        result, text = await self.settle(operation)
        self.assertEqual(result, {"state": "succeeded", "exitCode": 0})
        self.assertEqual(text, "one\ntwo\n")

    async def test_a_nonzero_exit_is_a_failed_result_not_an_error(self) -> None:
        operation = await self.ops.start("echo bad; exit 3")
        result, text = await self.settle(operation)
        self.assertEqual(result, {"state": "failed", "exitCode": 3})
        self.assertIn("bad", text)

    async def test_the_deadline_kills_the_group_and_reports_124(self) -> None:
        operation = await self.ops.start("sleep 30")
        for _ in range(100):
            if await self._alive(operation):
                break
            await asyncio.sleep(0.05)
        self.assertTrue(await self._alive(operation), "precondition: the command runs before the deadline")
        self.now[0] = 31.0
        result = await self.ops.poll(operation)
        self.assertEqual(result, {"state": "failed", "exitCode": 124, "reason": "timeout"})
        self.assertTrue(await self._gone(operation))
        self.assertEqual((await self.ops.poll(operation)), result)

    async def test_cancel_kills_the_command_and_the_exit_record_reads_137(self) -> None:
        operation = await self.ops.start("sleep 30")
        for _ in range(100):
            if await self._alive(operation):
                break
            await asyncio.sleep(0.05)
        self.assertTrue(await self._alive(operation), "precondition: the command runs before the cancel")
        outcome = {"outcome": "failed"}
        for _ in range(100):
            outcome = await self.ops.cancel(operation)
            if outcome["outcome"] == "requested":
                break
            await asyncio.sleep(0.05)
        self.assertEqual(outcome, {"outcome": "requested"})
        result, _ = await self.settle(operation)
        self.assertEqual(result, {"state": "failed", "exitCode": 137})
        self.assertEqual(await self.ops.cancel(operation), {"outcome": "already-settled"})

    async def test_pause_is_refused_for_every_execution(self) -> None:
        operation = await self.ops.start("true")
        with self.assertRaises(PauseRefused) as caught:
            self.ops.pause(operation)
        self.assertEqual(caught.exception.kind, "pause_refused")

    async def test_unknown_execution_is_not_found(self) -> None:
        with self.assertRaises(E2BError) as caught:
            await self.ops.poll("sb-missing.omp-0000000000000000")
        self.assertEqual(caught.exception.kind, "not_found")

    async def test_results_never_carry_the_access_token(self) -> None:
        operation = await self.ops.start("echo hi")
        token = self._record(operation).sandbox.access_token
        result, text = await self.settle(operation)
        self.assertNotIn(token, repr(result))
        self.assertNotIn(token, text)


class FileTests(OperationCase):
    async def test_a_file_round_trips_under_the_execution(self) -> None:
        operation = await self.ops.start("true")
        await self.ops.put_file(operation, "notes/a.txt", b"hi")
        self.assertEqual(await self.ops.get_file(operation, "notes/a.txt"), b"hi")

    async def test_paths_must_stay_relative_and_plain(self) -> None:
        operation = await self.ops.start("true")
        for bad in ("../escape", "/abs/path", "a/./b", "", None, "a/../b"):
            with self.subTest(path=bad), self.assertRaises(E2BError) as caught:
                await self.ops.put_file(operation, bad, b"x")
            self.assertEqual(caught.exception.kind, "invalid")

    async def test_a_missing_file_is_not_found(self) -> None:
        operation = await self.ops.start("true")
        with self.assertRaises(E2BError) as caught:
            await self.ops.get_file(operation, "absent.txt")
        self.assertEqual(caught.exception.kind, "not_found")


class LifecycleTests(OperationCase):
    async def test_a_failed_start_asks_the_endpoint_to_end_the_sandbox(self) -> None:
        self.fake.fault("start", 500)
        with self.assertRaises(E2BError) as caught:
            await self.ops.start("echo never")
        self.assertEqual(caught.exception.kind, "unavailable")
        self.assertEqual(self.fake.count("timeout"), 1)

    async def test_the_sandbox_timeout_outlives_the_deadline(self) -> None:
        await self.ops.start("true")
        self.assertEqual(self.fake.created[-1]["timeout"], 30 + runs.GRACE_S)

    async def test_log_output_is_capped(self) -> None:
        capped = runs.Operations(
            self.client, template="tpl-ok", base_dir=os.path.join(self.tmp, "exec"),
            timeout_s=30, clock=lambda: self.now[0], max_log_bytes=4,
        )
        operation = await capped.start("printf 'abcdefgh'")
        for _ in range(100):
            if (await capped.poll(operation))["state"] != "running":
                break
            await asyncio.sleep(0.05)
        log = await capped.get_log(operation, None)
        self.assertEqual(log["output"], "abcd")
        self.assertTrue(log.get("truncated"))

    async def test_bad_input_is_refused_before_any_request(self) -> None:
        for run, env in (("", {}), ("echo", {"1BAD": "x"}), ("echo", {"OK": 3})):
            with self.subTest(run=run, env=env), self.assertRaises(E2BError) as caught:
                await self.ops.start(run, env)
            self.assertEqual(caught.exception.kind, "invalid")
        self.assertEqual(self.fake.count("create"), 0)

    def test_describe_makes_no_macos_claim_and_no_verified_network(self) -> None:
        described = runs.describe()
        self.assertIs(described["macos_scoped_native"], False)
        self.assertEqual(described["pause"], "refused")
        self.assertIs(described["network"]["verified"], False)
        self.assertEqual(described["guest"]["os"], "linux")


if __name__ == "__main__":
    unittest.main()
