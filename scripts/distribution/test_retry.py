"""Model a partially populated registry without credentials or network access."""
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

import publish


class Retry(unittest.TestCase):
    def test_registry_lookup_checks_immutable_downloads(self):
        blob = b"test crate"
        crate = {"version": {"crate": "forgemap", "num": "0.15.0", "yanked": False,
                            "checksum": hashlib.sha256(blob).hexdigest()}}
        with patch.object(publish, "read", side_effect=[json.dumps(crate), blob]):
            self.assertEqual(publish.crate_lookup("forgemap", "0.15.0"), blob)
        with patch.object(publish, "read", side_effect=[json.dumps(crate), b"other"]):
            with self.assertRaisesRegex(ValueError, "checksum"):
                publish.crate_lookup("forgemap", "0.15.0")
        with patch.object(publish, "read", return_value=None):
            self.assertIsNone(publish.npm_lookup("forgemap", "0.15.0"))
            self.assertIsNone(publish.crate_lookup("forgemap", "0.15.0"))
        package = {"name": "forgemap", "version": "0.15.0",
                   "dist": {"tarball": "https://registry.npmjs.org/forgemap/-/forgemap-0.15.0.tgz"}}
        with patch.object(publish, "read", side_effect=[json.dumps(package), blob]):
            with self.assertRaisesRegex(ValueError, "provenance"):
                publish.npm_lookup("forgemap", "0.15.0")
        package["dist"]["attestations"] = {"provenance": {"predicateType": "https://slsa.dev/provenance/v1"}}
        with patch.object(publish, "read", side_effect=[json.dumps(package), blob]):
            self.assertEqual(publish.npm_lookup("forgemap", "0.15.0"), blob)
        package["version"] = "0.14.0"
        with patch.object(publish, "read", return_value=json.dumps(package)):
            with self.assertRaisesRegex(ValueError, "unexpected name or version"):
                publish.npm_lookup("forgemap", "0.15.0")

    def test_attestation_requires_the_canonical_release_workflow(self):
        tag = "v0.15.0"
        with tempfile.TemporaryDirectory() as work:
            stage = Path(work)
            archive = stage / "forgemap-x86_64-unknown-linux-musl.tar.gz"
            archive.write_bytes(b"archive")
            subject = {"name": archive.name, "digest": {"sha256": hashlib.sha256(b"archive").hexdigest()}}
            verified = [{"verificationResult": {"statement": {"subject": [subject]}}}]
            calls = []
            def check_output(command, **kwargs):
                calls.append([str(part) for part in command])
                if command[:3] == ["gh", "release", "view"]:
                    return json.dumps({"tagName": tag, "assets": [], "isDraft": True})
                if command == ["git", "rev-parse", "HEAD"] and kwargs.get("cwd") == publish.ROOT:
                    return "0123abcd\n"
                if command[:4] == ["gh", "attestation", "verify", archive]:
                    return json.dumps(verified)
                self.fail(f"unexpected verification command: {command}")
            with patch.object(publish.subprocess, "check_output", side_effect=check_output), \
                 patch.object(publish.subprocess, "run"):
                publish.github(stage, tag)
        attestation = next(call for call in calls if call[:3] == ["gh", "attestation", "verify"])
        def option(name):
            return attestation[attestation.index(name) + 1]
        self.assertEqual(option("--repo"), "kirchDev/forgemap")
        self.assertEqual(option("--signer-workflow"), "kirchDev/forgemap/.github/workflows/release.yml")
        self.assertEqual(option("--source-digest"), "0123abcd")
        self.assertIn("--deny-self-hosted-runners", attestation)

    def test_partial_run_compares_existing_bytes_and_publishes_shim_last(self):
        with tempfile.TemporaryDirectory() as work:
            stage = Path(work)
            version = "0.15.0"
            packages = list(publish.npm_packages(version))
            for name, file in packages:
                (stage / file).write_bytes(name.encode())
            existing = {packages[0][0]: packages[0][0].encode()}
            writes = []
            def lookup(name, version):
                return existing.get(name)
            def upload(name, path):
                writes.append(name)
                existing[name] = path.read_bytes()
            publish.resume(stage, version, packages, lookup, upload)
            self.assertEqual(writes, [name for name, _ in packages[1:]])
            self.assertEqual(writes[-1], "forgemap")
            publish.resume(stage, version, packages, lookup, Mock(side_effect=AssertionError))
            existing[packages[1][0]] = b"other"
            with self.assertRaisesRegex(ValueError, "differs"):
                publish.resume(stage, version, packages, lookup, Mock(side_effect=AssertionError))


if __name__ == "__main__":
    unittest.main()
