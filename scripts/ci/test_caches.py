"""Every branch and the release builds read what main saves, so few jobs may write it."""

import os
import re
import shlex
import subprocess
import tempfile
import unittest
from pathlib import Path

WORKFLOWS = Path(".github/workflows")

# Whatever runs in one of these jobs could replace a dependency of the next release.
WRITERS = {
    "ci.yml rust": "compiled dependencies for Clippy and the tests",
    "ci.yml cargo": "compiled dependencies for the type check, build and benchmark",
    "ci.yml windows-build": "compiled dependencies of the Windows fixtures",
    "ci.yml windows-extra": "compiled dependencies for Clippy and the launcher",
    "ci.yml binaries": "compiled dependencies of the release builds",
    "ci.yml coverage": "instrumented dependencies",
    "promotion-pr.yml promotion-pr": "never runs on main",
    "release.yml site-build": "social cards",
    "site.yml build": "social cards, also on dev for its pull requests",
}

# A called workflow may ask for these modes. Beyond them GitHub does not even start the run.
ALLOWED = {"read": {None, "read", "none"}, "none": {None, "none"}}


def on_main(path):
    """Say whether anything but a pull request or a call starts this workflow."""
    events = re.search(r"^on:\n(.*?)^\w", path.read_text(encoding="utf-8"), re.MULTILINE | re.DOTALL)[1]
    return set(re.findall(r"^  (\w+):", events, re.MULTILINE)) - {"pull_request", "workflow_call"}


def jobs(path):
    """Yield each job with its text, its own or inherited cache mode and the local workflow it calls."""
    head, body = path.read_text(encoding="utf-8").split("\njobs:\n")
    default = re.search(r"^cache-mode: *(\S+)", head, re.MULTILINE)
    for name, job in re.findall(r"^  ([\w-]+):\n((?:(?:    .*|  #.*)?\n)+)", body, re.MULTILINE):
        mode = re.search(r"^    cache-mode: *(\S+)", job, re.MULTILINE) or default
        called = re.search(r"^    uses: \./\.github/workflows/(\S+)", job, re.MULTILINE)
        yield name, job, mode and mode[1], called and called[1]


class CacheWriters(unittest.TestCase):
    def test_only_the_listed_jobs_may_write_caches_on_main(self):
        pull_request = re.compile(r"^    if: github\.event_name == 'pull_request'( && [^|\n]+)?$", re.MULTILINE)
        writers = {f"{path.name} {name}" for path in WORKFLOWS.iterdir() if on_main(path)
                   for name, job, mode, _ in jobs(path)
                   if mode not in ("read", "none") and not pull_request.search(job)}
        self.assertEqual(writers, set(WRITERS), "Set `cache-mode: read`, or give a reason in WRITERS")

    def test_no_called_workflow_asks_for_more_than_its_caller_allows(self):
        """No pull request runs release.yml, so nothing else would notice before the release."""
        for path in WORKFLOWS.iterdir():
            for name, _, mode, called in jobs(path):
                if called and mode in ALLOWED:
                    self.assertLessEqual({asked for _, _, asked, _ in jobs(WORKFLOWS / called)}, ALLOWED[mode],
                                         f"{path.name} {name}")


class RunnerImages(unittest.TestCase):
    def test_a_newer_rust_in_the_runner_image_changes_no_key(self):
        """rust-cache would put every installed toolchain into its key. On Windows, windows-rust.py answers for it."""
        checked = []
        for name in ("ci.yml", "binaries.yml"):
            text = (WORKFLOWS / name).read_text(encoding="utf-8")
            anchors = dict(re.findall(r" &([\w-]+) (.+)", text))
            for step in text.split("\n      - "):
                if "Swatinem/rust-cache@" in step:
                    step = re.sub(r"(?<=: )\*([\w-]+)", lambda alias: anchors[alias[1]], step)
                    formats = re.findall(r"(?:bash|python) [^'\n]*\{0\}", step)
                    self.assertTrue(formats, f"{name} needs a cmd-format in:\n{step}")
                    checked += [found for found in formats if "windows-rust.py" not in found]
        self.assertEqual(len(checked), 3)
        with tempfile.TemporaryDirectory() as directory:
            for tool in ("rustc", "cargo", "rustup"):
                program = Path(directory, tool)
                program.write_text(f'#!/bin/sh\necho "{tool} $*"\nexit 3\n', encoding="utf-8")
                program.chmod(0o755)
            for found in checked:
                for command, answer in (("rustup toolchain list --quiet", ("", 0)), ("rustc -vV", ("rustc -vV\n", 3)),
                                        ("cargo metadata --format-version 1", ("cargo metadata --format-version 1\n", 3))):
                    step = subprocess.run(shlex.split(found.replace("{0}", command)), capture_output=True, text=True,
                                          env={**os.environ, "PATH": f"{directory}{os.pathsep}{os.environ['PATH']}"})
                    self.assertEqual((step.stdout, step.returncode), answer, found)


if __name__ == "__main__":
    unittest.main()
