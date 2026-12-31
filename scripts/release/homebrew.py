"""Prepare and read back the tap's four signed archive checksums."""

import base64
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

from assets import verify_signed
from common import ARCHIVES, RELEASE, check_source, output, require, sha256, version_key

STAGE = Path("dist/homebrew")
PREFIX = "https://github.com/kirchDev/forgemap/releases/download/v"


def formula():
    item = json.loads(subprocess.check_output([
        "gh", "api", f"repos/{os.environ['TAP']}/contents/{os.environ['FORMULA']}?ref=main",
    ]))
    require(item["encoding"] == "base64" and re.fullmatch("[0-9a-f]{40}", item["sha"]),
            "Unexpected formula response")
    return item["sha"], base64.b64decode(item["content"]).decode()


def updated(text, version):
    expected = {name for p, name in ARCHIVES.items() if not p.startswith("win32-")}
    lines = text.splitlines(keepends=True)
    urls = [i for i, line in enumerate(lines) if re.match(r"^\s*url\s", line)]
    require(len(urls) == len(expected), "Expected four formula URLs")
    seen = set()
    for i in urls:
        url = re.fullmatch(r'url "' + re.escape(PREFIX) + r'([0-9.]+)/([^"]+)"', lines[i].strip())
        checksum = re.fullmatch(r'sha256 "([a-f0-9]{64})"', lines[i + 1].strip())
        require(url and checksum and url[2] in expected, "Unexpected formula URL or checksum")
        old, name = url.groups()
        seen.add(old)
        expected.remove(name)
        digest = sha256(RELEASE / name)
        if old == version:
            require(checksum[1] == digest, f"Conflicting formula checksum for {name}")
        lines[i] = lines[i].replace(f"/v{old}/", f"/v{version}/")
        lines[i + 1] = lines[i + 1].replace(checksum[1], digest)
    require(len(seen) == 1 and not expected, "Mixed Homebrew formula versions or architectures")
    if version_key(seen.pop()) > version_key(version):
        print("The tap already carries a newer version")
        return text
    return "".join(lines)


def prepare(version):
    verify_signed(os.environ["MANIFEST_SHA"])
    sha, current = formula()
    new = updated(current, version)
    if new == current:
        output("changed", "false")
        return
    STAGE.mkdir(parents=True)
    (STAGE / "next.rb").write_text(new)
    (STAGE / "sha").write_text(sha)
    output("changed", "true")


def verify():
    expected = (STAGE / "next.rb").read_text()
    for delay in (0, 1, 2, 4, 8):
        if delay:
            time.sleep(delay)
        if formula()[1] == expected:
            print("Verified the published Homebrew formula")
            return
    raise ValueError("The published formula differs from the verified update")


if __name__ == "__main__":
    {"prepare": lambda: prepare(check_source()), "verify": verify}[sys.argv[1]]()
