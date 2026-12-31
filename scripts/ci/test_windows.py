"""Offline Windows shard contracts. Run from the repository root with Python 3.13."""

import ast
import json
import math
import os
import runpy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from windows_inventory import inventory, rust_tests

HERE = Path(__file__).resolve().parent
RUNNER = runpy.run_path(str(HERE / "windows-run.py"))


class WindowsTests(unittest.TestCase):
    def test_planner_covers_every_declared_method_and_rust_test(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "output"
            subprocess.run(
                [sys.executable, HERE / "windows-plan.py"],
                env={**os.environ, "GITHUB_OUTPUT": str(output)}, check=True,
            )
            plan = dict(line.split("=", 1) for line in output.read_text(encoding="utf-8").splitlines())
        cases, timings = json.loads(plan["tests"]), json.loads(plan["timings"])
        self.assertCountEqual(cases, inventory().keys())
        self.assertCountEqual(cases, timings.keys())
        self.assertTrue(all(math.isfinite(seconds) and seconds > 0 for seconds in timings.values()))

        # Check declarations independently of discovery on the planner's OS.
        declared = []
        for source in Path("tests").glob("*.py"):
            tree = ast.parse(source.read_text(encoding="utf-8"))
            for suite in (node for node in ast.walk(tree) if isinstance(node, ast.ClassDef)):
                for method in ast.walk(suite):
                    if isinstance(method, ast.FunctionDef) and method.name.startswith("test"):
                        declared.append(f"{source.stem}.{suite.name}.{method.name}")
        self.assertCountEqual(declared, [case for case in cases if "::" not in case])
        for target in ("deletion", "windows"):
            selected = [case for case in cases if case.startswith(target + "::")]
            source = Path(f"tests/{target}.rs").read_text(encoding="utf-8")
            self.assertEqual(len(selected), source.count("#[test]"))
            self.assertGreater(len(selected), 1)

    def test_malformed_missing_duplicate_and_unknown_ids_fail(self):
        tests = inventory()
        valid = next(iter(tests))
        for raw in (None, "", "{", "null", "true", "{}", "[]", '[""]', "[{}]", "[1]",
                    json.dumps(valid), json.dumps([valid, valid]), json.dumps([valid, valid[:-1]])):
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                RUNNER["selection"](raw, tests)

    def test_missing_and_duplicate_python_suites_fail_discovery(self):
        discovered = unittest.TestLoader().discover("tests", pattern="*.py")
        suites = [suite for suite in discovered if suite.countTestCases()]
        for invalid in ([], suites[:-1], suites * 2):
            with patch.object(unittest.TestLoader, "discover", return_value=invalid):
                with self.assertRaises(ValueError):
                    inventory()

    def test_rust_discovery_includes_new_tests_and_rejects_ambiguous_source(self):
        test = "#[test]\nfn added() {}\n"
        with patch.object(Path, "read_text", return_value=test):
            self.assertEqual(rust_tests("deletion")[1], ["added"])
        for source in ("", test * 2, test + "#[test]\n#[ignore]\nfn hidden() {}"):
            with patch.object(Path, "read_text", return_value=source), self.assertRaises(ValueError):
                rust_tests("deletion")

    @staticmethod
    def artifact(name, executable):
        return json.dumps({"reason": "compiler-artifact", "target": {"kind": ["test"], "name": name},
                           "executable": executable})

    def test_only_exact_selected_names_run_and_failure_propagates(self):
        tests = inventory()
        wrapper = ("collection", "collection_workflows")
        cases = [case for case in tests if tests[case] == wrapper][:2]
        deletion = next(case for case in tests if case.startswith("deletion::"))
        windows = next(case for case in tests if case.startswith("windows::"))
        selected = RUNNER["selection"](json.dumps([*cases, deletion, windows]), tests)
        targets = ["collection", "deletion", "windows"]

        def invoke(args, **kwargs):
            if args[0] == "cargo":
                artifacts = [self.artifact(name, name + ".exe") for name in targets]
                artifacts.append(json.dumps({"reason": "build-finished", "success": True}))
                return subprocess.CompletedProcess(args, 0, stdout="\n".join(artifacts))
            if args[1] == "--list":
                names = {name for target, name in tests.values() if args[0] == target + ".exe"}
                listing = "".join(f"{name}: test\n" for name in sorted(names))
                return subprocess.CompletedProcess(args, 0, stdout=listing)
            return subprocess.CompletedProcess(args, 101 if args[0] == "deletion.exe" else 0)

        with patch("subprocess.run", side_effect=invoke) as cargo:
            self.assertEqual(RUNNER["run"](tests, selected), 101)
        build, *calls = cargo.call_args_list
        self.assertEqual(build.args[0], ["cargo", "test", "--locked", "--no-run",
                         "--message-format=json-render-diagnostics", "--test", "collection",
                         "--test", "deletion", "--test", "windows"])
        self.assertTrue(build.kwargs["check"])
        self.assertCountEqual([c.args[0] for c in calls[:3]],
                              [[t + ".exe", "--list", "--format", "terse"] for t in targets])
        self.assertCountEqual([c.args[0] for c in calls[3:]],
                              [[tests[case][0] + ".exe", "--exact", tests[case][1]]
                               for case in (cases[0], deletion, windows)])
        execute = next(c for c in calls[3:] if c.args[0][0] == "collection.exe")
        self.assertEqual(execute.kwargs["env"]["FORGEMAP_WINDOWS_CASES"].splitlines(), cases)

    def test_missing_extra_and_duplicate_executables_fail_before_listing(self):
        artifact = self.artifact("deletion", "deletion.exe")
        for output in ("", "bad JSON", self.artifact("deletion", None), artifact + "\n" + artifact,
                       artifact + "\n" + self.artifact("other", "other.exe")):
            with self.subTest(output=output), patch("subprocess.run") as cargo:
                cargo.return_value.stdout = output
                with self.assertRaises(ValueError):
                    RUNNER["build"](["deletion"])
                cargo.assert_called_once()

    def test_zero_matches_new_compiled_tests_and_duplicates_fail_before_execution(self):
        tests = {"deletion::one": ("deletion", "one")}
        for listing in ("", "renamed: test\n", "one: test\nnew: test\n", "one: test\none: test\n"):
            with self.subTest(listing=listing), patch("subprocess.run") as cargo:
                cargo.side_effect = [
                    subprocess.CompletedProcess([], 0, stdout=self.artifact("deletion", "test.exe")),
                    subprocess.CompletedProcess([], 0, stdout=listing),
                ]
                with self.assertRaises(ValueError):
                    RUNNER["run"](tests, list(tests))
                self.assertEqual(cargo.call_count, 2)


if __name__ == "__main__":
    unittest.main()
