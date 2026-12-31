"""Run one Windows matrix entry, rejecting stale or ambiguous selectors."""

import json
import os
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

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


def build(targets):
    cargo = ["cargo", "test", "--locked", "--no-run", "--message-format=json-render-diagnostics"]
    for target in targets:
        cargo.extend(["--test", target])
    output = subprocess.run(cargo, check=True, stdout=subprocess.PIPE, text=True, encoding="utf-8")
    binaries = {}
    for line in output.stdout.splitlines():
        message = json.loads(line)
        if message["reason"] != "compiler-artifact" or message["target"]["kind"] != ["test"]:
            continue
        name = message["target"]["name"]
        if not message.get("executable") or name in binaries:
            raise ValueError(f"Expected one test binary for {name}")
        binaries[name] = message["executable"]
    if binaries.keys() != set(targets):
        raise ValueError("The compiled Windows targets differ from the plan")
    return binaries


def run(tests, cases):
    targets = sorted({tests[case][0] for case in cases})
    binaries = build(targets)

    # libtest succeeds when a filter matches nothing. Check each whole target
    # before starting any tests, using exactly the executable that will run.
    for target, binary in binaries.items():
        expected = {name for suite, name in tests.values() if suite == target}
        listing = subprocess.run(
            [binary, "--list", "--format", "terse"],
            check=True, stdout=subprocess.PIPE, text=True, encoding="utf-8",
        )
        if sorted(listing.stdout.splitlines()) != sorted(f"{name}: test" for name in expected):
            raise ValueError(f"The Windows libtest inventory for {target} differs from the plan")

    def execute(target):
        selected = [case for case in cases if tests[case][0] == target]
        names = sorted({tests[case][1] for case in selected})
        env = os.environ.copy()
        if target == "collection":
            env["FORGEMAP_WINDOWS_CASES"] = "\n".join(selected)
        return subprocess.run([binaries[target], "--exact", *names], env=env).returncode

    # Fixtures use independent temporary directories. Wait for every suite so
    # failures in one target do not hide the diagnostics from another.
    with ThreadPoolExecutor(max_workers=len(targets)) as pool:
        results = list(pool.map(execute, targets))
    return next((code for code in results if code), 0)


if __name__ == "__main__":
    if sys.platform != "win32" or os.environ.get("GITHUB_ACTIONS") != "true":
        sys.exit("The Windows shard runner requires GitHub Actions on Windows")
    try:
        tests = inventory()
        sys.exit(run(tests, selection(os.environ.get("CI_TESTS"), tests)))
    except ValueError as error:
        sys.exit(str(error))
