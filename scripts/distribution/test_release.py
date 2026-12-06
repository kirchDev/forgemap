"""Offline checks for the public distribution interfaces."""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[2]


class Distribution(unittest.TestCase):
    def test_npm_launch_checks_identity_and_forwards_arguments(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            script = root / "bin/forgemap.mjs"
            script.parent.mkdir()
            shutil.copyfile(ROOT / "npm/forgemap.mjs", script)
            (root / "package.json").write_text('{"name":"forgemap","version":"0.15.0"}')
            def launch():
                return subprocess.run(["node", script, "two words"], capture_output=True, text=True)
            self.assertIn("install.sh", launch().stderr)
            platform = subprocess.check_output(["node", "-p", "process.platform+'-'+process.arch"], text=True).strip()
            name = "@kirchdev/forgemap-" + platform
            package = root / "node_modules" / name
            (package / "bin").mkdir(parents=True)
            binary = package / "bin/forgemap"
            binary.write_text('#!/bin/sh\nprintf "%s" "$1"\nexit 31\n')
            binary.chmod(0o755)
            for identity, version in [(name, "0.14.0"), ("another", "0.15.0"), (name, "0.15.0")]:
                (package / "package.json").write_text(json.dumps({"name": identity, "version": version}))
                result = launch()
                if (identity, version) == (name, "0.15.0"):
                    self.assertEqual((result.returncode, result.stdout), (31, "two words"))
                else:
                    self.assertEqual(result.stdout, "")
                    self.assertNotEqual(result.returncode, 0)

    def test_every_channel_names_the_canonical_repository(self):
        # GitHub redirects a transferred repository, but the installer's latest
        # check, npm provenance and the attestation signer compare it exactly.
        repo = "https://github.com/kirchDev/forgemap"
        cargo = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]
        self.assertEqual(cargo["repository"], repo)
        package = json.loads((ROOT / "package.json").read_text())
        self.assertEqual(package["repository"]["url"], f"git+{repo}.git")
        self.assertIn(f"\nrepo={repo}\n", (ROOT / "install.sh").read_text())
        release = (ROOT / "src/release.rs").read_text()
        self.assertIn('"https://api.github.com/repos/kirchDev/forgemap"', release)
        self.assertIn(f'"{repo}/releases/download"', release)

    def test_placeholder_stops_installer(self):
        source = (ROOT / "install.sh").read_text()
        key = (ROOT / "minisign.pub").read_text().splitlines()[1]
        result = subprocess.run(["sh", "-s"], input=source.replace(key, "PLACEHOLDER"),
                                capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("release public key", result.stderr)

    def test_release_versions_and_binstall(self):
        manifest = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]
        version = manifest["version"]
        lock = tomllib.loads((ROOT / "Cargo.lock").read_text())
        self.assertEqual([p["version"] for p in lock["package"] if p["name"] == "forgemap"], [version])
        npm = json.loads((ROOT / "package.json").read_text())["version"]
        self.assertEqual(json.loads((ROOT / ".release-please-manifest.json").read_text())["."], npm)
        if npm != version:
            # Only the initial dev checkout has this split. Tagged staging requires full agreement.
            self.assertEqual((npm, version), ("0.12.0", "0.14.0"))
        installer = manifest["metadata"]["binstall"]
        self.assertIn("quick-install", installer["disabled-strategies"])
        self.assertEqual(installer["signing"]["pubkey"], (ROOT / "minisign.pub").read_text().splitlines()[1])


if __name__ == "__main__":
    unittest.main()
