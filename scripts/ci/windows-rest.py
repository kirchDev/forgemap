"""Run Cargo's normal test selection except the two separately sharded targets."""

import json
import subprocess
import sys

SHARDED = {"collection", "deletion"}


def commands(metadata):
    packages = metadata["packages"]
    if len(packages) != 1 or packages[0]["name"] != "forgemap":
        raise ValueError("Check Windows test selection after workspace changes")
    targets = packages[0]["targets"]
    tests = {t["name"] for t in targets if t["kind"] == ["test"] and t["test"]}
    if not SHARDED <= tests:
        raise ValueError("Expected the collection and deletion integration suites")
    args = ["cargo", "test", "--locked", "--no-fail-fast", "--lib", "--bins"]
    for name in sorted(tests - SHARDED):
        args.extend(["--test", name])
    for target in targets:
        if target["kind"] == ["example"]:
            # Cargo also builds examples by default to guard against bit rot.
            if target["test"]:
                args.extend(["--example", target["name"]])
            else:
                yield ["cargo", "build", "--locked", "--example", target["name"]]
    yield args
    yield ["cargo", "test", "--locked", "--doc"]


if __name__ == "__main__":
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--no-deps"]
    ))
    results = [subprocess.run(args).returncode for args in commands(metadata)]
    sys.exit(int(any(results)))
