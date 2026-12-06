"""Exercise a signed release with generated keys and disposable payloads."""
import base64
import functools
import hashlib
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
from threading import Thread
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[2]


class SignedStage(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.stage = self.root / "stage"
        self.stage.mkdir()
        for name in ("package.json", "Cargo.toml", "forgemap.schema.json", "LICENSE", "install.sh"):
            shutil.copyfile(ROOT / name, self.root / name)
        shutil.copytree(ROOT / "npm", self.root / "npm")
        self.script = self.root / "scripts/distribution/stage.py"
        self.script.parent.mkdir(parents=True)
        shutil.copyfile(ROOT / "scripts/distribution/stage.py", self.script)
        self.key = self.new_key("test.key")
        # Model a release-please checkout in scratch. The host fixture binary was built from this crate.
        self.version = tomllib.loads((self.root / "Cargo.toml").read_text())["package"]["version"]
        self.write_release_metadata(self.version, self.version)
        self.tag = "v" + self.version
        native = os.environ.get("FORGEMAP_FIXTURE_BINARY")
        stub = f'#!/bin/sh\necho forgemap {self.version}\n'.encode()
        self.binary = Path(native).read_bytes() if native else stub
        host_arch = "aarch64" if os.uname().machine in ("aarch64", "arm64") else "x86_64"
        host_os = "apple-darwin" if sys.platform == "darwin" else "unknown-linux-musl"
        self.host_target = f"{host_arch}-{host_os}"
        self.host_platform = subprocess.check_output(["node", "-p", "process.platform+'-'+process.arch"], text=True).strip()
        for arch in ("aarch64", "x86_64"):
            for os_name in ("unknown-linux-musl", "apple-darwin"):
                target = f"{arch}-{os_name}"
                content = self.binary if target == self.host_target else stub
                with tarfile.open(self.stage / f"forgemap-{target}.tar.gz", "w:gz", compresslevel=1) as archive:
                    info = tarfile.TarInfo("forgemap")
                    info.size, info.mode = len(content), 0o755
                    archive.addfile(info, io.BytesIO(content))
        (self.stage / f"forgemap-{self.version}.crate").write_bytes(b"synthetic crate")
        self.run_stage("prepare")
        self.run_stage("sign", self.key)

    def new_key(self, name, password=None):
        """Make the release key pair: unencrypted, or sealed with the given password lines."""
        pub = self.root / "minisign.pub"
        current = (pub if pub.exists() else ROOT / "minisign.pub").read_text().splitlines()[1]
        key = self.root / name
        command = ["minisign", "-G", "-f", "-p", pub, "-s", key] + ([] if password else ["-W"])
        subprocess.run(command, input=password or "", text=True, capture_output=True, check=True)
        fresh = pub.read_text().splitlines()[1]
        for copy in ("Cargo.toml", "install.sh"):
            path = self.root / copy
            path.write_text(path.read_text().replace(current, fresh))
        return key

    def test_sign_takes_only_an_unencrypted_key(self):
        # The workflow writes the secret store's value plus a newline, so a value pasted with its
        # own trailing newline (or CRLF) yields one more line; minisign itself accepts that.
        stored = self.root / "stored.key"
        stored.write_bytes(self.key.read_bytes().replace(b"\n", b"\r\n") + b"\n")
        self.run_stage("sign", stored)
        self.run_stage("verify")
        single = self.root / "single.key"
        single.write_text(self.key.read_text().splitlines()[1] + "\n")
        self.assertIn("unattended", self.run_stage("sign", single, ok=False).stderr)
        # rsign generate -W seals the key with an EMPTY password (KDF "Sc"), as does minisign -G
        # given empty lines; the unattended signer refuses it before minisign runs.
        sealed = self.new_key("sealed.key", "\n\n")
        self.assertEqual(base64.b64decode(sealed.read_text().splitlines()[1])[2:4], b"Sc")
        self.assertIn("unattended", self.run_stage("sign", sealed, ok=False).stderr)

    def write_release_metadata(self, npm, manifest):
        path = self.root / "package.json"
        package = json.loads(path.read_text())
        path.write_text(json.dumps(dict(package, version=npm)))
        (self.root / ".release-please-manifest.json").write_text(json.dumps({".": manifest}))

    def test_preflight_from_development_through_first_native_tag(self):
        cargo = self.root / "Cargo.toml"
        original = cargo.read_text()
        def crate(version):
            cargo.write_text(original.replace(f'version = "{self.version}"', f'version = "{version}"', 1))

        crate("0.14.0")
        self.write_release_metadata("0.12.0", "0.12.0")
        self.assertIn("crate version", self.run_stage("preflight", tag="v0.12.0", ok=False).stderr)
        self.assertIn("npm version", self.run_stage("preflight", tag="v0.14.0", ok=False).stderr)

        self.write_release_metadata("0.14.0", "0.14.0")  # Promotion keeps the last TypeScript release.
        tag = "v0.15.0"
        self.assertIn("crate version", self.run_stage("preflight", tag=tag, ok=False).stderr)
        crate("0.15.0")
        self.assertIn("npm version", self.run_stage("preflight", tag=tag, ok=False).stderr)
        self.write_release_metadata("0.15.0", "0.14.0")
        self.assertIn("manifest version", self.run_stage("preflight", tag=tag, ok=False).stderr)
        self.write_release_metadata("0.15.0", "0.15.0")
        self.run_stage("preflight", tag=tag)

    def run_stage(self, action, *extra, tag=None, ok=True):
        result = subprocess.run([sys.executable, self.script, action, tag or self.tag, self.stage, *extra],
                                text=True, capture_output=True)
        self.assertEqual(result.returncode == 0, ok, result.stderr)
        return result

    def test_installer_verifies_release_then_replaces_atomically(self):
        # curl reads the staged asset named in its URL. Only the transport is mocked.
        tools = self.root / "tools"
        tools.mkdir()
        curl = tools / "curl"
        curl.write_text('#!/bin/sh\nwhile [ "$#" -gt 3 ]; do shift; done\ntest "$2" = -o || exit 1\ncp "$FIXTURE_STAGE/${1##*/}" "$3"\n')
        curl.chmod(0o755)
        env = dict(os.environ, PATH=str(tools) + ":" + os.environ["PATH"], FIXTURE_STAGE=str(self.stage))
        directory = self.root / "bin with spaces"
        cmd = ["sh", self.root / "install.sh", "--dir", directory, "--version", self.version]
        subprocess.run(cmd, env=env, check=True)
        self.assertEqual((directory / "forgemap").read_bytes(), self.binary)
        self.assertTrue((directory / ".forgemap-standalone").samefile(directory / "forgemap"))
        previous = b"previous installation"
        (directory / "forgemap").write_bytes(previous)
        for file in ("SHA256SUMS", f"forgemap-{self.host_target}.tar.gz"):
            signature = self.stage / (file + ".sig")
            original = signature.read_bytes()
            digest = hashlib.sha256((self.stage / file).read_bytes()).hexdigest()
            # A genuine signature on the right bytes for a different tag.
            subprocess.run(["minisign", "-S", "-s", self.key, "-m", self.stage / file,
                            "-x", signature, "-t", f"forgemap tag=v0.0.1 file={file} sha256={digest}"],
                           check=True)
            result = subprocess.run(cmd, env=env, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual((directory / "forgemap").read_bytes(), previous)
            signature.write_bytes(original)
        directory.chmod(0o777)
        result = subprocess.run(cmd, env=env, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual((directory / "forgemap").read_bytes(), previous)

    @unittest.skipUnless(shutil.which("cargo-binstall"), "cargo-binstall fixture tool unavailable")
    def test_signed_cargo_binstall(self):
        class Handler(SimpleHTTPRequestHandler):
            def log_message(self, fmt, *args):
                pass
        server = ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Handler, directory=self.root))
        thread = Thread(target=server.serve_forever)
        thread.start()
        self.addCleanup(server.server_close)
        self.addCleanup(thread.join)
        self.addCleanup(server.shutdown)
        (self.root / "releases/download").mkdir(parents=True)
        (self.root / "releases/download" / self.tag).symlink_to(self.stage, target_is_directory=True)
        (self.root / "src").mkdir()
        (self.root / "src/main.rs").write_text("fn main() {}")
        manifest = self.root / "Cargo.toml"
        manifest.write_text(manifest.read_text().replace("https://github.com/kirchDev/forgemap",
                                                         f"http://127.0.0.1:{server.server_port}"))
        dest = self.root / "install"
        dest.mkdir()
        command = ["cargo-binstall", "--allow-insecure-http", "--no-confirm", "--disable-telemetry", "--no-discover-github-token",
                   "--no-track", "--only-signed", "--disable-strategies", "compile",
                   "--manifest-path", str(manifest), "--install-path", str(dest),
                   "forgemap"]
        env = {key: os.environ[key] for key in ("PATH", "LD_LIBRARY_PATH") if key in os.environ}
        env.update(HOME=str(self.root), CARGO_HOME=str(self.root / ".cargo"))
        subprocess.run(command, env=env, cwd=self.root, timeout=30, check=True)
        self.assertEqual((dest / "forgemap").read_bytes(), self.binary)
        (dest / "forgemap").unlink()
        (self.stage / f"forgemap-{self.host_target}.tar.gz.sig").write_bytes(b"invalid fixture signature")
        result = subprocess.run(command, env=env, cwd=self.root, timeout=30, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((dest / "forgemap").exists())

    def test_local_npm_install_from_signed_tarballs(self):
        project = self.root / "project"
        project.mkdir()
        (project / "package.json").write_text('{"name":"fixture","private":true}')
        paths = [self.stage / f"forgemap-{self.version}.tgz", self.stage / f"forgemap-{self.host_platform}-{self.version}.tgz"]
        subprocess.run(["npm", "install", "--offline", "--ignore-scripts", "--no-audit", "--no-fund", *paths],
                       cwd=project, check=True, env=dict(os.environ, npm_config_cache=str(self.root / "cache")))
        result = subprocess.check_output([project / "node_modules/.bin/forgemap", "--version"], text=True)
        self.assertEqual(result.strip(), "forgemap " + self.version)

        # The installed native package provides a CLI only. Probe both former
        # library entry points through the same resolution used by applications.
        for specifier in ("forgemap", "forgemap/config"):
            result = subprocess.run(["node", "--input-type=module", "-e",
                                     "await import(process.argv[1])", specifier],
                                    cwd=project, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("ERR_MODULE_NOT_FOUND", result.stderr)

    def test_signed_npm_packages_match_binary_and_reject_tampering(self):
        self.run_stage("verify")
        with tarfile.open(self.stage / f"forgemap-{self.host_platform}-{self.version}.tgz") as platform:
            self.assertEqual(platform.extractfile("package/bin/forgemap").read(), self.binary)
        with tarfile.open(self.stage / f"forgemap-{self.version}.tgz") as wrapper:
            manifest = json.load(wrapper.extractfile("package/package.json"))
            self.assertNotIn("exports", manifest)
            self.assertEqual(manifest["name"], "forgemap")
            self.assertEqual(manifest["version"], self.version)
            self.assertEqual(manifest["optionalDependencies"], {
                f"@kirchdev/forgemap-{os_name}-{arch}": self.version
                for os_name in ("linux", "darwin") for arch in ("x64", "arm64")
            })
        for name in manifest["optionalDependencies"]:
            with tarfile.open(self.stage / f"{name.split('/')[1]}-{self.version}.tgz") as platform:
                package = json.load(platform.extractfile("package/package.json"))
                self.assertEqual((package["name"], package["version"]), (name, self.version))
        (self.stage / f"forgemap-{self.host_platform}-{self.version}.tgz").write_bytes(b"other")
        self.run_stage("verify", ok=False)


if __name__ == "__main__":
    unittest.main()
