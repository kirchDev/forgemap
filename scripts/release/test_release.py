"""Offline release tests. No GitHub writes, real registry requests or production keys."""

import base64
import contextlib
import hashlib
import io
import json
import os
import re
import shutil
import subprocess
import tarfile
import tempfile
import textwrap
import threading
import unittest
import zipfile
from itertools import combinations
from pathlib import Path
from unittest.mock import Mock, patch
from urllib.parse import unquote

import assets
import common
import homebrew
import registry
import upgrade
from common import ARCHIVES, FILES, RELEASE, SIGNED, TARGETS, sha256

MINISIGN = Path(__file__).resolve().with_name("minisign.sh")
VERSION = "0.29.0"
SHA = "a" * 40
PACKAGE = {
    "name": "forgemap", "version": VERSION, "license": "MIT", "private": True,
    "homepage": "https://forgemap.dev", "description": "offline package fixture",
    "repository": {"type": "git", "url": "git+https://github.com/kirchDev/forgemap.git"},
}


def make_tar(path, files, mode=0o644):
    with tarfile.open(path, "w:gz") as tar:
        for name, content in files:
            item = tarfile.TarInfo(name)
            item.size = len(content)
            item.mode = mode
            tar.addfile(item, io.BytesIO(content))


class Fixture(unittest.TestCase):
    def setUp(self):
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        directory = stack.enter_context(tempfile.TemporaryDirectory())
        stack.enter_context(contextlib.chdir(directory))
        stack.enter_context(patch.dict(os.environ, {
            "PATH": os.environ["PATH"], "HOME": directory, "TMPDIR": directory,
            "GITHUB_SHA": SHA, "GITHUB_RUN_ID": "123", "GITHUB_RUN_ATTEMPT": "2",
            "BUILD_ATTEMPT": "1", "GITHUB_OUTPUT": "output", "TAG": "v" + VERSION,
            "GITHUB_REPOSITORY": "kirchDev/forgemap", "GITHUB_REPOSITORY_ID": "1234",
            "RELEASE_ID": "55", "DRAFT": "true",
        }, clear=True))
        stack.enter_context(patch("time.sleep"))
        stack.enter_context(patch("http.client.HTTPSConnection", side_effect=AssertionError("network")))
        Path("package.json").write_text(json.dumps(PACKAGE))
        metadata = f'name = "forgemap"\nversion = "{VERSION}"\n'
        Path("Cargo.toml").write_text("[package]\n" + metadata)
        Path("Cargo.lock").write_text("[[package]]\n" + metadata)
        Path("LICENSE").write_text("MIT\n")
        Path("npm").mkdir()
        Path("npm/forgemap.mjs").write_text("#!/usr/bin/env node\n")
        RELEASE.mkdir(parents=True)
        for platform, name in ARCHIVES.items():
            exe = "forgemap.exe" if platform == "win32-x64" else "forgemap"
            make_tar(RELEASE / name, [(exe, platform.encode())])
        for name in common.EXTRAS:
            (RELEASE / name).write_text(name)
        (RELEASE / "SHA256SUMS").write_bytes(assets.checksums())
        os.environ["MANIFEST_SHA"] = sha256(RELEASE / "SHA256SUMS")


class UpgradeTests(Fixture):
    def test_windows_logs_and_summary_survive_a_legacy_output_encoding(self):
        source, target = "v0.28.1", "v" + VERSION
        os.environ.update(SOURCE=source, PLATFORM="win32-x64", GITHUB_STEP_SUMMARY="summary")
        previous = Path("previous.tar.gz")
        make_tar(previous, [("forgemap.exe", b"old")])
        latest = (RELEASE / ARCHIVES["win32-x64"]).read_bytes()
        sums = (RELEASE / "SHA256SUMS").read_bytes()
        new = b"win32-x64"

        def client(cmd, *, cwd, **kwargs):
            exe, *args = cmd
            if args == ["--version"]:
                version = VERSION if exe.read_bytes() == new else source[1:]
                output = f"forgemap {version}"
            elif args == ["path", "team/sample"]:
                output = str(cwd / "plain/team/sample")
            elif args == ["self-update", "--print"]:
                output = "forgemap self-update"
            else:
                self.assertEqual(args, ["self-update", "--yes"])
                exe.write_bytes(new)
                output = f"forgemap {source} → {target}"
            return subprocess.CompletedProcess(cmd, 0, output, "")

        output = io.BytesIO()
        with (
            io.TextIOWrapper(output, encoding="cp1252") as stream,
            contextlib.redirect_stdout(stream),
            patch("platform.system", return_value="Windows"),
            patch("platform.machine", return_value="AMD64"),
            patch.dict(upgrade.CLIENTS, {(source, "win32-x64"): sha256(previous)}),
            patch.object(upgrade, "get", side_effect=[
                previous.read_bytes(), sums, latest, json.dumps({"tag_name": target}),
                previous.read_bytes(), sums + b"changed",
            ]),
            patch("subprocess.run", side_effect=client) as run,
        ):
            upgrade.main()
            stream.flush()
            log = output.getvalue().decode("utf-8")
            run.reset_mock()
            with self.assertRaisesRegex(ValueError, "Unexpected bytes.*SHA256SUMS"):
                upgrade.main()
            run.assert_not_called()
        summary = Path("summary").read_text(encoding="utf-8")
        self.assertIn(f"forgemap {source} → {target}", log)
        self.assertIn(f"Installed {VERSION}", summary)
        self.assertIn(hashlib.sha256(new).hexdigest(), summary)
        self.assertIn(summary, log)


class NativeTests(Fixture):
    def test_require_exact_tag_checkout_and_versions(self):
        ref = f"refs/tags/v{VERSION}"
        annotated = f"{'b' * 40}\t{ref}\n{SHA}\t{ref}^{{}}\n"
        with patch("subprocess.check_output", side_effect=[SHA, annotated]):
            self.assertEqual(common.check_source(), VERSION)
        for head, remote in [(SHA, f"{'c' * 40}\t{ref}"), ("d" * 40, annotated),
                             (SHA, f"{SHA}\trefs/heads/v{VERSION}")]:
            with patch("subprocess.check_output", side_effect=[head, remote]), self.assertRaises(ValueError):
                common.check_source()
        for filename in ("Cargo.lock", "Cargo.toml", "package.json"):
            file = Path(filename)
            source = file.read_text()
            file.write_text(source.replace(VERSION, "0.28.0"))
            with patch("subprocess.check_output", side_effect=[SHA, annotated]), self.assertRaises(ValueError):
                common.check_source()
            file.write_text(source)

    def test_only_a_raised_version_starts_the_builds(self):
        subprocess.run(["git", "init", "-q", "-b", "main"], check=True)

        def merge(version):
            Path("package.json").write_text(json.dumps(dict(PACKAGE, version=version)))
            subprocess.run(["git", "add", "package.json"], check=True)
            subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.org", "-c", "commit.gpgsign=false",
                            "commit", "-q", "--allow-empty", "-m", str(version)], check=True)
            Path("output").unlink(missing_ok=True)
            common.new_version()
            return Path("output").read_text() if Path("output").exists() else ""

        with self.assertRaises(subprocess.CalledProcessError):
            merge("0.9.0")
        for version, tag in [("0.9.0", ""), ("0.10.0", "tag=v0.10.0\n"), ("0.10.0", ""), ("0.9.9", ""),
                             ("1.0.0-rc.1", "tag=v1.0.0-rc.1\n"), ("1.0.0", "tag=v1.0.0\n")]:
            self.assertEqual(merge(version), tag)
        # An unreadable version fails the job instead of silently skipping the builds.
        for version in ("latest", None):
            with self.assertRaises((ValueError, AttributeError)):
                merge(version)

    def test_preflight_requires_builds_of_the_drafted_version(self):
        with patch.object(common, "check_source") as check:
            for building in ("", "v0.28.0"):
                with patch.dict(os.environ, BUILD_TAG=building), self.assertRaises(ValueError):
                    common.preflight()
            check.assert_not_called()
            with patch.dict(os.environ, BUILD_TAG=os.environ["TAG"]):
                common.preflight()
            check.assert_called_once()

    def test_version_order_and_invalid_inputs(self):
        self.assertLess(common.version_key("0.9.9"), common.version_key("0.10.0"))
        self.assertLess(common.version_key("1.0.0-rc.2"), common.version_key("1.0.0-rc.11"))
        self.assertLess(common.version_key("1.0.0-rc.1"), common.version_key("1.0.0"))
        for value in ("latest", "1.2", "0.0.01", "1.0.0-01", "1.0.0+", "1.0.0/alpha"):
            with self.assertRaises(ValueError):
                common.version_key(value)

    def test_attempt_boundaries(self):
        def attempt(n):
            return {"id": 123, "run_attempt": n, "head_sha": SHA, "event": "push",
                    "head_branch": "main", "run_started_at": f"2026-01-0{n}T00:00:00Z"}

        source = {"id": 123, "head_sha": SHA, "head_branch": "main",
                  "head_repository_id": 1234, "repository_id": 1234}
        items = [{"name": "binary-1-" + name, "expired": False, "workflow_run": source,
                  "created_at": "2026-01-01T00:10:00Z"} for name in TARGETS.values()]

        def select(entries, first=None):
            data = [first or attempt(1), attempt(2), {"total_count": len(entries), "artifacts": entries}]
            with patch.object(assets, "api", side_effect=map(json.dumps, data)):
                return assets.select_binaries()

        self.assertEqual(select(items).keys(), TARGETS.keys())
        # A lower artifact ID may be the newer build. Bind every name
        # to the producing attempt, even before a timestamp disambiguates it.
        replaced = dict(items[0], name=items[0]["name"].replace("binary-1-", "binary-2-"))
        with self.assertRaises(ValueError):
            select([replaced] + items[1:])
        historical = dict(items[0], created_at="2025-12-31T23:59:59Z", expired=True)
        self.assertEqual(select([historical] + items).keys(), TARGETS.keys())
        rebuilt = [dict(item, name=item["name"].replace("binary-1-", "binary-2-"),
                        created_at="2026-01-02T00:10:00Z", id=i + 1) for i, item in enumerate(items)]
        older = [dict(item, id=100 + i) for i, item in enumerate(items)]
        for entries in (older + rebuilt, rebuilt + older):
            data = [attempt(2), {"total_count": len(entries), "artifacts": entries}]
            with patch.dict(os.environ, BUILD_ATTEMPT="2"), patch.object(
                    assets, "api", side_effect=map(json.dumps, data)):
                self.assertEqual([x["id"] for x in assets.select_binaries().values()],
                                 [1, 2, 3, 4, 5])
        # One job was rerun alone. Whichever attempt the version job reports,
        # four archives of the first and one of the second are no build set.
        for i, late in enumerate(rebuilt):
            mixed = items[:i] + [late] + items[i + 1:]
            with self.assertRaisesRegex(ValueError, "Mixed builds"):
                select(mixed)
            data = [attempt(2), {"total_count": len(mixed), "artifacts": mixed}]
            with patch.dict(os.environ, BUILD_ATTEMPT="2"), patch.object(
                    assets, "api", side_effect=map(json.dumps, data)), \
                    self.assertRaisesRegex(ValueError, "exactly five"):
                assets.select_binaries()
        for entries in [items[:-1], items + items[:1], items + [dict(items[0], name="binary-other")],
                        items[:-1] + [dict(items[-1], expired=True)],
                        items[:-1] + [dict(items[-1], workflow_run=dict(source, head_sha="b" * 40))],
                        items[:-1] + [dict(items[-1], workflow_run=dict(source, head_repository_id=987))],
                        items[:-1] + [dict(items[-1], created_at="2026-01-02T00:00:00Z")],
                        items[:-1] + [dict(items[-1], created_at="2025-12-31T23:59:59Z")]]:
            with self.assertRaises(ValueError):
                select(entries)
        for bad in [dict(attempt(1), head_sha="b" * 40), dict(attempt(1), event="pull_request"),
                    dict(attempt(1), id=999), dict(attempt(1), run_attempt=2)]:
            with self.assertRaises(ValueError):
                select(items, bad)

    def test_archive_shape_and_artifact_digest(self):
        platform = "win32-x64"
        name = ARCHIVES[platform]
        file = RELEASE / name
        raw = io.BytesIO()
        with zipfile.ZipFile(raw, "w") as archive:
            archive.write(file, name)
        item = {"id": 5, "digest": "sha256:" + hashlib.sha256(raw.getvalue()).hexdigest()}
        with patch.object(assets, "api", return_value=raw.getvalue()):
            assets.download(platform, item)
            with self.assertRaises(ValueError):
                assets.download(platform, dict(item, digest="sha256:" + "0" * 64))
            with self.assertRaises(ValueError):
                assets.download("linux-arm64", item)
        for members in [[], [("forgemap.exe", b"")], [("../forgemap.exe", b"x")],
                        [("forgemap", b"x")], [("forgemap.exe", b"x")] * 2]:
            make_tar(file, members)
            with self.assertRaises(ValueError):
                assets.binary(file, platform)

    def test_attestation_name_and_hash_must_match_one_subject(self):
        file = ARCHIVES["linux-x64"]
        subject = {"name": file, "digest": {"sha256": sha256(RELEASE / file)}}

        def verify(subjects):
            result = [{"verificationResult": {"statement": {"subject": subjects}}}]
            with patch("subprocess.check_output", return_value=json.dumps(result)) as command:
                assets.verify_attestation(file)
                args = command.call_args.args[0]
                self.assertIn("--deny-self-hosted-runners", args)
                self.assertIn(SHA, args)
                self.assertIn("kirchDev/forgemap/.github/workflows/release.yml", args)

        verify([subject])
        with self.assertRaises(ValueError):
            verify([dict(subject, name="other"), dict(subject, digest={"sha256": "0" * 64})])

    def test_attestation_delay_only_retries_the_read(self):
        file = ARCHIVES["win32-x64"]
        subject = {"name": file, "digest": {"sha256": sha256(RELEASE / file)}}
        result = json.dumps([{"verificationResult": {"statement": {"subject": [subject]}}}])
        missing = subprocess.CalledProcessError(1, ["gh"])
        with patch("subprocess.check_output", side_effect=[missing, missing, result]) as command:
            assets.verify_attestation(file)
            self.assertEqual(command.call_count, 3)
            for call in command.call_args_list:
                self.assertEqual(call.args[0][:3], ["gh", "attestation", "verify"])
        with patch("subprocess.check_output", side_effect=missing) as command, \
                self.assertRaises(subprocess.CalledProcessError):
            try:
                assets.verify_attestation(file)
            finally:
                self.assertEqual(command.call_count, 5)
        with patch("subprocess.check_output", return_value="[]") as command, self.assertRaises(ValueError):
            try:
                assets.verify_attestation(file)
            finally:
                command.assert_called_once()

    @unittest.skipUnless(shutil.which("minisign"), "requires minisign for disposable signatures")
    def test_real_signatures_bind_tag_manifest_and_complete_set(self):
        subprocess.run(["minisign", "-G", "-W", "-p", "minisign.pub", "-s", "test.key"],
                       check=True, stdout=subprocess.DEVNULL)
        for name in SIGNED:
            file = RELEASE / name
            comment = f"forgemap tag=v{VERSION} file={name} sha256={sha256(file)}"
            subprocess.run(["minisign", "-S", "-s", "test.key", "-m", file,
                            "-x", RELEASE / (name + ".sig"), "-t", comment], check=True)
        expected = os.environ["MANIFEST_SHA"]
        assets.verify_signed(expected)
        with patch.dict(os.environ, TAG="v0.28.1"), self.assertRaises(ValueError):
            assets.verify_signed(expected)
        with self.assertRaises(ValueError):
            assets.verify_signed("f" * 64)
        manifest = RELEASE / "SHA256SUMS"
        manifest.write_bytes(manifest.read_bytes() * 2)
        with self.assertRaises(ValueError):
            assets.verify_signed(sha256(manifest))
        manifest.write_bytes(assets.checksums())
        (RELEASE / ARCHIVES["win32-x64"]).write_bytes(b"corrupt")
        with self.assertRaises(ValueError):
            assets.verify_signed(expected)
        (RELEASE / ARCHIVES["win32-x64"]).unlink()
        with self.assertRaises(ValueError):
            assets.verify_signed(expected)

    def test_only_the_pinned_minisign_reaches_the_path(self):
        for name, command in [("good", "echo minisign fixture"), ("bad", "touch executed")]:
            make_tar(Path(name), [("minisign-linux/x86_64/minisign", f"#!/bin/sh\n{command}\n".encode())], 0o755)
        digest = re.search(r"(?m)^digest=([0-9a-f]{64})$", MINISIGN.read_text())[1]
        Path("minisign.sh").write_text(MINISIGN.read_text().replace(digest, sha256(Path("good"))))
        Path("tools").mkdir()
        # The last curl argument is the output file.
        Path("tools/curl").write_text('#!/bin/sh\nfor file; do :; done\n[ -z "$ARCHIVE" ] && exit 22\ncp "$ARCHIVE" "$file"\n')
        Path("tools/sudo").write_text('#!/bin/sh\necho "$@" >> sudo.log\n')
        for tool in ("curl", "sudo"):
            Path("tools", tool).chmod(0o755)
        for archive, status, installed, packages in [
            ("good", 0, True, False), ("bad", 1, False, False), ("", 0, False, True),
        ]:
            Path("path").unlink(missing_ok=True)
            result = subprocess.run(["bash", "minisign.sh"], capture_output=True, text=True, env=dict(
                os.environ, PATH=f"{Path('tools').resolve()}:{os.environ['PATH']}", RUNNER_TEMP=os.getcwd(),
                GITHUB_PATH="path", ARCHIVE=archive))
            self.assertEqual(result.returncode, status, result.stderr)
            self.assertEqual(Path("path").exists(), installed)
            self.assertEqual(Path("sudo.log").exists(), packages)
            self.assertFalse(Path("executed").exists())
        self.assertEqual(Path("sudo.log").read_text(), "apt-get update\napt-get install -y minisign\n")

    def test_draft_retry_uploads_only_missing_and_checks_before_and_after(self):
        for name in SIGNED:
            (RELEASE / (name + ".sig")).write_text("fixture")
        complete = {name: {"digest": "sha256:" + sha256(RELEASE / name)} for name in FILES}
        partial = dict(complete)
        del partial["SHA256SUMS.sig"]
        with patch.object(assets, "check_source"), patch.object(assets, "release_id", return_value="55"), \
                patch.object(assets, "api", return_value='{"id": 55}'):
            with patch.object(assets, "inventory", side_effect=[partial, complete, complete]) as inventory, \
                    patch("subprocess.run", return_value=subprocess.CompletedProcess(["fixture"], 0)) as command:
                assets.publish()
                self.assertEqual(command.call_args_list[0].args[0],
                                 ["gh", "release", "upload", "v" + VERSION, RELEASE / "SHA256SUMS.sig"])
                self.assertEqual([x.args[1] for x in inventory.call_args_list], [True, True, False])
            for inventories, writes in [([{"SHA256SUMS": {"digest": "conflict"}}], 0),
                                         ([partial, partial], 1), ([complete, complete] + [partial] * 5, 1)]:
                with patch.object(assets, "inventory", side_effect=inventories), \
                        patch("subprocess.run") as command, self.assertRaises(ValueError):
                    try:
                        assets.publish()
                    finally:
                        self.assertEqual(command.call_count, writes)

    def test_recover_public_release_with_reads_only(self):
        with patch.dict(os.environ, DRAFT="false"), patch.object(assets, "check_source"), \
                patch.object(assets, "release_id", return_value="55"), \
                patch.object(assets, "verify_public") as verify, patch("subprocess.run") as write:
            assets.publish()
            verify.assert_called_once_with("55")
            write.assert_not_called()
            verify.side_effect = ValueError("conflict")
            with self.assertRaises(ValueError):
                assets.publish()
            write.assert_not_called()
        with patch.object(assets, "check_source"), patch.object(assets, "release_id", return_value="55"), \
                patch.object(assets, "snapshot", return_value=(False, {})), \
                patch.object(assets, "select_binaries") as select, self.assertRaisesRegex(ValueError, "Incomplete"):
            assets.stage()
        select.assert_not_called()

    def test_unavailable_state_cannot_authorize_an_edit(self):
        with patch.dict(os.environ, DRAFT=""), patch.object(assets, "check_source"), \
                patch.object(assets, "release_id", return_value="55"), \
                patch("subprocess.run") as write, self.assertRaisesRegex(ValueError, "draft state"):
            assets.publish()
        write.assert_not_called()

    def test_public_readback_retries_reads_only_and_requires_latest(self):
        with patch.object(assets, "inventory", return_value={}), patch.object(assets, "check_remote"), \
                patch.object(assets, "api", side_effect=[subprocess.CalledProcessError(1, ["gh"]),
                                                      '{"id": 54}', '{"id": 55}']) as api:
            assets.verify_public("55")
            self.assertEqual(api.call_count, 3)
        with patch.object(assets, "inventory", return_value={}), patch.object(assets, "check_remote"), \
                patch.object(assets, "api", return_value='{"id": 54}'), self.assertRaises(ValueError):
            assets.verify_public("55")

    def test_release_channel_is_bound_to_the_tag(self):
        for suffix, options in [("", ["--latest", "--prerelease=false"]),
                                ("-rc.3", ["--prerelease", "--latest=false"])]:
            tag = "v" + VERSION + suffix
            with patch.dict(os.environ, TAG=tag):
                metadata = {"tag_name": tag, "draft": False, "assets": [], "prerelease": bool(suffix)}
                with patch.object(assets, "api", return_value=json.dumps(metadata)):
                    self.assertEqual(assets.inventory("55", False), {})
                with patch.object(assets, "api", return_value=json.dumps(dict(metadata, prerelease=not suffix))), \
                        self.assertRaisesRegex(ValueError, "channel"):
                    assets.inventory("55", False)
                with patch.object(assets, "check_source"), patch.object(assets, "release_id", return_value="55"), \
                        patch.object(assets, "inventory", return_value=dict.fromkeys(FILES)), \
                        patch.object(assets, "check_remote"), patch.object(assets, "verify_public"), \
                        patch("subprocess.run", return_value=subprocess.CompletedProcess([], 0)) as command:
                    assets.publish()
                    command.assert_called_once_with(["gh", "release", "edit", tag, "--draft=false", *options])

    def test_reject_public_or_conflicting_draft(self):
        release = {"draft": True, "tag_name": "v" + VERSION, "assets": []}
        item = {"name": "install.sh", "state": "uploaded"}
        for change in ({"draft": False}, {"tag_name": "v0.1.0"}, {"assets": [item, item]},
                       {"assets": [dict(item, state="starter")]}, {"assets": [dict(item, name="extra")]}):
            with patch.object(assets, "api", return_value=json.dumps(release | change)), \
                    self.assertRaises(ValueError):
                assets.inventory("55", True)


def packument(name, entry=None, latest=None):
    old = {"name": name, "version": "0.28.1"}
    versions = {old["version"]: old}
    if entry:
        versions[entry["version"]] = entry
    return json.dumps({"name": name, "versions": versions,
                       "dist-tags": {"latest": latest or (entry or old)["version"]}}).encode()


class DeliveryTests(unittest.TestCase):
    workflow = Path(__file__).resolve().parents[2] / ".github/workflows/release.yml"

    def jobs(self):
        jobs = self.workflow.read_text().partition("\njobs:\n")[2]
        return re.findall(r"(?m)^  ([a-z-]+):\n((?:(?:    .*)?\n)+)", jobs)

    def delivered(self, failed="", building="v1.0.0"):
        """Follow the jobs of the workflow. Without a status function in its `if`,
        GitHub skips a job unless everything it needs has succeeded."""
        conditions = {"": True, "github.ref_name == 'main'": True, "needs.release.outputs.tag-name != ''": True,
                      "needs.version.outputs.tag != ''": building != ""}
        results = {}
        for name, body in self.jobs():
            fields = dict(re.findall(r"(?m)^    ([a-z]+): (.+)", body))
            if name == "delivered":
                break
            runs = conditions[fields.get("if", "")] and all(
                results[job] == "success" for job in re.findall(r"[a-z-]+", fields.get("needs", "")))
            results[name] = "skipped" if not runs else "failure" if name == failed else "success"
        self.assertEqual(fields["if"], "${{ !cancelled() && needs.release.outputs.tag-name != '' }}")
        env = {key: results[job] for key, job in re.findall(r"([A-Z]+): \$\{\{ needs\.([a-z-]+)\.result", body)}
        script = textwrap.dedent(body.partition("run: |\n")[2])
        return subprocess.run(["bash", "-e"], input=script, text=True, env=dict(
            env, PATH=os.environ["PATH"], GITHUB_STEP_SUMMARY="/dev/null")).returncode == 0

    def test_only_a_complete_release_ends_green(self):
        self.assertTrue(self.delivered())
        for job in ("version", "preflight", "binaries", "prepare-crate", "assets", "crate", "npm", "homebrew"):
            with self.subTest(job):
                self.assertFalse(self.delivered(failed=job))
        # The version job found no new version, although bumpthis drafted one.
        self.assertFalse(self.delivered(building=""))

    def test_npm_waits_for_the_signed_download_before_publishing(self):
        job = dict(self.jobs())["npm"]
        steps = job.split("\n      - ")[1:]

        def step(fragment):
            matches = [i for i, body in enumerate(steps) if fragment in body]
            self.assertEqual(len(matches), 1, fragment)
            return matches[0]

        download = step("uses: actions/download-artifact@")
        artifact = [line.strip() for line in steps[download].splitlines()]
        self.assertIn("name: signed-release-${{ github.run_id }}-${{ needs.assets.outputs.attempt }}", artifact)
        self.assertIn("path: dist/release", artifact)
        self.assertIn("background: true", artifact)
        identifier, = (line.removeprefix("id: ") for line in artifact if line.startswith("id: "))
        wait = step(f"wait: {identifier}")
        self.assertEqual(steps[wait].strip(), f"wait: {identifier}")
        publish = step("scripts/release/registry.py npm")
        self.assertLess(step("uses: actions/checkout@"), download)
        for tool in ("uses: actions/setup-node@", "scripts/release/minisign.sh", "uses: kirchDev/bumpthis@"):
            self.assertTrue(download < step(tool) < wait, tool)
        self.assertLess(wait, publish)
        self.assertNotIn("continue-on-error:", job)
        self.assertNotIn("if:", steps[download])
        self.assertNotIn("if:", steps[publish])


class RegistryTests(Fixture):
    def test_incomplete_download_never_starts_an_npm_publish(self):
        with patch.object(registry, "publish_npm") as publish:
            with self.assertRaisesRegex(ValueError, "Incomplete or unexpected release files"):
                registry.npm()
            publish.assert_not_called()

    def test_only_consecutive_confirmed_misses_allow_a_write(self):
        for states, before, publish in [
            (["missing", "missing"], True, True),
            (["missing", OSError(), "verified"], True, False),
            (["missing", "missing", "verified"], False, False),
            (["pending", "missing", "missing", "verified"], True, False),
        ]:
            inspect = Mock(side_effect=states)
            self.assertEqual(registry.needs_publish("test", inspect, before=before), publish)
            self.assertEqual(inspect.call_count, len(states))
        for states in ([OSError()] * 6, ["pending"] + ["missing"] * 5, ["missing", OSError()] * 3):
            with self.assertRaises(ValueError):
                registry.needs_publish("test", Mock(side_effect=states), before=True)
        with self.assertRaises(ValueError):
            registry.needs_publish("test", lambda: "missing", before=False)

    def test_registry_http_errors_are_not_absence(self):
        for code in (301, 401, 403, 404, 429, 500, 503):
            with patch("http.client.HTTPSConnection") as https:
                https.return_value.getresponse.return_value.status = code
                with self.assertRaises((ValueError, OSError)):
                    registry.read("registry.npmjs.org", "/forgemap")

    def test_staged_crate_and_index_must_match(self):
        root = "forgemap-" + VERSION
        package = Path(f"target/package/{root}.crate")
        package.parent.mkdir(parents=True)
        for git in ({"sha1": SHA}, {"sha1": SHA, "dirty": True}, {"sha1": "b" * 40}):
            make_tar(package, [(f"{root}/Cargo.lock", b"fixture"),
                               (f"{root}/.cargo_vcs_info.json", json.dumps({"git": git}).encode())])
            if git == {"sha1": SHA}:
                self.assertEqual(registry.crate_checksum(VERSION), sha256(package))
            else:
                with self.assertRaises(ValueError):
                    registry.crate_checksum(VERSION)
        checksum = "a" * 64
        record = {"name": "forgemap", "vers": VERSION, "cksum": checksum, "yanked": False}

        def inspect(*lines):
            encoded = "\n".join(map(json.dumps, lines)).encode()
            with patch.object(registry, "read", return_value=encoded):
                return registry.inspect_crate(VERSION, checksum)

        self.assertEqual(inspect(record), "verified")
        self.assertEqual(inspect(dict(record, vers="0.28.1")), "missing")
        for entries in [[], [dict(record, name="other")], [record, record],
                        [dict(record, cksum="c" * 64)], [dict(record, yanked=True)]]:
            with self.assertRaises(ValueError):
                inspect(*entries)

    def test_exact_launcher_and_platform_contracts(self):
        for p in [*TARGETS, "launcher"]:
            manifest = registry.manifest_for(PACKAGE, p)
            self.assertNotIn("private", manifest)
            if p == "launcher":
                self.assertEqual(manifest["optionalDependencies"],
                                 {f"@kirchdev/forgemap-{key}": VERSION for key in TARGETS})
            else:
                self.assertEqual(manifest["os"] + manifest["cpu"], p.split("-"))
                self.assertIs(manifest["preferUnplugged"], True)
            entry = dict(manifest, dist={"integrity": "sha512-test"})
            name = manifest["name"]

            def inspect(remote, latest=None):
                with patch.object(registry, "read", return_value=packument(name, remote, latest)):
                    return registry.inspect_npm(manifest, "sha512-test")

            self.assertEqual(inspect(entry), "verified")
            self.assertEqual(inspect(None), "missing")
            self.assertEqual(inspect(entry, "0.28.1"), "pending")
            bad = [dict(entry, dist={"integrity": "other"}), dict(entry, name="other")]
            if p == "launcher":
                for replacement in [None, "0.28.1", "^" + VERSION]:
                    deps = dict(entry["optionalDependencies"])
                    win = "@kirchdev/forgemap-win32-x64"
                    if replacement:
                        deps[win] = replacement
                    else:
                        del deps[win]
                    bad.append(dict(entry, optionalDependencies=deps))
                bad.append(dict(entry, optionalDependencies={"extra": VERSION} | deps))
            else:
                bad.append(dict(entry, cpu=["other"]))
            for remote in bad:
                with self.assertRaises(ValueError):
                    inspect(remote)

    def test_prereleases_use_next_without_changing_latest(self):
        package = dict(PACKAGE, version=VERSION + "-rc.3")
        manifest = registry.manifest_for(package, "launcher")
        name, version = manifest["name"], manifest["version"]
        entry = dict(manifest, dist={"integrity": "sha512-test"})
        body = json.loads(packument(name))

        def inspect():
            with patch.object(registry, "read", return_value=json.dumps(body).encode()):
                return registry.inspect_npm(manifest, "sha512-test")

        self.assertEqual(inspect(), "missing")
        body["versions"][version] = entry
        self.assertEqual(inspect(), "pending")
        body["dist-tags"]["next"] = version
        self.assertEqual(inspect(), "verified")
        body["dist-tags"]["latest"] = version
        with self.assertRaisesRegex(ValueError, "latest"):
            inspect()
        body = json.loads(packument(name))
        newer = VERSION + "-rc.12"
        body["versions"][newer] = dict(entry, version=newer)
        body["dist-tags"]["next"] = newer
        with self.assertRaisesRegex(ValueError, "backwards"):
            inspect()
        staged = (manifest, Path("/test/archive.tgz"), "sha512-test")
        with patch.object(registry, "pack", return_value=staged), \
                patch.object(registry, "inspect_npm", side_effect=["missing", "missing", "verified"]), \
                patch("subprocess.run") as upload:
            registry.publish_npm(None, "launcher", package)
            self.assertEqual(upload.call_args.args[0][4:6], ["--tag", "next"])

    def test_no_rollback_or_untrusted_npm_metadata(self):
        package = registry.manifest_for(PACKAGE, "launcher")
        for body in (b"{}", b"null", b"<html>", packument("wrong"),
                     packument("forgemap", {"name": "forgemap", "version": "0.30.0"})):
            with patch.object(registry, "read", return_value=body), \
                    self.assertRaises((ValueError, KeyError, TypeError)):
                registry.inspect_npm(package, "sha512-test")

    @unittest.skipUnless(shutil.which("npm"), "requires npm for real offline packing")
    def test_concurrent_windows_failure_retry_and_noop_replay(self):
        native = {f"@kirchdev/forgemap-{key}" for key in TARGETS}
        windows = "@kirchdev/forgemap-win32-x64"
        barrier = threading.Barrier(5, timeout=30)
        live, uploads, verified, directories = {}, [], set(), set()
        run = subprocess.run

        def read(host, path):
            self.assertEqual(host, "registry.npmjs.org")
            name = unquote(path.lstrip("/"))
            if name in live:
                verified.add(name)
            return packument(name, live.get(name))

        def command(args, **kwargs):
            if args[0] == "npm":
                self.assertIn("--offline", args)
                self.assertIn("--ignore-scripts", args)
                return run(args, **kwargs)
            self.assertEqual(args[:3], ["bumpthis", "publish", "npm"])
            self.assertEqual(args[4:], ["--tag", "latest", "--provenance", "--write"])
            path = args[3]
            self.assertEqual(kwargs["cwd"], path.parent)
            self.assertNotIn(path.parent, directories)
            directories.add(path.parent)
            with tarfile.open(path) as tar:
                manifest = json.load(tar.extractfile("package/package.json"))
                launcher = manifest["name"] == "forgemap"
                binary, = [f for f in tar.getmembers() if f.name.startswith("package/bin/")]
                self.assertEqual(binary.mode, 0o644 if launcher else 0o755)
                keys = ["version", "license", "repository", "homepage", "description", "name"]
                keys += ["bin", "files", "optionalDependencies"] if launcher else [
                    "os", "cpu", "preferUnplugged", "files"
                ]
                self.assertEqual(list(manifest), keys)
            name = manifest["name"]
            uploads.append(name)
            if name == "forgemap":
                self.assertTrue(native <= verified)
            elif not barrier.broken and len(uploads) <= 5:
                barrier.wait()
            if name == windows and uploads.count(windows) == 1:
                return subprocess.CompletedProcess(args, 1)
            digest = base64.b64encode(hashlib.sha512(path.read_bytes()).digest()).decode()
            live[name] = dict(manifest, dist={"integrity": "sha512-" + digest})
            return subprocess.CompletedProcess(args, 0)

        with patch.object(registry, "read", read), patch.object(registry, "verify_signed") as verify, \
                patch("subprocess.run", side_effect=command):
            with contextlib.redirect_stdout(io.StringIO()), self.assertRaisesRegex(ValueError, "win32-x64"):
                registry.npm()
            self.assertCountEqual(uploads, native)
            self.assertEqual(verified, native - {windows})
            registry.npm()
            self.assertEqual(uploads[5:], [windows, "forgemap"])
            self.assertEqual(verified, native | {"forgemap"})
            registry.npm()
            self.assertEqual(len(uploads), 7)
            self.assertEqual(verify.call_count, 3)

    def test_an_interrupted_npm_run_continues_with_the_missing_packages(self):
        """Lose the runner at each upload, before or after npm accepted it, and rerun the job."""
        native = {f"@kirchdev/forgemap-{key}" for key in TARGETS}

        class RunnerLost(BaseException):
            pass

        def release(live, scanning, lost_at=None, accepted=True):
            seen, lock = [], threading.Lock()

            def pack(_directory, platform, package):
                return registry.manifest_for(package, platform), Path(platform + ".tgz"), "sha512-" + platform

            def read(_host, path):
                name = unquote(path.lstrip("/"))
                return packument(name, live.get(name))

            def upload(args, **kwargs):
                platform = args[3].stem
                manifest = registry.manifest_for(PACKAGE, platform)
                name = manifest["name"]
                with lock:
                    seen.append(name)
                    self.assertFalse(name in live or name in scanning, f"Second upload of {name}")
                    if name == "forgemap":
                        self.assertLessEqual(native, live.keys())
                    entry = dict(manifest, dist={"integrity": "sha512-" + platform})
                    if len(seen) == lost_at:
                        if accepted:
                            scanning[name] = entry
                        raise RunnerLost
                    live[name] = entry
                return subprocess.CompletedProcess(args, 0)

            with patch.object(registry, "verify_signed"), patch.object(registry, "pack", pack), \
                    patch.object(registry, "read", read), patch("subprocess.run", upload), \
                    contextlib.redirect_stdout(io.StringIO()):
                registry.npm()
            return seen

        for lost_at in range(1, 7):
            for accepted in (True, False):
                with self.subTest(lost_at=lost_at, accepted=accepted):
                    live, scanning = {}, {}
                    with self.assertRaises(RunnerLost):
                        release(live, scanning, lost_at, accepted)
                    self.assertNotIn("forgemap", live)
                    # The operator reruns the job once npm serves the accepted package.
                    live.update(scanning)
                    missing = (native | {"forgemap"}) - live.keys()
                    self.assertCountEqual(release(live, {}), missing)
                    self.assertEqual(live.keys(), native | {"forgemap"})
                    self.assertEqual(release(live, {}), [])

        # Above, the other uploads still finish. A lost machine can leave any of the platforms open.
        published = {}
        release(published, {})
        for size in range(len(native) + 1):
            for visible in combinations(sorted(native), size):
                with self.subTest(visible=visible):
                    live = {name: published[name] for name in visible}
                    *platforms, last = release(live, {})
                    self.assertCountEqual(platforms, native - set(visible))
                    self.assertEqual(last, "forgemap")
                    self.assertEqual(live, published)
                    self.assertEqual(release(live, {}), [])

    def test_accepted_upload_outlasts_the_npm_scan(self):
        manifest = registry.manifest_for(PACKAGE, "linux-arm64")
        staged = (manifest, Path("/test/archive.tgz"), "sha512-test")
        never, failed = float("inf"), subprocess.CalledProcessError
        # The fastest, a usual and the slowest scan of past releases, also with a
        # slow registry. A failed upload keeps the short read-back, or a real
        # error would stay hidden. A conflicting version stops at once.
        for scan, read, status, state, error, longest in [
            (75, 0, 0, "verified", None, 80), (128, 1, 0, "verified", None, 135),
            (853, 0, 0, "verified", None, 858), (853, 10, 0, "verified", None, 878),
            (never, 0, 0, "", ValueError, 1800), (never, 1, 0, "", ValueError, 1801),
            (never, 10, 0, "", ValueError, 1810), (never, 700, 0, "", ValueError, 2500),
            (75, 1, 0, "conflict", ValueError, 82), (never, 0, 1, "", ValueError, 30),
            (75, 0, 1, "verified", ValueError, 30), (10, 0, 1, "verified", failed, 15),
        ]:
            clock, reads, uploads = [0], [], []

            def sleep(seconds):
                clock[0] += seconds

            def upload(*args, **kwargs):
                uploads.append(clock[0])
                return subprocess.CompletedProcess(["fixture"], status)

            def inspect(*args):
                reads.append(clock[0])
                clock[0] += read
                if not uploads or clock[0] - uploads[0] < scan:
                    return "missing"
                if state == "conflict":
                    raise ValueError("Conflicting archive")
                return state

            with self.subTest(scan=scan, read=read, status=status), patch("time.sleep", sleep), \
                    patch("time.monotonic", lambda: clock[0]), \
                    patch.object(registry, "pack", return_value=staged), \
                    patch.object(registry, "inspect_npm", inspect), \
                    patch("subprocess.run", upload), contextlib.redirect_stdout(io.StringIO()):
                with self.assertRaises(error) if error else contextlib.nullcontext():
                    registry.publish_npm(None, "linux-arm64", PACKAGE)
                self.assertEqual(len(uploads), 1)
                waited = clock[0] - uploads[0]
                self.assertLessEqual(waited, longest)
                self.assertLess(reads[-1] - uploads[0], registry.SCAN)
                if status == 0:
                    self.assertGreaterEqual(waited, min(scan, registry.SCAN - read - 5))

    def test_failed_upload_is_checked_but_never_repeated_or_hidden(self):
        manifest = registry.manifest_for(PACKAGE, "win32-x64")
        staged = (manifest, Path("/test/archive.tgz"), "sha512-test")
        with patch.object(registry, "pack", return_value=staged), \
                patch.object(registry, "inspect_npm", side_effect=["missing", "missing", "verified"]) as inspect, \
                patch("subprocess.run", return_value=subprocess.CompletedProcess(["fixture"], 1)) as upload, \
                self.assertRaises(subprocess.CalledProcessError):
            registry.publish_npm(None, "win32-x64", PACKAGE)
        self.assertEqual(inspect.call_count, 3)
        self.assertEqual(upload.call_count, 1)


class HomebrewTests(Fixture):
    def formula(self, version):
        return "".join(f'  url "{homebrew.PREFIX}{version}/{name}"\n  sha256 "{"0" * 64}"\n'
                       for platform, name in ARCHIVES.items() if not platform.startswith("win32-"))

    def test_update_and_no_downgrade(self):
        updated = homebrew.updated(self.formula("0.28.1"), VERSION)
        for p, name in ARCHIVES.items():
            if p != "win32-x64":
                self.assertIn(f'v{VERSION}/{name}"\n  sha256 "{sha256(RELEASE / name)}"', updated)
        self.assertEqual(homebrew.updated(updated, VERSION), updated)
        self.assertEqual(homebrew.updated(updated, "0.28.1"), updated)

    def test_conflict_partial_and_wrong_origin(self):
        old = self.formula("0.28.1")
        for text in (self.formula(VERSION), old.replace("0.28.1", VERSION, 1),
                     old.replace("github.com", "example.org", 1), old + old,
                     old.replace("x86_64", "aarch64", 1), old.replace("sha256", "comment", 1)):
            with self.assertRaises(ValueError):
                homebrew.updated(text, VERSION)

    def test_readback_must_match_written_formula(self):
        homebrew.STAGE.mkdir()
        (homebrew.STAGE / "next.rb").write_text("expected")
        with patch.object(homebrew, "formula", side_effect=[("sha", "old"), ("sha", "expected")]):
            homebrew.verify()
        with patch.object(homebrew, "formula", return_value=("sha", "wrong")), self.assertRaises(ValueError):
            homebrew.verify()


if __name__ == "__main__":
    unittest.main()
