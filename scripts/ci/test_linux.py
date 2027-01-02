"""Both Linux entry points must partition their own complete test module."""

import os
import runpy
import sys
import unittest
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

    def test_partial_coverage_runs_the_whole_collection_once(self):
        script = "tests/collection.py"
        selected = []
        for half in ("first", "second"):
            with (
                self.subTest(half=half),
                patch.object(sys, "platform", "linux"),
                patch.object(sys, "argv", [script, "-v"]),
                patch.object(sys, "path", ["tests", *sys.path]),
                patch.dict(os.environ, GITHUB_ACTIONS="true", FORGEMAP_COVERAGE_HALF=half),
                patch("subprocess.run") as process,
                self.assertRaises(SystemExit) as exit_code,
            ):
                process.return_value.returncode = 0
                runpy.run_path(script, run_name="__main__")
            self.assertEqual(exit_code.exception.code, 0)
            self.assertGreater(process.call_count, 0)
            for call in process.call_args_list:
                selected.extend(f"collection.{case}" for case in call.args[0][3:])
        self.assertCountEqual(selected, [case for case in inventory() if case.startswith("collection.")])
