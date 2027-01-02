"""The Linux partitions must cover every test exactly once."""

import json
import os
import re
import runpy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from windows_inventory import inventory


class LinuxGroups(unittest.TestCase):
    def test_select_each_method_once_and_propagate_group_failure(self):
        cases = inventory()
        for module, workers in [("collection", 6), ("t3", 3)]:
            script = f"tests/{module}.py"
            with (
                self.subTest(module=module),
                patch.object(sys, "platform", "linux"),
                patch.object(sys, "argv", [script, "-v"]),
                patch.object(sys, "path", ["tests", *sys.path]),
                patch.dict(os.environ, GITHUB_ACTIONS="true"),
                patch("subprocess.run") as process,
                self.assertRaises(SystemExit) as exit_code,
            ):
                process.return_value.returncode = 1
                runpy.run_path(script, run_name="__main__")
            self.assertEqual(exit_code.exception.code, 1)
            self.assertEqual(process.call_count, workers)
            selected = []
            for call in process.call_args_list:
                command = call.args[0]
                self.assertEqual(command[:3], [sys.executable, script, "-v"])
                selected.extend(f"{module}.{case}" for case in command[3:])
            self.assertCountEqual(selected, [case for case in cases if case.startswith(module + ".")])


class CoverageParts(unittest.TestCase):
    """coverage.sh with stand-ins for Cargo, LLVM and the GitHub CLI."""

    definition = json.loads(Path("package.json").read_text(encoding="utf-8"))["scripts"]["test:coverage"]
    # What llvm-profdata prints for two functions
    functions = "Counters:\n  one:\n    Hash: 0x1\n    Counters: 2\n  two:\n    Hash: 0x2\n    Counters: 1\n"

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.bin = self.root / "toolchain" / "bin"
        self.bin.mkdir(parents=True)
        (self.root / "toolchain" / "lib").mkdir()
        (self.root / "coverage").mkdir()
        self.profiles = self.root / "target" / "llvm-cov-target"
        self.profiles.mkdir(parents=True)
        (self.root / "package.json").write_text(json.dumps({"scripts": {"test:coverage": self.definition}}), encoding="utf-8")
        self.tool("cargo", 'echo "cargo $*" >> calls')
        self.tool("node", 'echo "node $*" >> calls; exit 7')
        self.tool("rustc", f"echo {self.root / 'toolchain' / 'lib'}")
        # A merged profile names the profiles that went into it.
        self.tool("llvm-profdata", 'case "$1 $2" in "merge -f") cat "$3" > merged; mv merged "$5" ;; "show --all-functions") cat "$3" ;; *) exit 9 ;; esac')

    def tool(self, name, body):
        (self.bin / name).write_text(f"#!/bin/sh\n{body}\n", encoding="utf-8")
        (self.bin / name).chmod(0o755)

    def run_part(self, *arguments, **environment):
        path = f"{self.bin}{os.pathsep}{os.environ['PATH']}"
        command = ["bash", str(Path("scripts/ci/coverage.sh").resolve()), *arguments]
        process = subprocess.run(command, cwd=self.root, env={**os.environ, "PATH": path, **environment}, capture_output=True, text=True, timeout=30)
        calls = self.root / "calls"
        return process, calls.read_text(encoding="utf-8").splitlines() if calls.exists() else []

    def hand_over(self, **profiles):
        for name, content in profiles.items():
            (self.profiles / f"{name}.profraw").write_text(content, encoding="utf-8")

    def test_the_parts_use_the_one_definition_and_complement_each_other(self):
        options, report = re.fullmatch(r"mkdir -p coverage && cargo llvm-cov (.+?) (--lcov .+ --fail-under-lines \d+)", self.definition).groups()
        for part, tests, result in (
            ("rest", "--skip collection_workflows", self.root / "coverage" / "rest.profraw"),
            ("collection", "collection_workflows", self.profiles / "collection.profraw"),
        ):
            with self.subTest(part=part):
                self.hand_over(one="", two="")
                process, calls = self.run_part(part)
                self.assertEqual(process.returncode, 0, process.stderr)
                self.assertEqual(calls, ["cargo llvm-cov clean --workspace", f"cargo llvm-cov {options} --no-report -- {tests}"])
                self.assertEqual(result.read_text(encoding="utf-8"), "".join(f"target/llvm-cov-target/{name}.profraw\n" for name in ("one", "two")))
                (self.root / "calls").unlink()
        # Nothing counts twice: The report finds one profile of each job.
        self.assertEqual([path.name for path in self.profiles.iterdir()], ["collection.profraw"])
        self.hand_over(collection=self.functions, rest=self.functions)
        process, calls = self.run_part("report")
        self.assertEqual((process.returncode, calls), (0, [f"cargo llvm-cov report {options} {report}"]), process.stderr)

    def test_everything_at_once_runs_the_definition(self):
        process, calls = self.run_part("all")
        self.assertEqual((process.returncode, calls), (7, ["node --run test:coverage"]))

    def test_a_failed_test_or_floor_fails_the_job(self):
        self.tool("cargo", 'case "$*" in *clean*) ;; *) exit 7 ;; esac')
        self.hand_over(collection=self.functions, rest=self.functions)
        for part in ("collection", "rest", "report"):
            with self.subTest(part=part):
                self.assertEqual(self.run_part(part)[0].returncode, 7)

    def test_the_report_needs_two_profiles_of_the_same_functions(self):
        for own, rest in (
            (self.functions, None),
            (self.functions, ""),
            (self.functions, self.functions.replace("0x2", "0x3")),
            (self.functions, self.functions.replace("two", "other")),
            (self.functions, self.functions[: self.functions.index("  two")]),
            (self.functions[: self.functions.index("  two")], self.functions),
            # Without any function, there is nothing to compare.
            ("Counters:\n", "Counters:\n"),
        ):
            with self.subTest(own=own, rest=rest):
                (self.profiles / "rest.profraw").unlink(missing_ok=True)
                self.hand_over(collection=own, **({} if rest is None else {"rest": rest}))
                process, calls = self.run_part("report")
                self.assertEqual((process.returncode, calls), (1, []))

    def test_wait_ends_with_the_other_job(self):
        workflow = Path(".github/workflows/ci.yml").read_text(encoding="utf-8")
        job = re.search(r"^ +JOB: (.+)$", workflow, re.MULTILINE)[1]
        self.assertIn(f"    name: {job.replace('rest', '${{ matrix.part }}')}\n", workflow)
        self.tool("sleep", "")
        self.tool("gh", 'echo "$5" >> calls; line=$(head -n 1 answers); sed -i 1d answers; [ "$line" != error ] && echo "$line" | jq -r "$4"')

        def listed(conclusion, start="then", name=job):
            other = {"name": "Rust", "conclusion": "failure", "started_at": "other"}
            return json.dumps({"jobs": [other, {"name": name, "conclusion": conclusion, "started_at": start}]})

        passed = listed("success")
        # The answers of GitHub, the attempts asked for and the one that ran the job
        for answers, asked, ran in (
            ([listed(None), "error", listed("success", name="Rust coverage"), passed], [1, 1, 1, 1], 1),
            ([listed(None), listed("failure")], [1, 1], None),
            ([listed("cancelled")], [1], None),
            ([listed("skipped")], [1], None),
            ([passed, passed, listed("success", "before")], [2, 2, 1], 2),
            ([passed, passed, passed, listed("failure", "before")], [3, 3, 2, 1], 2),
            ([passed, passed, passed, passed], [3, 3, 2, 1], 1),
        ):
            with self.subTest(answers=answers):
                (self.root / "answers").write_text("\n".join(answers) + "\n", encoding="utf-8")
                output = self.root / "output"
                output.write_text("", encoding="utf-8")
                run = {"GITHUB_REPOSITORY": "o/r", "GITHUB_RUN_ID": "1", "GITHUB_RUN_ATTEMPT": str(asked[0])}
                process, calls = self.run_part("wait", JOB=job, GITHUB_OUTPUT=str(output), **run)
                self.assertEqual(process.returncode, 0 if ran else 1, process.stderr)
                self.assertEqual(output.read_text(encoding="utf-8"), f"attempt={ran}\n" if ran else "")
                self.assertEqual(calls, [f"repos/o/r/actions/runs/1/attempts/{n}/jobs?per_page=100" for n in asked])
                (self.root / "calls").unlink()
