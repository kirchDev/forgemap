"""Upgrade an unmodified standalone client against the public GitHub release."""

import hashlib
import json
import os
import platform
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from assets import binary
from common import ARCHIVES, require, sha256, version_key

# Checked against the signed manifests of the last pre-migration and frozen clients.
CLIENTS = {
    ("v0.28.1", "linux-x64"): "2aea14efa660e389af6179d724684e3459519f7ff6961f9bbdf7a43d50bebfca",
    ("v0.28.1", "darwin-arm64"): "359c8612b7a9acc99124537421f18093137d64474563329b03098e4fb0f2e779",
    ("v0.28.1", "win32-x64"): "b0f9fb934b658d3288fe364cbf89620d6a418b8a87940da82253764135216034",
    ("v0.27.0", "linux-x64"): "401aca0f7b50e9d68b37eef99fd7b7fbf2ebe15e3943e83648ad73f08d6d8552",
}
HOSTS = {("Linux", "x86_64"): "linux-x64", ("Darwin", "arm64"): "darwin-arm64",
         ("Windows", "amd64"): "win32-x64"}
REPO = "kirchDev/forgemap"


def get(url):
    return subprocess.check_output(["curl", "-q", "--proto", "=https", "--proto-redir", "=https",
                                    "--retry", "3", "--max-time", "120", "--max-filesize", "67108864", "-fsSL", url])


def download(directory, tag, name, expected):
    path = directory / name
    path.write_bytes(get(f"https://github.com/{REPO}/releases/download/{tag}/{name}"))
    require(sha256(path) == expected, f"Unexpected bytes for {tag}/{name}")
    return path


def upgrade(source, target, system, manifest):
    require(version_key(source[1:]) < version_key(target.removeprefix("v")) and target.startswith("v"),
            "Expected a newer public release")
    require(HOSTS[platform.system(), platform.machine().lower()] == system, "Run this check on the native target")
    name = ARCHIVES[system]
    with tempfile.TemporaryDirectory(prefix="forgemap upgrade ") as tmp:
        home = Path(tmp).resolve()
        work = home / "working directory"
        work.mkdir()
        bindir = home / ".local/bin"
        bindir.mkdir(parents=True, mode=0o700)
        exe = bindir / ("forgemap.exe" if system == "win32-x64" else "forgemap")
        exe.write_bytes(binary(download(home, source, name, CLIENTS[source, system]), system))
        exe.chmod(0o755)
        # Bind the new bytes to the manifest verified by this run's signing job.
        sums = download(home, target, "SHA256SUMS", manifest)
        digest, = (line.split()[0] for line in sums.read_text().splitlines() if line.split()[1] == name)
        expected = binary(download(home, target, name, digest), system)
        env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "PATHEXT", "ComSpec") if k in os.environ}
        env.update(HOME=str(home), USERPROFILE=str(home), TMP=str(home), TEMP=str(home), TMPDIR=str(home),
                   FORGEMAP_NO_UPDATE_CHECK="1", CI="1", GIT_CONFIG_NOSYSTEM="1")
        config = work / "forgemap.config.yaml"
        original = (b"# legacy\nroot: .\ndefaultForge: plain\nforges:\n"
                    b"  plain: {type: git, host: plain.example.test, dir: plain}\n")
        config.write_bytes(original)

        def run(*args):
            result = subprocess.run([exe, *args], cwd=work, env=env, stdin=subprocess.DEVNULL,
                                    capture_output=True, timeout=180, text=True, encoding="utf-8")
            print(f"forgemap {' '.join(args)} exited {result.returncode}", result.stdout.strip(), result.stderr.strip())
            result.check_returncode()
            return result.stdout.strip()

        def smoke(tag):
            require(run("--version") == f"forgemap {tag[1:]}", "Unexpected installed version")
            require(Path(run("path", "team/sample")) == work / "plain/team/sample", "Legacy YAML was not applied")
            require(config.read_bytes() == original, "Legacy configuration changed")

        smoke(source)
        require(run("self-update", "--print") == "forgemap self-update", "Not a standalone installation")
        # GitHub can still serve the preceding release just after publication.
        for _ in range(24):
            if json.loads(get(f"https://api.github.com/repos/{REPO}/releases/latest"))["tag_name"] == target:
                break
            time.sleep(5)
        else:
            raise ValueError(f"{target} is not the latest public release")
        run("self-update", "--yes")
        require(exe.read_bytes() == expected, "Installed image differs from the signed release")
        smoke(target)
        evidence = (f"{system} standalone archive in ~/.local/bin, {source} → {target}. "
                    f"`forgemap self-update --yes` exited 0. Installed {target[1:]} "
                    f"(`{hashlib.sha256(expected).hexdigest()}`). "
                    "`forgemap path team/sample` exited 0 using the unchanged YAML.\n")
        print(evidence)
        if "GITHUB_STEP_SUMMARY" in os.environ:
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
                summary.write(evidence)


def main():
    # Windows Actions captures stdout through a pipe that can default to cp1252.
    sys.stdout.reconfigure(encoding="utf-8")
    upgrade(os.environ["SOURCE"], os.environ["TAG"], os.environ["PLATFORM"], os.environ["MANIFEST_SHA"])


if __name__ == "__main__":
    main()
