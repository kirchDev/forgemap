"""Select the CI jobs that read a file changed by a pull request.

A path without a rule, an unusual file mode or an unclear checkout selects every job.
"""

import json
import os
import re
import subprocess
from fnmatch import fnmatchcase

COVERAGE = {"coverage", "coverage-report"}
# Only the collection target starts the Python fixtures.
FIXTURES = {"rust", "windows-build", "windows"} | COVERAGE
TESTS = {"cargo", "windows-extra"} | FIXTURES
PROGRAM = {"binaries"} | TESTS
JOBS = {"node", "site", "delivery"} | PROGRAM
# A push only warms caches. These jobs fill none.
PULL_REQUEST_ONLY = {"windows", "coverage-report", "site", "delivery"}

# The jobs that read a path, besides Node, which always runs. A final slash covers
# a directory, a star stays within one. Only add a path when every reader is known.
RULES = {
    "src/": PROGRAM,
    "tests/shim/": PROGRAM,
    "Cargo.lock": PROGRAM,
    "Cargo.toml": PROGRAM,
    "skills/": TESTS,
    "tests/*.rs": TESTS,
    "tests/*.py": FIXTURES,
    "package.json": COVERAGE | {"site"},
    "pnpm-lock.yaml": COVERAGE,
    "apps/www/": {"site"},
    "docs/": {"site"},
    "forgemap.schema.json": {"site"},
    "scripts/release/": {"delivery"},
    ".github/workflows/binaries.yml": {"binaries"},
    ".github/workflows/release.yml": {"delivery"},
    ".github/workflows/site.yml": {"site"},
    "AGENTS.md": set(),
    "CONTRIBUTING.md": set(),
    "README.md": set(),
}


def matches(pattern, path):
    if pattern.endswith("/"):
        return path.startswith(pattern)
    return fnmatchcase(path, pattern) and path.count("/") == pattern.count("/")


def select(changes):
    if not changes:
        raise ValueError("Found no changed files")
    jobs = {"node"}
    for entry, path in changes:
        # A symlink, executable, submodule or type change can affect other jobs.
        if not re.fullmatch(r":(000000|100644) (000000|100644) \w+ \w+ [AMD]", entry):
            raise ValueError(f"Unusual file mode for {path!r}")
        readers = [RULES[pattern] for pattern in RULES if matches(pattern, path)]
        if not readers:
            raise ValueError(f"No rule covers {path!r}")
        jobs = jobs.union(*readers)
    return jobs


def git(*args):
    return subprocess.run(["git", *args], check=True, stdout=subprocess.PIPE).stdout.decode()


def changed_files():
    with open(os.environ["GITHUB_EVENT_PATH"], encoding="utf-8") as event:
        pull_request = json.load(event)["pull_request"]
    base, head = pull_request["base"]["sha"], pull_request["head"]["sha"]
    merge = os.environ["GITHUB_SHA"]
    # A stale event and a checkout without both parents cannot prove a diff.
    if git("show", "-s", "--format=%H %P", "HEAD").split() != [merge, base, head]:
        raise ValueError("HEAD does not merge this head into this base")
    diff = git("diff", "--raw", "-z", "--no-renames", "--no-ext-diff",
               "--ignore-submodules=none", base, merge, "--")
    fields = diff.split("\0")[:-1]
    return list(zip(fields[::2], fields[1::2], strict=True))


def plan():
    if os.environ["GITHUB_EVENT_NAME"] != "pull_request":
        return JOBS - PULL_REQUEST_ONLY
    try:
        return select(changed_files())
    except Exception as error:
        print(f"::notice::Running every job. {error}")
        return JOBS


if __name__ == "__main__":
    selected = plan()
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        print("jobs=" + json.dumps({job: job in selected for job in sorted(JOBS)}), file=output)
