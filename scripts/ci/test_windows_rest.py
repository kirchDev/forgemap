"""Cargo integration tests added later must join the Windows gate automatically."""

import runpy
import unittest
from pathlib import Path

commands = runpy.run_path(str(Path(__file__).with_name("windows-rest.py")))["commands"]


def metadata(*tests):
    targets = [{"name": t, "kind": ["test"], "test": True} for t in tests]
    return {"packages": [{"name": "forgemap", "targets": targets}]}


class CargoTargets(unittest.TestCase):
    def test_only_the_two_explicit_partitions_are_removed(self):
        plan = metadata("windows", "deletion", "future", "collection", "commands")
        regular, docs = commands(plan)
        self.assertEqual(regular, [
            "cargo", "test", "--locked", "--no-fail-fast", "--lib", "--bins",
            "--test", "commands", "--test", "future", "--test", "windows",
        ])
        self.assertEqual(docs, ["cargo", "test", "--locked", "--doc"])

    def test_revisit_the_plan_when_targets_or_workspace_change(self):
        for plan in [metadata("deletion"), metadata("collection"), {"packages": []}]:
            with self.subTest(plan=plan), self.assertRaises(ValueError):
                list(commands(plan))

    def test_compile_examples_and_run_opted_in_examples(self):
        plan = metadata("collection", "deletion")
        plan["packages"][0]["targets"].extend([
            {"name": "one", "kind": ["example"], "test": False},
            {"name": "two", "kind": ["example"], "test": True},
        ])
        build, regular, _ = commands(plan)
        self.assertEqual(build, ["cargo", "build", "--locked", "--example", "one"])
        self.assertEqual(regular[-2:], ["--example", "two"])
