"""Prepare the Windows test programs or run one verified matrix entry."""

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tarfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from windows_inventory import SHARDED, inventory

# Cargo's target/ can be restored from a different run. Only put fresh
# output in this run's transfer directory.
BUNDLE = Path("dist/windows-fixtures")
# The groups have no checkout. Everything they run comes from this archive,
# and ci.yml checks its digest before unpacking it.
ARCHIVE = Path("dist/windows-fixtures.tar")
SOURCES = ("scripts/ci/windows-run.py", "scripts/ci/windows_inventory.py", "tests")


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
    output = subprocess.run(cargo, capture_output=True, text=True, encoding="utf-8", errors="replace")
    # Cargo's verbose mode explains which dependencies needed rebuilding.
    for line in (output.stderr or "").splitlines():
        if not line.lstrip().startswith(("Fresh ", "Running `")):
            print(line, file=sys.stderr)
    output.check_returncode()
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


def identity():
    # Cargo embeds the absolute executable path. The shim embeds Git's shell.
    # Require the same workspace location and Git installation on every worker.
    git = subprocess.check_output(["git", "--exec-path"], text=True).strip()
    return [os.environ["GITHUB_REPOSITORY"], os.environ["GITHUB_RUN_ID"],
            os.environ["GITHUB_SHA"], str(Path.cwd()), git]


def prepare():
    binaries = build(SHARDED)
    BUNDLE.mkdir(parents=True)
    for target, binary in binaries.items():
        shutil.copyfile(binary, BUNDLE / f"{target}.exe")
    shutil.copyfile("target/debug/forgemap.exe", BUNDLE / "forgemap.exe")
    # Match tests/shim/mod.rs once on the builder. Shards need no Rust install.
    git = subprocess.check_output(["git", "--exec-path"], text=True).strip()
    shell = Path(git).parents[2] / "usr/bin/sh.exe"
    if not shell.is_file():
        raise ValueError("Cannot locate the shell of Git for Windows")
    # MSVC can create auxiliary files next to the executable. Transfer only
    # the launcher.
    launcher = BUNDLE.parent / "launcher.exe"
    subprocess.run(
        ["rustc", "--edition=2024", "-Ctarget-feature=+crt-static", "-o",
         launcher, "tests/shim/program.rs"],
        env={**os.environ, "FIXTURE_SH": str(shell)}, check=True,
    )
    shutil.copyfile(launcher, BUNDLE / "launcher.exe")
    (BUNDLE / "identity.json").write_text(json.dumps(identity()), encoding="utf-8")
    with tarfile.open(ARCHIVE, "w") as archive:
        for path in (BUNDLE, *SOURCES):
            archive.add(path)
    with ARCHIVE.open("rb") as archive:
        digest = hashlib.file_digest(archive, "sha256").hexdigest()
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        print(f"digest={digest}", file=output)


def unpack():
    if json.loads((BUNDLE / "identity.json").read_text(encoding="utf-8")) != identity():
        raise ValueError("Windows test bundle does not match this build")
    Path("target/debug").mkdir(parents=True, exist_ok=True)
    shutil.copyfile(BUNDLE / "forgemap.exe", "target/debug/forgemap.exe")
    return {target: str(BUNDLE / f"{target}.exe") for target in SHARDED}


def run(tests, cases, binaries):
    targets = sorted({tests[case][0] for case in cases})

    # libtest succeeds when a filter matches nothing. Check each whole target
    # before starting any tests, using exactly the executable that will run.
    def check(target):
        binary = binaries[target]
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
        env["FORGEMAP_TEST_SHIM"] = str(BUNDLE.absolute() / "launcher.exe")
        if target == "collection":
            env["FORGEMAP_WINDOWS_CASES"] = "\n".join(selected)
        return subprocess.run([binaries[target], "--exact", *names], env=env).returncode

    # Fixtures use independent temporary directories. Wait for every suite so
    # failures in one target do not hide the diagnostics from another.
    with ThreadPoolExecutor(max_workers=len(targets)) as pool:
        if os.environ.get("CHECK_IN_PARALLEL") == "true":
            list(pool.map(check, targets))
        else:
            for target in targets:
                check(target)
        results = list(pool.map(execute, targets))
    return next((code for code in results if code), 0)


if __name__ == "__main__":
    if sys.platform != "win32" or os.environ.get("GITHUB_ACTIONS") != "true":
        sys.exit("The Windows shard runner requires GitHub Actions on Windows")
    try:
        if sys.argv[1:] == ["--prepare"]:
            prepare()
        elif not sys.argv[1:]:
            tests = inventory()
            cases = selection(os.environ.get("CI_TESTS"), tests)
            sys.exit(run(tests, cases, unpack()))
        else:
            raise ValueError("Expected --prepare or no arguments")
    except ValueError as error:
        sys.exit(str(error))
