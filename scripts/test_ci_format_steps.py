"""Keeps `just ci-format-steps` equal to the python steps of CI's `Rust format` job.

The attestation runs the recipe, so a step added to ci.yml but not to the recipe would let a push
go red on a step nobody attested.
"""
import pathlib
import re
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]


def job_commands():
    """The `run:` commands of the format job that are python invocations, in order."""
    lines = (ROOT / ".github/workflows/ci.yml").read_text().splitlines()
    start = lines.index("  format:")
    commands = []
    for line in lines[start + 1:]:
        if re.match(r"^  [A-Za-z_]+:\s*$", line):
            break
        m = re.match(r"^\s+run: (.+)$", line)
        if m and not m.group(1).strip().endswith("|"):
            commands.append(m.group(1).strip())
    return [c for c in commands if c.startswith(("python3 ", "cd scripts && python3 "))]


def recipe_commands():
    text = (ROOT / "justfile").read_text()
    m = re.search(r"^ci-format-steps:\n((?:    .+\n)+)", text, re.M)
    assert m, "no ci-format-steps recipe in the justfile"
    return [line.strip() for line in m.group(1).splitlines()]


class CiFormatSteps(unittest.TestCase):
    def test_the_recipe_runs_exactly_the_jobs_python_steps_in_order(self):
        self.assertEqual(recipe_commands(), job_commands())

    def test_the_job_has_python_steps_so_the_comparison_is_not_vacuous(self):
        self.assertGreaterEqual(len(job_commands()), 10)

    def test_the_attestation_runs_the_recipe(self):
        source = (ROOT / "scripts/attest-local.py").read_text()
        self.assertIn('"ci-format-steps"', source)


if __name__ == "__main__":
    unittest.main()
