"""Checks of the workflow files. Run from the repository root."""

import json
import re
import unittest
from pathlib import Path

PLAN = Path(".github/actions/plan/action.yml")


class WorkflowTests(unittest.TestCase):
    def test_no_comment_follows_an_anchor(self):
        """CodeQL stops reading a file at such a comment, but its check still succeeds."""
        found = [f"{path}: {match[0].split()[0]}" for path in sorted(Path(".github").rglob("*.yml"))
                 for match in re.finditer(r"(?<!\S)&[\w-]+\s+#", path.read_text(encoding="utf-8"))]
        self.assertEqual(found, [], "Move the comment into the step or above the key")


class PlanTests(unittest.TestCase):
    """The plan logs the jobs that a change cannot affect. They run anyway."""

    def setUp(self):
        self.action = PLAN.read_text(encoding="utf-8")
        # The strings of the expression: the switch, the jobs, one string per group of paths
        # and the empty value. GitHub's format() and Python's agree on these placeholders.
        expression = re.search(r"\n +exclude: >-\n((?: {10}.*\n)+)", self.action)[1]
        _, jobs, *groups, empty = re.findall(r"'([^']*)'", expression)
        self.assertEqual(empty, "")
        self.unaffected = json.loads(jobs.format(*groups))

    def assert_affects(self, path, *jobs):
        def covers(one, other):
            return other.startswith(one) if one.endswith("/") else one == other

        for job in jobs:
            found = [entry for entry in self.unaffected[job] if covers(entry, path) or covers(path, entry)]
            self.assertEqual(found, [], f"{job} reads {path}, so {PLAN} must not rule it out")

    def test_only_the_plan_job_reports_and_nothing_applies_it(self):
        users = [path.name for path in Path(".github/workflows").glob("*.yml")
                 for _ in re.findall("report-unaffected: true", path.read_text(encoding="utf-8"))]
        self.assertEqual(users, ["ci.yml"], "One line per run is enough to evaluate it")
        self.assertNotIn("outputs.proposed", self.action)

    def test_the_listed_paths_exist(self):
        for path in {path for paths in self.unaffected.values() for path in paths}:
            self.assertTrue(Path(path).is_dir() if path.endswith("/") else Path(path).is_file(), path)

    def test_no_job_rules_out_what_it_compiles_or_hands_to_the_windows_groups(self):
        rust = ("rust", "cargo", "windows", "windows-build", "windows-extra",
                "windows-native", "binaries", "coverage", "coverage-join")
        for directory in ("src", "tests", "benches"):
            for source in Path(directory).rglob("*.rs"):
                self.assert_affects(source.as_posix(), *rust)
                for included in re.findall(r'include(?:_str|_bytes)?!\("([^"]+)"\)', source.read_text(encoding="utf-8")):
                    path = (source.parent / included).resolve().relative_to(Path.cwd())
                    self.assert_affects(path.as_posix(), *rust)
        runner = Path("scripts/ci/windows-run.py").read_text(encoding="utf-8")
        for path in re.findall(r'"([^"]+)"', re.search(r"^SOURCES = \((.*)\)$", runner, re.M)[1]):
            self.assert_affects(path + ("/" if Path(path).is_dir() else ""), "windows", "windows-build")


if __name__ == "__main__":
    unittest.main()
