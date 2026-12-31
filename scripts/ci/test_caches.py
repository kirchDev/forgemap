"""Every branch and the release builds read what main saves, so few jobs may write it."""

import re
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
    "release.yml site": "social cards",
    "site.yml build": "social cards, also on dev for its pull requests",
    "site.yml publish": "saves nothing, the next change to that file can drop it",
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


if __name__ == "__main__":
    unittest.main()
