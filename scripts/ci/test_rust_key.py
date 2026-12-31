"""Offline checks of the answers for rust-cache. Run from the repository root."""

import json
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "rust_key.py"


def ask(*command, cwd=None):
    return subprocess.run([sys.executable, SCRIPT, *command], cwd=cwd, capture_output=True, text=True)


class RustKeyTests(unittest.TestCase):
    def test_the_key_follows_the_pin_alone(self):
        answers = set()
        with tempfile.TemporaryDirectory() as directory:
            for pin in ("1.100.1", "1.101.0"):
                Path(directory, "rust-toolchain.toml").write_text(f'[toolchain]\nchannel = "{pin}"\n')
                answer = ask("rustc", "-vV", cwd=directory).stdout
                self.assertIn(f"release: {pin}\n", answer)
                answers.add(answer)
        self.assertEqual(len(answers), 2)
        self.assertEqual(ask("rustup", "toolchain", "list", "--quiet").stdout, "")

    def test_the_only_manifest_is_part_of_the_key(self):
        self.assertNotIn("workspace", tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8")))
        answer = ask("cargo", "metadata", "--all-features", "--format-version", "1", "--no-deps")
        [package] = json.loads(answer.stdout)["packages"]
        self.assertTrue(Path("Cargo.toml").samefile(package["manifest_path"]))

    def test_other_commands_run_and_keep_their_result(self):
        answer = ask(sys.executable, "-c", "print('real'); raise SystemExit(3)")
        self.assertEqual((answer.stdout, answer.returncode), ("real\n", 3))


if __name__ == "__main__":
    unittest.main()
