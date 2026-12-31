"""Run one Windows matrix entry, rejecting stale or ambiguous selectors."""

import json
import os
import subprocess
import sys

from windows_inventory import inventory


def selection(raw, tests):
    try:
        cases = json.loads(raw)
    except (TypeError, ValueError):
        raise ValueError("CI_TESTS must be valid JSON") from None
    if not isinstance(cases, list) or not cases or not all(isinstance(case, str) for case in cases):
        raise ValueError("CI_TESTS must be a nonempty array of test IDs")
    if len(cases) != len(set(cases)):
        raise ValueError("Duplicate test in CI_TESTS")
    if set(cases) - tests.keys():
        raise ValueError("Unknown test in CI_TESTS")
    return cases


def run(tests, cases):
    targets = sorted({tests[case][0] for case in cases})
    cargo = ["cargo", "test", "--locked", "--no-fail-fast"]
    for target in targets:
        cargo.extend(["--test", target])

    # A libtest filter matching nothing exits successfully. Check the entire
    # compiled inventory, including tests this shard will leave to another job.
    expected = {name for target, name in tests.values() if target in targets}
    listing = subprocess.run(
        [*cargo, "--", "--list", "--format", "terse"],
        check=True, stdout=subprocess.PIPE, text=True, encoding="utf-8",
    )
    if sorted(listing.stdout.splitlines()) != sorted(f"{name}: test" for name in expected):
        raise ValueError("The Windows libtest inventory differs from the plan")

    names = sorted({tests[case][1] for case in cases})
    env = os.environ.copy()
    env["FORGEMAP_WINDOWS_CASES"] = "\n".join(case for case in cases if tests[case][0] == "collection")
    return subprocess.run([*cargo, "--", "--exact", *names], env=env).returncode


if __name__ == "__main__":
    if sys.platform != "win32" or os.environ.get("GITHUB_ACTIONS") != "true":
        sys.exit("The Windows shard runner requires GitHub Actions on Windows")
    try:
        tests = inventory()
        sys.exit(run(tests, selection(os.environ.get("CI_TESTS"), tests)))
    except ValueError as error:
        sys.exit(str(error))
