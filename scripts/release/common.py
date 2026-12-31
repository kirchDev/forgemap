"""Release identities shared by the draft and the three publishers. Python 3.11+."""

import hashlib
import json
import os
import re
import subprocess
import sys
import tomllib
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

TARGETS = {
    "linux-x64": "x86_64-unknown-linux-musl",
    "linux-arm64": "aarch64-unknown-linux-musl",
    "darwin-x64": "x86_64-apple-darwin",
    "darwin-arm64": "aarch64-apple-darwin",
    "win32-x64": "x86_64-pc-windows-msvc",
}
RELEASE = Path("dist/release")
ARCHIVES = {platform: f"forgemap-{target}.tar.gz" for platform, target in TARGETS.items()}
EXTRAS = ("install.sh", "forgemap.schema.json")
PAYLOAD = (*sorted(ARCHIVES.values()), *EXTRAS)
SIGNED = (*PAYLOAD, "SHA256SUMS")
FILES = {*SIGNED, *(f"{name}.sig" for name in SIGNED)}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def output(key, value):
    with open(os.environ["GITHUB_OUTPUT"], "a") as stream:
        print(f"{key}={value}", file=stream)


def parallel(items, work):
    """Wait for every independent target, even when another one fails."""
    errors = []
    with ThreadPoolExecutor(max_workers=5) as pool:
        futures = {pool.submit(work, item): item for item in items}
        for future in as_completed(futures):
            try:
                future.result()
            except Exception as error:
                message = f"{futures[future]}: {error}"
                print(f"::error::{message}", flush=True)
                errors.append(message)
    require(not errors, "Failed targets: " + ", ".join(errors))


def version_key(version):
    """Compare release versions without treating 0.9 as newer than 0.10."""
    core, sep, pre = version.partition("-")
    parts = core.split(".")
    require(len(parts) == 3 and all(re.fullmatch(r"0|[1-9][0-9]*", x) for x in parts),
            "Expected a canonical release version")
    identifiers = []
    if sep:
        for x in pre.split("."):
            require(re.fullmatch(r"[a-zA-Z0-9-]+", x) and
                    not (x.isdigit() and x.startswith("0") and len(x) > 1),
                    "Invalid prerelease identifier")
            identifiers.append((0, int(x)) if x.isdigit() else (1, x))
    return (*map(int, parts), not sep, identifiers)


def check_manifests(version):
    """All three manifests must name this version of forgemap."""
    package = json.loads(Path("package.json").read_text())
    crate = tomllib.loads(Path("Cargo.toml").read_text())["package"]
    locked = tomllib.loads(Path("Cargo.lock").read_text())["package"]
    for manifest in (crate, package):
        require(manifest["name"] == "forgemap" and manifest["version"] == version,
                f"Expected forgemap {version} in both package manifests")
    require([p["version"] for p in locked if p["name"] == "forgemap" and "source" not in p]
            == [version], "Cargo.lock does not match the release")


def check_source():
    """Always execute the helpers from github.sha. Resolve the remote tag independently."""
    tag = os.environ["TAG"]
    revision = os.environ["GITHUB_SHA"]
    require(tag.startswith("v"), "Expected a version tag")
    version = tag[1:]
    version_key(version)
    require(subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip() == revision,
            "The checkout differs from the triggering revision")
    ref = f"refs/tags/{tag}"
    remote = subprocess.check_output(
        ["git", "ls-remote", "--exit-code", "origin", ref, ref + "^{}"], text=True
    )
    refs = {name: sha for sha, name in (line.split() for line in remote.splitlines())}
    require(ref in refs and refs.get(ref + "^{}", refs[ref]) == revision,
            f"{tag} does not point to the triggering revision")
    check_manifests(version)
    return version


def raised_version():
    """Only the release PR raises the version on main."""
    before, after = (json.loads(subprocess.check_output(["git", "show", f"{revision}:package.json"]))["version"]
                     for revision in ("HEAD^1", "HEAD"))
    return after if version_key(after) > version_key(before) else ""


def new_version():
    """Name the version to build before its tag exists."""
    if version := raised_version():
        output("tag", "v" + version)


def preflight():
    """The builds start before the tag exists. Stop unless they compile what it names."""
    tag, building = os.environ["TAG"], os.environ["BUILD_TAG"]
    require(building == tag, f"The draft is {tag}, but this run builds {building or 'nothing'}")
    check_source()


if __name__ == "__main__":
    {"new-version": new_version, "preflight": preflight,
     "check-raised-version": lambda: check_manifests(raised_version())}[sys.argv[1]]()
