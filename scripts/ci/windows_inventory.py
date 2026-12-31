"""Map each Windows shard ID to its Cargo target and exact libtest name."""

import re
import unittest
from pathlib import Path


SHARDED = ("collection", "deletion", "windows")


def rust_tests(target):
    # The Linux planner has no Windows binaries. Only accept the plain top-level
    # tests we can name here. The runner also compares against libtest --list.
    source = Path(f"tests/{target}.rs").read_text(encoding="utf-8")
    names = re.findall(r"^#\[test\]\s+fn (\w+)\(\)", source, re.MULTILINE)
    if not names or len(set(names)) != source.count("#[test]"):
        raise ValueError(f"Unrecognized or duplicate #[test] in tests/{target}.rs")
    return source, names


def case_ids(suite):
    for case in suite:
        if isinstance(case, unittest.TestSuite):
            yield from case_ids(case)
        else:
            yield case.id()


def inventory():
    source, wrappers = rust_tests("collection")
    calls = re.findall(r'fn (\w+)\(\)\s*\{\s*run\("(\w+)"\);\s*\}', source)
    by_module = {module: wrapper for wrapper, module in calls}
    if len(calls) != len(wrappers) or set(by_module.values()) != set(wrappers):
        raise ValueError("Expected one Python suite per collection wrapper")

    # Discover skipped tests too. unittest decides which skips apply on Windows.
    loader = unittest.TestLoader()
    cases = list(case_ids(loader.discover("tests", pattern="*.py")))
    if loader.errors:
        raise ValueError("\n".join(loader.errors))
    if {case.partition(".")[0] for case in cases} != set(by_module):
        raise ValueError("Python test modules and collection wrappers disagree")
    if len(cases) != len(set(cases)) or any(not re.fullmatch(r"\w+\.\w+\.\w+", case) for case in cases):
        raise ValueError("Expected unique module.Class.method IDs")

    tests = {case: ("collection", by_module[case.partition(".")[0]]) for case in cases}
    for target in SHARDED:
        if target != "collection":
            _, names = rust_tests(target)
            tests.update({f"{target}::{name}": (target, name) for name in names})
    return tests
