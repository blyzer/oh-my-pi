"""Policy tests for the v1 roster importer (ADR 0059 S5).

Run locally, in plain Python: python3 -m unittest crates/catalog/scripts/test_import_v1_models.py
"""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import import_v1_models as importer  # noqa: E402


class CompatBehaviourFlags(unittest.TestCase):
	def test_false_or_absent_flags_are_dropped(self):
		out = importer.convert_compat({"supportsMessageThreads": False, "supportsStore": True})
		self.assertNotIn("supports_message_threads", out)
		self.assertNotIn("supportsMessageThreads", out)
		self.assertEqual(out.get("supports_store"), True)

	def test_true_flags_abort_instead_of_dropping_a_behaviour(self):
		for key in [
			"supportsMessageThreads",
			"honorsClaudeCodeBetaKillSwitch",
			"supportsBetweenToolsThinking",
			"requiresThinkingPresence",
		]:
			with self.subTest(key=key), self.assertRaises(importer.ImportError_):
				importer.convert_compat({key: True})

	def test_non_boolean_flag_aborts(self):
		with self.assertRaises(importer.ImportError_):
			importer.convert_compat({"supportsMessageThreads": "yes"})


class WebSearchModelScope(unittest.TestCase):
	def test_dropped_for_snowflake_only(self):
		out = importer.convert_row({"webSearchModel": "claude-sonnet-5-5", "contextWindow": 1}, False, "snowflake")
		self.assertNotIn("webSearchModel", out)
		self.assertEqual(out.get("contextWindow"), 1)

	def test_other_providers_are_refused(self):
		with self.assertRaises(importer.ImportError_):
			importer.convert_row({"webSearchModel": "claude-sonnet-5-5"}, False, "anthropic")


if __name__ == "__main__":
	unittest.main()


class StrictFlagPolicy(unittest.TestCase):
	def test_zero_and_empty_string_are_not_false(self):
		for value in (0, ""):
			with self.subTest(value=value), self.assertRaises(importer.ImportError_):
				importer.convert_compat({"supportsMessageThreads": value})

	def test_nested_when_thinking_true_aborts(self):
		with self.assertRaises(importer.ImportError_):
			importer.convert_compat({"whenThinking": {"supportsMessageThreads": True}})

	def test_nested_when_thinking_false_is_dropped(self):
		out = importer.convert_compat({"whenThinking": {"supportsMessageThreads": False}})
		self.assertNotIn("supports_message_threads", out.get("when_thinking", {}))
		self.assertNotIn("supportsMessageThreads", out.get("when_thinking", {}))

	def test_nested_non_boolean_aborts(self):
		with self.assertRaises(importer.ImportError_):
			importer.convert_compat({"whenThinking": {"supportsMessageThreads": 0}})

	def test_thinking_keep_accepts_only_booleans_and_all(self):
		for value in (0, 1, "keep"):
			with self.subTest(value=value), self.assertRaises(importer.ImportError_):
				importer.convert_compat({"thinkingKeep": value})
		self.assertIs(importer.convert_compat({"thinkingKeep": "all"})["thinking_keep"], True)

