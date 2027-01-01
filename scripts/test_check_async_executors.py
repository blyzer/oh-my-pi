#!/usr/bin/env python3
"""Tests for check-async-executors.py, on small hand-made dependency graphs."""

import importlib.util
import pathlib
import unittest

spec = importlib.util.spec_from_file_location(
    "check_async_executors", pathlib.Path(__file__).with_name("check-async-executors.py"))
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)


def zbus_dep(*features, default=False, kind=None):
    return {"name": "zbus", "features": list(features), "uses_default_features": default, "kind": kind}


def graph(**crates):
    """`name=(deps, declarations, feature table, enabled features)`; underscores become dashes."""
    packages, nodes = [], []
    for key, (deps, declarations, table, enabled) in crates.items():
        name = key.replace("_", "-")
        packages.append({"id": name, "name": name, "dependencies": declarations, "features": table})
        nodes.append({"id": name, "features": enabled, "deps": [{"pkg": d} for d in deps]})
    return {"packages": packages, "resolve": {"nodes": nodes}}


LEAF = ([], [], {}, [])


def today(**extra):
    crates = {
        "atspi": (["zbus"], [zbus_dep("async-io")], {}, []),
        "zbus": (["async-io", "async-executor", "async-process"], [], {}, []),
        "async_io": LEAF, "async_executor": LEAF, "async_process": (["async-io"], [], {}, []),
        "ashpd": (["zbus"], [zbus_dep("url")], {"async-std": ["zbus/async-io"], "tokio": ["zbus/tokio"]}, ["tokio"]),
        "omp_desktop": (["atspi", "ashpd"], [], {}, []),
    }
    crates.update(extra)
    return graph(**crates)


class CheckAsyncExecutors(unittest.TestCase):
    def one(self, metadata, needle):
        found = check.problems(metadata)
        self.assertEqual(len(found), 1, found)
        self.assertIn(needle, found[0])

    def test_the_atspi_exception_alone_passes(self):
        self.assertEqual(check.problems(today()), [])

    def test_a_tokio_only_dependency_on_zbus_passes(self):
        self.assertEqual(check.problems(today(omp_driver=(["zbus"], [zbus_dep("tokio", "blocking-api")], {}, []))), [])

    def test_a_dev_declaration_is_not_a_request(self):
        self.assertEqual(check.problems(today(x=(["zbus"], [zbus_dep("async-io", kind="dev")], {}, []))), [])

    def test_a_new_crate_that_asks_fails(self):
        self.one(today(other=(["zbus"], [zbus_dep("async-io")], {}, [])), "other turns on zbus/async-io")

    def test_zbus_default_features_fail(self):
        self.one(today(other=(["zbus"], [zbus_dep(default=True)], {}, [])), "other turns on zbus/async-io")

    def test_a_forwarded_feature_fails(self):
        ashpd = (["zbus"], [zbus_dep("url")], {"async-std": ["zbus/async-io"]}, ["async-std"])
        self.one(today(ashpd=ashpd), "ashpd turns on zbus/async-io")

    def test_an_allowed_crate_that_stopped_asking_must_leave_the_list(self):
        self.one(today(atspi_proxies=(["zbus"], [zbus_dep("tokio")], {}, [])), "remove it from ALLOWED")

    def test_an_executor_reached_past_zbus_fails(self):
        self.one(today(other=(["async-io"], [], {}, [])), "other depends on async-io")

    def test_a_second_runtime_fails(self):
        self.one(today(smol=LEAF), "smol is a second async runtime")


if __name__ == "__main__":
    unittest.main()
