"""Publish missing signed artifacts and reject conflicting immutable versions."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import time
from urllib.error import HTTPError
from urllib.parse import quote, urlsplit
from urllib.request import Request, urlopen

from stage import ROOT, npm_packages, verify


def read(url, missing_ok=False):
    request = Request(url, headers={"User-Agent": "forgemap-release (github.com/kirchDev/forgemap)"})
    try:
        with urlopen(request, timeout=60) as response:
            return response.read()
    except HTTPError as error:
        if missing_ok and error.code == 404:
            return None
        raise


def npm_lookup(name, version):
    data = read(f"https://registry.npmjs.org/{quote(name, safe='')}/{version}", missing_ok=True)
    if data is None:
        return None
    metadata = json.loads(data)
    if metadata["name"] != name or metadata["version"] != version:
        raise ValueError(f"npm returned an unexpected name or version for {name}")
    provenance = metadata["dist"].get("attestations", {}).get("provenance", {})
    if not provenance.get("predicateType", "").startswith("https://slsa.dev/provenance/"):
        raise ValueError(f"{name}@{version} has no registry provenance")
    url = metadata["dist"]["tarball"]
    if (urlsplit(url).scheme, urlsplit(url).netloc) != ("https", "registry.npmjs.org"):
        raise ValueError(f"unexpected npm tarball host for {name}")
    return read(url)


def crate_lookup(name, version):
    data = read(f"https://crates.io/api/v1/crates/{name}/{version}", missing_ok=True)
    if data is None:
        return None
    meta = json.loads(data)["version"]
    if (meta["crate"], meta["num"]) != (name, version) or meta["yanked"]:
        raise ValueError("unexpected or yanked crate version")
    content = read(f"https://static.crates.io/crates/{name}/{name}-{version}.crate")
    if hashlib.sha256(content).hexdigest() != meta["checksum"]:
        raise ValueError("registry crate checksum differs")
    return content


def resume(stage, version, packages, lookup, upload):
    missing = []
    for name, file in packages:
        data = lookup(name, version)
        if data is None:
            missing.append((name, stage / file))
        elif data != (stage / file).read_bytes():
            raise ValueError(f"published {name}@{version} differs from signed {file}")
    for name, path in missing:
        upload(name, path)
        for attempt in range(7):
            data = lookup(name, version)
            if data is not None:
                break
            if attempt < 6:
                time.sleep(5)
        if data != path.read_bytes():
            raise ValueError(f"{name}@{version} could not be verified after publication")


def npm_upload(name, path):
    subprocess.run(["npm", "publish", str(path.resolve()), "--provenance", "--access", "public",
                    "--registry=https://registry.npmjs.org", "--ignore-scripts"], check=True)


def crate_upload(name, path):
    with tempfile.TemporaryDirectory() as target:
        subprocess.run(["cargo", "package", "--locked", "--target-dir", target], cwd=ROOT, check=True)
        if (Path(target) / "package" / path.name).read_bytes() != path.read_bytes():
            raise ValueError("crate from the tagged checkout differs from the signed crate")
        subprocess.run(["cargo", "publish", "--locked", "--registry", "crates-io",
                        "--target-dir", target], cwd=ROOT, check=True)


def github(stage, tag):
    repo = "kirchDev/forgemap"
    release = json.loads(subprocess.check_output(
        ["gh", "release", "view", tag, "--repo", repo, "--json", "assets,isDraft,tagName"]))
    if release["tagName"] != tag:
        raise ValueError("release tag differs")
    # Verify the attested subject name as well as the hash. A single
    # statement covers several platforms built from the same commit.
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    for path in sorted(stage.glob("*.tar.gz")):
        result = json.loads(subprocess.check_output([
            "gh", "attestation", "verify", path, "--repo", repo,
            "--signer-workflow", f"{repo}/.github/workflows/release.yml",
            "--source-digest", commit, "--deny-self-hosted-runners", "--format", "json",
        ]))
        sha256 = hashlib.sha256(path.read_bytes()).hexdigest()
        if not any(subject["name"] == path.name and subject["digest"].get("sha256") == sha256
                   for entry in result for subject in entry["verificationResult"]["statement"]["subject"]):
            raise ValueError(f"attestation missing the expected subject for {path.name}")
    existing = {asset["name"] for asset in release["assets"]}
    expected = {p.name for p in stage.iterdir()}
    if existing - expected:
        raise ValueError(f"unexpected release assets: {existing - expected}")
    with tempfile.TemporaryDirectory() as tmp:
        for name in sorted(existing):
            subprocess.run(["gh", "release", "download", tag, "--repo", repo, "--dir", tmp,
                            "--pattern", name], check=True)
            if (Path(tmp) / name).read_bytes() != (stage / name).read_bytes():
                raise ValueError(f"existing GitHub asset {name} differs from signed build")
    missing = sorted(expected - existing)
    if missing and not release["isDraft"]:
        raise ValueError("incomplete public release requires maintainer inspection")
    for name in missing:
        subprocess.run(["gh", "release", "upload", tag, "--repo", repo, stage / name], check=True)
    if release["isDraft"]:
        subprocess.run(["gh", "release", "edit", tag, "--repo", repo, "--draft=false"], check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("channel", choices=["github", "npm", "crate"])
    parser.add_argument("tag")
    parser.add_argument("stage", type=Path)
    args = parser.parse_args()
    verify(args.stage, args.tag)
    version = args.tag[1:]
    if args.channel == "npm":
        resume(args.stage, version, npm_packages(version), npm_lookup, npm_upload)
    elif args.channel == "crate":
        resume(args.stage, version, [("forgemap", f"forgemap-{version}.crate")], crate_lookup, crate_upload)
    else:
        github(args.stage, args.tag)


if __name__ == "__main__":
    main()
