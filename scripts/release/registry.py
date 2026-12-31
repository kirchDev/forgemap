"""Publish only missing versions. Never infer absence from a failed lookup."""

import base64
import hashlib
import http.client
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
from itertools import chain, repeat
from pathlib import Path

from assets import binary, verify_signed
from common import (
    ARCHIVES, RELEASE, TARGETS, check_source, output, parallel, require, sha256, version_key,
)

# npm lists an accepted version only after a malware scan, about 75 to 853
# seconds later in 72 past uploads. Wait for at most 30 minutes.
SCAN = 30 * 60


def read(host, path):
    conn = http.client.HTTPSConnection(host, timeout=10)
    try:
        conn.request("GET", path, headers={
            "User-Agent": "forgemap-release (github.com/kirchDev/forgemap)",
            "Cache-Control": "no-cache",
        })
        response = conn.getresponse()
        if response.status == 429 or response.status >= 500:
            raise OSError("Temporary registry failure")
        # All six npm packages and the crate already exist. Even a 404 for
        # the entire package cannot authorize a first publication here.
        require(response.status == 200, f"{host} lookup returned HTTP {response.status}")
        return response.read()
    finally:
        conn.close()


def needs_publish(name, inspect, *, before, limit=None):
    """Two consistent misses permit one write. Once seen, only poll for visibility.

    A limit in seconds replaces the six reads and includes the time of slow ones.
    No read starts after it, so only the last one can still end later.
    """
    previous, reads, start = None, 0, time.monotonic()
    for delay in (0, 1, 2, 4, 8, 15) if limit is None else chain([0], repeat(5)):
        if limit is not None and time.monotonic() - start + delay >= limit:
            break
        if delay:
            time.sleep(delay)
        reads += 1
        try:
            state = inspect()
        except (OSError, http.client.HTTPException):
            state = "unavailable"
        if state == "verified":
            print(f"Verified {name}", flush=True)
            return False
        if state == "pending":
            before = False
        if before and state == previous == "missing":
            return True
        previous = state
    raise ValueError(f"Could not verify {name} after {reads} reads ({previous})")


def crate_checksum(version):
    root = f"forgemap-{version}"
    path = Path(f"target/package/{root}.crate")
    with tarfile.open(path, "r:gz") as archive:
        vcs = json.load(archive.extractfile(f"{root}/.cargo_vcs_info.json"))["git"]
        require(vcs["sha1"] == os.environ["GITHUB_SHA"] and not vcs.get("dirty"),
                "Crate does not identify the clean release commit")
        require(archive.getmember(f"{root}/Cargo.lock").isfile(), "Crate is missing Cargo.lock")
    return sha256(path)


def inspect_crate(version, checksum):
    require(re.fullmatch(r"[a-f0-9]{64}", checksum), "Missing staged crate checksum")
    # Use the same sparse index and SHA-256 as cargo install.
    lines = read("index.crates.io", "/fo/rg/forgemap").splitlines()
    entries = [json.loads(line) for line in lines]
    require(entries and all(item["name"] == "forgemap" and item["vers"] for item in entries),
            "Invalid crates.io index")
    found = [item for item in entries if item["vers"] == version]
    if not found:
        return "missing"
    require(len(found) == 1 and found[0]["cksum"] == checksum and found[0]["yanked"] is False,
            "Conflicting or yanked forgemap crate")
    return "verified"


def manifest_for(package, platform):
    common = {key: package[key] for key in ("version", "license", "repository", "homepage", "description")}
    # Keep the published manifest key order. It contributes to npm archive integrity.
    if platform == "launcher":
        deps = {f"@kirchdev/forgemap-{p}": package["version"] for p in TARGETS}
        return dict(common, name="forgemap", bin={"forgemap": "bin/forgemap.mjs"},
                    files=["bin"], optionalDependencies=deps)
    system, cpu = platform.split("-")
    return dict(common, name=f"@kirchdev/forgemap-{platform}", os=[system], cpu=[cpu],
                preferUnplugged=True, files=["bin"])


def pack(parent, platform, package):
    directory = parent / platform
    (directory / "bin").mkdir(parents=True)
    if platform == "launcher":
        name = "forgemap.mjs"
        content = Path("npm/forgemap.mjs").read_bytes()
    else:
        name = "forgemap.exe" if platform == "win32-x64" else "forgemap"
        content = binary(RELEASE / ARCHIVES[platform], platform)
    executable = directory / "bin" / name
    executable.write_bytes(content)
    # Match the checked-in launcher mode. npm creates the executable bin link.
    mode = 0o644 if platform == "launcher" else 0o755
    executable.chmod(mode)
    shutil.copyfile("LICENSE", directory / "LICENSE")
    manifest = manifest_for(package, platform)
    (directory / "package.json").write_text(json.dumps(manifest, indent=2) + "\n")
    # npm writes only inside its private directory. No project configuration,
    # credentials or lifecycle scripts participate in constructing the archive.
    subprocess.run(["npm", "pack", "--offline", "--ignore-scripts", "--workspaces=false", "--silent"],
                   cwd=directory, env={"PATH": os.environ["PATH"], "HOME": str(directory)},
                   check=True)
    archive, = directory.glob("*.tgz")
    with tarfile.open(archive, "r:gz") as tar:
        member = f"package/bin/{name}"
        require(sorted(tar.getnames()) == sorted(["package/LICENSE", "package/package.json", member])
                and all(entry.isfile() for entry in tar.getmembers())
                and tar.getmember(member).mode == mode
                and tar.extractfile(member).read() == content
                and json.load(tar.extractfile("package/package.json")) == manifest,
                f"Unexpected npm package contents for {platform}")
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha512").digest()
    return manifest, archive, "sha512-" + base64.b64encode(digest).decode()


def npm_tag(version):
    # The self-updater reads latest, which must stay on the stable channel.
    return "next" if "-" in version else "latest"


def inspect_npm(manifest, integrity):
    name, version = manifest["name"], manifest["version"]
    package = json.loads(read("registry.npmjs.org", "/" + name.replace("/", "%2f")))
    versions, tags = package["versions"], package["dist-tags"]
    require(package["name"] == name and isinstance(versions, dict) and isinstance(tags, dict),
            f"Invalid npm metadata for {name}")
    tag = npm_tag(version)
    latest = tags["latest"]
    current = tags.get(tag)
    require(npm_tag(latest) == "latest", f"Prerelease on {name}@latest")
    for channel in {"latest", tag}.intersection(tags):
        value = tags[channel]
        version_key(value)
        require(versions[value]["name"] == name and versions[value]["version"] == value,
                f"Invalid npm tag for {name}")
    newer = current is not None and version_key(current) > version_key(version)
    if version not in versions:
        require(not newer and version_key(latest) < version_key(version),
                f"Refusing to move {name}@{tag} backwards")
        return "missing"
    remote = versions[version]
    for key in ("name", "version", "os", "cpu", "bin", "optionalDependencies"):
        require(remote.get(key) == manifest.get(key), f"Conflicting npm {key} for {name}@{version}")
    require(remote["dist"]["integrity"] == integrity, f"Conflicting archive for {name}@{version}")
    if current != version and not newer:
        return "pending"
    return "verified"


def publish_npm(directory, platform, package):
    manifest, archive, integrity = pack(directory, platform, package)
    name = f"{manifest['name']}@{manifest['version']}"

    def inspect():
        return inspect_npm(manifest, integrity)

    if not needs_publish(name, inspect, before=True):
        return
    upload = subprocess.run([
        "bumpthis", "publish", "npm", archive, "--tag", npm_tag(manifest["version"]), "--provenance", "--write",
    ], cwd=archive.parent)
    if upload.returncode == 0:
        print(f"npm accepted {name}. Waiting for its scan", flush=True)
        needs_publish(name, inspect, before=False, limit=SCAN)
        return
    # An upload error can follow an accepted write. Read back once more,
    # keep the command failure visible and leave any retry to the operator.
    needs_publish(name, inspect, before=False)
    upload.check_returncode()


def npm():
    verify_signed(os.environ["MANIFEST_SHA"])
    package = json.loads(Path("package.json").read_text())
    with tempfile.TemporaryDirectory() as temp:
        directory = Path(temp)
        parallel(TARGETS, lambda p: publish_npm(directory, p, package))
        publish_npm(directory, "launcher", package)


if __name__ == "__main__":
    version = check_source()
    action = sys.argv[1]
    if action == "npm":
        npm()
    elif action == "crate-checksum":
        output("checksum", crate_checksum(version))
    elif action in ("crate-before", "crate-after"):
        publish = needs_publish(f"forgemap {version}",
                                lambda: inspect_crate(version, os.environ["CRATE_SHA"]),
                                before=action == "crate-before")
        if action == "crate-before":
            output("publish", str(publish).lower())
    else:
        raise SystemExit("Unknown registry action")
