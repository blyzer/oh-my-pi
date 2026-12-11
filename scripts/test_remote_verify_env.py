"""bb remote splits --env values at commas; the remote recipe args must survive that (no network)."""

import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ENCODER = ROOT / "scripts/remote-verify-env.sh"
RUNNER = ROOT / "scripts/remote-verify-runner.sh"


def encode(*args):
    """The --env argument remote-verify.sh passes to bb remote."""
    out = subprocess.run([str(ENCODER), *args], check=True, capture_output=True, text=True)
    return out.stdout.rstrip("\n")


def decode(value):
    """The runner's decode step, copied from remote-verify-runner.sh."""
    script = RUNNER.read_text()
    start = script.index("just_args=$(printf")
    line = script[start:].splitlines()[0]
    out = subprocess.run(
        ["bash", "-c", f'OMP_REMOTE_JUST_ARGS="$1"; {line}; printf %s "$just_args"', "_", value],
        check=True,
        capture_output=True,
        text=True,
    )
    return out.stdout


class RemoteVerifyEnvTest(unittest.TestCase):
    def test_comma_list_survives_bb_split(self):
        arg = encode("check-pkg-features", "omp-ai", "local-stt,local-tts")
        self.assertTrue(arg.startswith("--env=OMP_REMOTE_JUST_ARGS="))
        value = arg.removeprefix("--env=OMP_REMOTE_JUST_ARGS=")
        # bb cuts an --env value at its first comma: the value must have none.
        self.assertNotIn(",", value)
        self.assertEqual(value.split(" "), ["check-pkg-features", "omp-ai", "local-stt%2Clocal-tts"])
        self.assertEqual(decode(value), "check-pkg-features omp-ai local-stt,local-tts")

    def test_args_without_comma_are_unchanged(self):
        self.assertEqual(
            encode("check-pkg-features", "omp-ai", "local-stt"),
            "--env=OMP_REMOTE_JUST_ARGS=check-pkg-features omp-ai local-stt",
        )
        self.assertEqual(decode("test-pkg omp-envd"), "test-pkg omp-envd")

    def test_percent_round_trips(self):
        for raw in ["a%2Cb", "100%", "%,%", "x%25,y"]:
            value = encode("cmd", raw).removeprefix("--env=OMP_REMOTE_JUST_ARGS=")
            self.assertNotIn(",", value)
            self.assertEqual(decode(value), f"cmd {raw}", raw)


if __name__ == "__main__":
    unittest.main()
