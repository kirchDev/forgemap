"""Check the native build set before signing and verify the draft before publication."""

import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import time
import zipfile
from datetime import datetime
from hashlib import sha256 as digest

from common import (
    ARCHIVES, EXTRAS, FILES, PAYLOAD, RELEASE, SIGNED, TARGETS,
    check_source, output, parallel, require, sha256,
)


def api(path):
    return subprocess.check_output(["gh", "api", f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}"])


def select_binaries():
    # Check the producing attempt in the artifact name and bound its creation
    # by the version job and the next attempt. Artifact IDs do not imply chronology.
    run = int(os.environ["GITHUB_RUN_ID"])
    build = int(os.environ["BUILD_ATTEMPT"])
    current = int(os.environ["GITHUB_RUN_ATTEMPT"])
    require(1 <= build <= current, "Invalid build attempt")
    path = f"actions/runs/{run}"

    def started(attempt):
        info = json.loads(api(f"{path}/attempts/{attempt}"))
        require(info["id"] == run and info["run_attempt"] == attempt and
                info["head_sha"] == os.environ["GITHUB_SHA"] and
                info["event"] == "push" and info["head_branch"] == "main",
                "Expected this release run on main at the triggering revision")
        return datetime.fromisoformat(info["run_started_at"])

    start = started(build)
    end = started(build + 1) if build < current else None
    data = json.loads(api(f"{path}/artifacts?per_page=100"))
    require(data["total_count"] == len(data["artifacts"]), "Incomplete build artifact inventory")
    found = {}
    for item in data["artifacts"]:
        name = item["name"]
        if not name.startswith("binary-"):
            continue
        created = datetime.fromisoformat(item["created_at"])
        if created < start:
            continue
        require(not end or created < end, "Mixed builds. Re-run the version job and all native jobs together")
        source = item["workflow_run"]
        require(source["id"] == run and source["head_sha"] == os.environ["GITHUB_SHA"]
                and source["head_branch"] == "main" and source["head_repository_id"]
                == source["repository_id"] == int(os.environ["GITHUB_REPOSITORY_ID"]),
                f"Wrong source for {name}")
        require(name not in found and item["expired"] is False, f"Duplicate or expired {name}")
        found[name] = item
    require(set(found) == {f"binary-{build}-{target}" for target in TARGETS.values()},
            "Expected exactly five native artifacts from one build attempt")
    return {p: found[f"binary-{build}-{t}"] for p, t in TARGETS.items()}


def binary(archive, platform):
    name = "forgemap.exe" if platform == "win32-x64" else "forgemap"
    with tarfile.open(archive, "r:gz") as tar:
        entries = tar.getmembers()
        require(len(entries) == 1 and entries[0].name == name and entries[0].isfile()
                and entries[0].size > 0, f"Expected only {name} in {archive.name}")
        return tar.extractfile(entries[0]).read()


def download(platform, item):
    name = ARCHIVES[platform]
    data = api(f"actions/artifacts/{int(item['id'])}/zip")
    require(item["digest"] == "sha256:" + digest(data).hexdigest(),
            f"GitHub artifact digest mismatch for {platform}")
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        require(archive.namelist() == [name], f"Unexpected files in binary-{TARGETS[platform]}")
        (RELEASE / name).write_bytes(archive.read(name))
    binary(RELEASE / name, platform)


def checksums():
    return "".join(f"{sha256(RELEASE / name)}  {name}\n" for name in PAYLOAD).encode()


def verify_signature(name):
    file = RELEASE / name
    signature = RELEASE / (name + ".sig")
    subprocess.run(["minisign", "-V", "-q", "-p", "minisign.pub", "-m", file, "-x", signature],
                   check=True)
    comment = f"trusted comment: forgemap tag={os.environ['TAG']} file={name} sha256={sha256(file)}"
    require(signature.read_text().splitlines()[2] == comment, f"Wrong trusted comment for {name}")


def verify_signed(expected):
    require({p.name for p in RELEASE.iterdir()} == FILES, "Incomplete or unexpected release files")
    manifest = RELEASE / "SHA256SUMS"
    require(sha256(manifest) == expected and manifest.read_bytes() == checksums(),
            "Signed checksums differ from the complete release of this run")
    for name in SIGNED:
        verify_signature(name)


def release_id():
    data = json.loads(subprocess.check_output([
        "gh", "release", "view", os.environ["TAG"], "--json", "apiUrl,tagName",
    ]))
    match = re.search(r"/releases/([0-9]+)$", data["apiUrl"])
    require(match and data["tagName"] == os.environ["TAG"], "Unexpected release identity")
    return match[1]


def snapshot(identifier):
    release = json.loads(api(f"releases/{int(identifier)}"))
    require(release["tag_name"] == os.environ["TAG"] and isinstance(release["draft"], bool),
            "Release identity changed. Inspect the release before retrying")
    if not release["draft"]:
        require(release.get("prerelease") is ("-" in os.environ["TAG"]),
                "Public release has the wrong channel")
    files = {}
    for item in release["assets"]:
        name = item["name"]
        require(name in FILES and name not in files and item["state"] == "uploaded",
                "Unexpected, duplicate or incomplete GitHub release asset")
        files[name] = item
    return release["draft"], files


def inventory(identifier, draft):
    actual, files = snapshot(identifier)
    require(actual is draft, "Release draft status changed")
    return files


def check_remote(files, *, partial=False):
    if not partial:
        require(files.keys() == FILES, "Incomplete GitHub release")
    for name, item in files.items():
        require(item["digest"] == "sha256:" + sha256(RELEASE / name),
                f"Conflicting release asset {name}")


def stage():
    check_source()
    identifier = release_id()
    draft, existing = snapshot(identifier)
    # A previous edit may have succeeded before its verification lost contact.
    # A public release can only be read back, never repaired or signed here.
    if not draft:
        require(existing.keys() == FILES, "Incomplete public release")
    builds = select_binaries()
    RELEASE.mkdir(parents=True)
    parallel(builds, lambda platform: download(platform, builds[platform]))
    for name in EXTRAS:
        shutil.copyfile(name, RELEASE / name)
    manifest = RELEASE / "SHA256SUMS"
    manifest.write_bytes(checksums())
    # A previous upload may have stopped halfway. Keep matching signatures
    # (minisign can sign the same bytes differently), never clobber conflicts.
    if any(name.endswith(".sig") for name in existing):
        subprocess.run(["gh", "release", "download", os.environ["TAG"], "--pattern", "*.sig",
                        "--dir", RELEASE], check=True)
        for name in SIGNED:
            if name + ".sig" in existing:
                verify_signature(name)
    require({p.name for p in RELEASE.iterdir()} == set(SIGNED) | existing.keys(),
            "Unexpected files in signing directory")
    check_remote(existing, partial=draft)
    output("draft", str(draft).lower())
    output("release-id", identifier)
    output("manifest", sha256(manifest))


def verify_attestation(name):
    repo = os.environ["GITHUB_REPOSITORY"]
    file = RELEASE / name
    command = [
        "gh", "attestation", "verify", file, "--repo", repo,
        "--signer-workflow", f"{repo}/.github/workflows/release.yml",
        "--source-digest", os.environ["GITHUB_SHA"], "--deny-self-hosted-runners", "--format", "json",
    ]
    # A newly recorded attestation can take time to appear. Repeat only
    # the lookup. A returned statement must match on the first read.
    for delay in (0, 1, 2, 4, 8):
        if delay:
            time.sleep(delay)
        try:
            result = json.loads(subprocess.check_output(command))
            break
        except subprocess.CalledProcessError:
            if delay == 8:
                raise
    expected = sha256(file)
    require(any(subject["name"] == name and subject["digest"]["sha256"] == expected
                for item in result for subject in item["verificationResult"]["statement"]["subject"]),
            f"No matching attestation subject for {name}")


def verify_public(identifier):
    # The release edit cannot safely be repeated. Allow read replicas to catch
    # up without issuing another write or accepting a different latest release.
    for delay in (0, 1, 2, 4, 8):
        if delay:
            time.sleep(delay)
        try:
            check_remote(inventory(identifier, False))
            if "-" not in os.environ["TAG"]:
                latest = json.loads(api("releases/latest"))
                require(latest["id"] == int(identifier), "Public latest release does not match the draft")
            return
        except (ValueError, subprocess.CalledProcessError):
            if delay == 8:
                raise


def publish():
    check_source()
    identifier = os.environ["RELEASE_ID"]
    tag = os.environ["TAG"]
    require(release_id() == identifier, "Release was replaced")
    if os.environ["DRAFT"] == "false":
        verify_public(identifier)
        return
    require(os.environ["DRAFT"] == "true", "No verified draft state")
    existing = inventory(identifier, True)
    check_remote(existing, partial=True)
    missing = sorted(FILES - existing.keys())
    if missing:
        subprocess.run(["gh", "release", "upload", tag, *(RELEASE / name for name in missing)],
                       check=True)
    check_remote(inventory(identifier, True))
    channel = ["--prerelease", "--latest=false"] if "-" in tag else ["--latest", "--prerelease=false"]
    edit = subprocess.run(["gh", "release", "edit", tag, "--draft=false", *channel])
    verify_public(identifier)
    if edit.returncode:
        print("::warning::Release edit reported an error, but verified public files and release identity")


if __name__ == "__main__":
    {
        "stage": stage,
        "verify": lambda: verify_signed(os.environ["MANIFEST_SHA"]),
        "attest": lambda: parallel(ARCHIVES.values(), verify_attestation),
        "publish": publish,
    }[sys.argv[1]]()

# lab
