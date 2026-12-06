"""Prepare, sign and verify the complete set of files for one release tag."""
import argparse
import base64
import gzip
import hashlib
import io
import json
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[2]
PLATFORMS = {
    "linux-arm64": "aarch64-unknown-linux-musl",
    "linux-x64": "x86_64-unknown-linux-musl",
    "darwin-arm64": "aarch64-apple-darwin",
    "darwin-x64": "x86_64-apple-darwin",
}


def release_version(tag):
    package = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]
    version = package["version"]
    if tag != "v" + version or not re.fullmatch(r"v\d+\.\d+\.\d+(?:-[A-Za-z0-9.-]+)?", tag):
        raise ValueError(f"{tag} does not match the crate version")
    if json.loads((ROOT / "package.json").read_text())["version"] != version:
        raise ValueError("npm version differs from the crate")
    if json.loads((ROOT / ".release-please-manifest.json").read_text())["."] != version:
        raise ValueError("release-please manifest version differs from the crate")
    key = (ROOT / "minisign.pub").read_text().splitlines()[1]
    if "PLACEHOLDER" in key or len(base64.b64decode(key, validate=True)) != 42:
        raise ValueError("configure the release public key first")
    if package["metadata"]["binstall"]["signing"]["pubkey"] != key:
        raise ValueError("cargo-binstall has a different key")
    if f"PUBKEY='{key}'" not in (ROOT / "install.sh").read_text().splitlines():
        raise ValueError("installer has a different key")
    return version


def archive(target):
    return f"forgemap-{target}.tar.gz"


def npm_packages(version):
    for platform in PLATFORMS:
        yield f"@kirchdev/forgemap-{platform}", f"forgemap-{platform}-{version}.tgz"
    yield "forgemap", f"forgemap-{version}.tgz"


def payloads(version):
    return sorted(["forgemap.schema.json", "install.sh", f"forgemap-{version}.crate",
                   *(archive(target) for target in PLATFORMS.values()),
                   *(file for _, file in npm_packages(version))])


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def npm_pack(path, manifest, executable, data):
    # Fixed tar headers and gzip timestamp keep retries byte-identical.
    files = [
        ("package.json", json.dumps(manifest, indent=2).encode() + b"\n", 0o644),
        ("LICENSE", (ROOT / "LICENSE").read_bytes(), 0o644),
        (executable, data, 0o755),
    ]
    with path.open("wb") as raw, gzip.GzipFile(filename="", fileobj=raw, mode="wb", mtime=0) as zipped:
        with tarfile.open(fileobj=zipped, mode="w") as tar:
            for name, content, mode in files:
                info = tarfile.TarInfo("package/" + name)
                info.size, info.mode = len(content), mode
                tar.addfile(info, io.BytesIO(content))


def prepare(stage, version):
    pkg = json.loads((ROOT / "package.json").read_text())
    common = {key: pkg[key] for key in ("version", "license", "repository", "homepage", "description")}
    common["publishConfig"] = {"access": "public", "provenance": True}
    dependencies = {}
    for platform, target in PLATFORMS.items():
        name = f"@kirchdev/forgemap-{platform}"
        os_name, cpu = platform.split("-")
        with tarfile.open(stage / archive(target), "r:gz") as tar:
            members = tar.getmembers()
            if len(members) != 1 or members[0].name != "forgemap" or not members[0].isreg():
                raise ValueError(f"{target}: expected one regular forgemap binary")
            data = tar.extractfile(members[0]).read()
        npm_pack(stage / f"forgemap-{platform}-{version}.tgz",
                 dict(common, name=name, os=[os_name], cpu=[cpu], preferUnplugged=True), "bin/forgemap", data)
        dependencies[name] = version
    npm_pack(stage / f"forgemap-{version}.tgz",
             dict(common, name="forgemap", bin={"forgemap": "bin/forgemap.mjs"}, optionalDependencies=dependencies),
             "bin/forgemap.mjs", (ROOT / "npm/forgemap.mjs").read_bytes())
    for name in ("install.sh", "forgemap.schema.json"):
        shutil.copyfile(ROOT / name, stage / name)


def sums(stage, version):
    return "".join(f"{digest(stage / name)}  {name}\n" for name in payloads(version))


def signature(stage, tag, name, key=None):
    path = stage / name
    comment = f"forgemap tag={tag} file={name} sha256={digest(path)}"
    args = ["-m", str(path), "-x", str(path) + ".sig"]
    if key is not None:
        subprocess.run(["minisign", "-S", "-s", key, "-t", comment, *args], stdin=subprocess.DEVNULL, check=True)
    subprocess.run(["minisign", "-Vq", "-p", ROOT / "minisign.pub", *args], check=True)
    if Path(str(path) + ".sig").read_text().splitlines()[2] != "trusted comment: " + comment:
        raise ValueError(f"{name}: signature belongs to another release or file")


def verify(stage, tag):
    version = release_version(tag)
    names = [*payloads(version), "SHA256SUMS"]
    expected = set(names) | {name + ".sig" for name in names}
    if {p.name for p in stage.iterdir()} != expected or any(
        p.is_symlink() or not p.is_file() for p in stage.iterdir()
    ):
        raise ValueError("unexpected or incomplete release directory")
    signature(stage, tag, "SHA256SUMS")
    if (stage / "SHA256SUMS").read_bytes() != sums(stage, version).encode():
        raise ValueError("incomplete or incorrect SHA256SUMS")
    for name in payloads(version):
        signature(stage, tag, name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["preflight", "prepare", "sign", "verify"])
    parser.add_argument("tag")
    parser.add_argument("stage", type=Path)
    parser.add_argument("secret_key", type=Path, nargs="?")
    args = parser.parse_args()
    version = release_version(args.tag)
    if args.action == "prepare":
        prepare(args.stage, version)
    elif args.action == "sign":
        if not args.secret_key:
            parser.error("sign requires a secret key file")
        # The key arrives through a secret store: tolerate a trailing newline and CRLF, as
        # minisign does. Bytes 2-3 name the KDF, which must be none (rsign -W writes scrypt).
        key_lines = args.secret_key.read_bytes().strip().splitlines()
        if len(key_lines) != 2 or base64.b64decode(key_lines[1].strip(), validate=True)[:4] != b"Ed\0\0":
            raise ValueError("use a dedicated unattended minisign key generated with minisign -G -W")
        (args.stage / "SHA256SUMS").write_text(sums(args.stage, version))
        for name in [*payloads(version), "SHA256SUMS"]:
            signature(args.stage, args.tag, name, args.secret_key)
        verify(args.stage, args.tag)
    elif args.action == "verify":
        verify(args.stage, args.tag)


if __name__ == "__main__":
    main()
