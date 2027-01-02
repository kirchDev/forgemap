"""Every branch and the release builds read what main saves, so few jobs may write it."""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

WORKFLOWS = Path(".github/workflows")

# Whatever runs in one of these jobs could replace a dependency of the next release.
WRITERS = {
    "ci.yml rust": "compiled dependencies for Clippy and the tests",
    "ci.yml cargo": "compiled dependencies for the type check, build and benchmark",
    "ci.yml windows-build": "compiled dependencies and crate sources of the Windows fixtures",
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
    """rust-cache puts every toolchain of the runner into its key. A new runner image must not change that key."""

    LIST = ("rustup", "toolchain", "list", "--quiet")

    def run_like_rust_cache(self, *command, pin="1.100.1", active="1.100.1-x86_64-unknown-linux-gnu (default)"):
        """Run a command next to tools that only repeat how they were called and then fail."""
        with tempfile.TemporaryDirectory() as directory:
            Path(directory, "rust-toolchain.toml").write_text(f'[toolchain]\nchannel = "{pin}"\n', encoding="utf-8")
            for tool in ("cargo", "rustc", "rustup"):
                program = Path(directory, tool)
                program.write_text(f"""#!/bin/sh
                    [ "{tool} $*" = 'rustup show active-toolchain' ] && echo "$ACTIVE" && exit
                    printf '%s\\n' {tool} "$@"
                    exit 3""", encoding="utf-8")
                program.chmod(0o755)
            path = f"{directory}{os.pathsep}{os.environ['PATH']}"
            step = subprocess.run(["bash", Path("scripts/ci/pinned-rust.sh").absolute(), *command], cwd=directory,
                                  env={**os.environ, "PATH": path, "ACTIVE": active}, capture_output=True, text=True)
        return step.stdout.splitlines(), step.returncode

    def test_the_key_names_only_the_pinned_rust(self):
        self.assertEqual(self.run_like_rust_cache(*self.LIST), (["1.100.1-x86_64-unknown-linux-gnu"], 0))

    def test_in_doubt_the_key_names_every_toolchain(self):
        for doubt in ({"pin": "stable"}, {"pin": "1.100"}, {"active": "stable-x86_64-unknown-linux-gnu (default)"},
                      {"active": "1.100.10-x86_64-unknown-linux-gnu (default)"}, {"active": ""}):
            with self.subTest(doubt):
                self.assertEqual(self.run_like_rust_cache(*self.LIST, **doubt), (list(self.LIST), 3))

    def test_every_other_command_runs_unchanged(self):
        for command in (["rustc", "-vV"], [*self.LIST[:3]], [*self.LIST, "--verbose"], ["rustup", "run", "nightly", "rustc", "-vV"],
                        ["cargo", "metadata", "two words", "*", "$HOME", '"', "", "--no-deps"]):
            with self.subTest(command):
                self.assertEqual(self.run_like_rust_cache(*command), (command, 3))

    def test_all_jobs_use_it_and_none_picks_another_toolchain(self):
        for path in WORKFLOWS.iterdir():
            text = path.read_text(encoding="utf-8")
            for step in text.split("\n      - "):
                if "Swatinem/rust-cache@" in step:
                    self.assertRegex(step, r"cmd-format: .*scripts/ci/(pinned-rust\.sh|background-rust\.py) \{0\}", path.name)
            self.assertNotRegex(text, r"(cargo|rustc) \+|RUSTUP_TOOLCHAIN|rustup (default|override|run|toolchain)", path.name)

    def test_the_shared_rust_jobs_ignore_the_other_toolchains_too(self):
        [call] = [job for _, job, _, _ in jobs(WORKFLOWS / "ci.yml") if "/_ci-rust.yml@" in job]
        self.assertIn("\n      cache-pinned-toolchain-only: true\n", call)


class WindowsCache(unittest.TestCase):
    def test_exactly_one_job_saves_the_dependencies_of_the_windows_tests(self):
        workflow = {name: job for name, job, _, _ in jobs(WORKFLOWS / "ci.yml")}
        build, extra = workflow["windows-build"], workflow["windows-extra"]
        self.assertIn("shared-key: windows-tests\n", build)
        self.assertIn("save-if: ${{ github.event_name == 'push' }}", build)
        self.assertIn("shared-key: windows-${{ matrix.task }}\n", extra)
        self.assertIn("save-if: ${{ matrix.task != 'tests' || github.event_name == 'pull_request' }}", extra)
        self.assertRegex(extra, r"task: \[[^\]]*\btests\b")


if __name__ == "__main__":
    unittest.main()
