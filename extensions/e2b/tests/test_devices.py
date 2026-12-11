"""Device leaf tests: the host-facing surface, the activation hook, and configuration."""

from __future__ import annotations

import asyncio
import base64
import os
import shutil
import tempfile
import unittest
from unittest import mock

import support  # noqa: F401  installs the omp stand-in, the import paths and the egress double
from fake_e2b import FakeE2B
from omp_e2b import devices
from omp_e2b.errors import E2BError, PauseRefused


class LeafCase(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self) -> None:
        self.tmp = tempfile.mkdtemp(prefix="e2b-devices-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.fake = FakeE2B(self.tmp).start()
        self.addCleanup(self.fake.close)
        support.install_egress(api_key=None)
        overrides = {
            "OMP_E2B_API_URL": self.fake.url,
            "OMP_E2B_SANDBOX_URL": self.fake.url,
            "OMP_E2B_TEMPLATE": "tpl-ok",
            "OMP_E2B_BASE_DIR": os.path.join(self.tmp, "exec"),
            "OMP_E2B_TIMEOUT_S": "30",
        }
        patcher = mock.patch.dict(os.environ, overrides)
        patcher.start()
        self.addCleanup(patcher.stop)
        os.environ.pop("OMP_E2B_CREDENTIAL", None)
        devices._STATE = None
        self.addCleanup(setattr, devices, "_STATE", None)

    def leaf(self, subpath: str):
        return next(spec.body for spec in devices._LEAVES if spec.subpath == subpath)


class LeafTests(LeafCase):
    async def test_leaves_run_a_command_end_to_end(self) -> None:
        started = await self.leaf("start")(steps=[{"run": "echo leaf-ok"}], env={})
        operation = started["operation"]
        for _ in range(100):
            polled = await self.leaf("poll")(operation=operation)
            if polled["state"] != "running":
                break
            await asyncio.sleep(0.05)
        self.assertEqual(polled, {"state": "succeeded", "exitCode": 0})
        log = await self.leaf("get_log")(operation=operation, cursor=None)
        self.assertIn("leaf-ok", log["output"])

    async def test_the_pause_leaf_is_refused(self) -> None:
        started = await self.leaf("start")(steps=[{"run": "true"}], env={})
        with self.assertRaises(PauseRefused):
            await self.leaf("pause")(operation=started["operation"])

    async def test_a_start_with_more_than_one_step_is_refused(self) -> None:
        with self.assertRaises(E2BError) as caught:
            await self.leaf("start")(steps=[{"run": "a"}, {"run": "b"}], env={})
        self.assertEqual(caught.exception.kind, "invalid")

    async def test_file_leaves_move_base64_bytes(self) -> None:
        started = await self.leaf("start")(steps=[{"run": "true"}], env={})
        operation = started["operation"]
        payload = base64.b64encode(b"\x00binary\xff").decode("ascii")
        await self.leaf("put_file")(operation=operation, path="out/blob.bin", data=payload)
        fetched = await self.leaf("get_file")(operation=operation, path="out/blob.bin")
        self.assertEqual(base64.b64decode(fetched["data"]), b"\x00binary\xff")

    async def test_describe_leaf_reports_no_macos_claim(self) -> None:
        described = await self.leaf("describe")()
        self.assertIs(described["macos_scoped_native"], False)

    async def test_the_leaves_take_keyword_arguments(self) -> None:
        described = await self.leaf("describe")(anything=1)
        self.assertEqual(described["backend"], "e2b")


class ConfigurationTests(LeafCase):
    async def test_a_missing_template_is_refused(self) -> None:
        with mock.patch.dict(os.environ, {"OMP_E2B_TEMPLATE": ""}):
            with self.assertRaises(E2BError) as caught:
                await self.leaf("start")(steps=[{"run": "true"}], env={})
        self.assertEqual(caught.exception.kind, "template")

    async def test_a_configured_credential_is_refused_in_v1(self) -> None:
        with mock.patch.dict(os.environ, {"OMP_E2B_CREDENTIAL": "e2b"}):
            with self.assertRaises(E2BError) as caught:
                await self.leaf("start")(steps=[{"run": "true"}], env={})
        self.assertEqual(caught.exception.kind, "credential")

    async def test_a_non_numeric_timeout_is_refused(self) -> None:
        with mock.patch.dict(os.environ, {"OMP_E2B_TIMEOUT_S": "soon"}):
            with self.assertRaises(E2BError) as caught:
                await self.leaf("start")(steps=[{"run": "true"}], env={})
        self.assertEqual(caught.exception.kind, "invalid")


class DeclarationTests(LeafCase):
    async def test_the_activation_hook_mounts_every_leaf(self) -> None:
        await devices.mount_exec_leaves(None, None)
        mounted = {spec.subpath for spec in devices.EXEC_PARENT.mounted}
        self.assertEqual(
            mounted,
            {"describe", "start", "poll", "get_log", "cancel", "pause", "put_file", "get_file"},
        )

    def test_the_parent_is_the_exec_delegate_of_family_e2b_without_credentials(self) -> None:
        self.assertEqual(devices.EXEC_PARENT.name, "exec_e2b")
        self.assertEqual(devices.EXEC_PARENT.kwargs["family"], "e2b")
        self.assertIs(devices.EXEC_PARENT.kwargs["effects"].kwargs["fetch"].credentials, False)

    def test_the_manifest_key_names_the_family_root_the_leaves_mount_under(self) -> None:
        import tomllib
        from pathlib import Path

        manifest = tomllib.loads((Path(__file__).resolve().parents[1] / "omp.toml").read_text(encoding="utf-8"))
        keys = [d["key"] for d in manifest["declarations"] if d["id"] == devices.EXEC_PARENT.name]
        self.assertEqual(keys, ["exec_e2b@e2b.1"])


if __name__ == "__main__":
    unittest.main()
