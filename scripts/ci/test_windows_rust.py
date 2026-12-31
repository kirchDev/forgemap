"""Checks of the Rust setup in the Windows jobs. Run from the repository root."""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "windows-rust.py"
WORKFLOW = SCRIPT.parents[2] / ".github/workflows/ci.yml"
COMPILER = "release: 1.100.1\nhost: x86_64-pc-windows-msvc\n"


class EmptyCache(BaseHTTPRequestHandler):
    """Know no cache, but keep the keys of every request."""

    def do_GET(self):
        self.server.requests.append(self.path)
        self.send_response(204)
        self.end_headers()

    def log_message(self, *args):
        pass


class WindowsRustTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.directory = Path(directory.name)
        self.ready = self.directory / "rust-ready"
        self.env = {**os.environ, "RUNNER_TEMP": directory.name, "PATH": f"{directory.name}{os.pathsep}{os.environ['PATH']}"}
        self.pin("1.100.1")

    def pin(self, version):
        Path(self.directory, "rust-toolchain.toml").write_text(f'[toolchain]\nchannel = "{version}"\n')

    def tool(self, name, script):
        path = self.directory / name
        path.write_text(f"#!/bin/sh\n{script}\n")
        path.chmod(0o755)

    def start(self, *args):
        return subprocess.Popen([sys.executable, SCRIPT, *args], cwd=self.directory, env=self.env,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

    def result(self, *args):
        step = self.start(*args)
        return *step.communicate(timeout=60), step.returncode

    def test_only_an_exact_version_gives_a_key_or_an_installation(self):
        self.tool("rustup", "echo installed")
        for version in ("1.100.1", "1.101.0"):
            self.pin(version)
            answer = COMPILER.replace("1.100.1", version) + "commit-hash: pinned\n"
            self.assertEqual(self.result("rustc", "-vV"), (answer, "", 0))
        for version in ("stable", "nightly", "nightly-2026-12-01", "1.100", "1.101.0-beta.1", "1.100.1-x86_64-pc-windows-gnu"):
            self.pin(version)
            for args in (["rustc", "-vV"], ["--install"]):
                output, error, code = self.result(*args)
                self.assertEqual((output, code), ("", 1))
                self.assertIn(f"not {version}", error)

    def test_the_job_fails_without_the_compiler_that_the_key_names(self):
        self.tool("rustup", '[ "$*" = "toolchain install --no-self-update" ]')
        for installed, status, code in ((COMPILER, 0, 0), (COMPILER, 9, 1), (COMPILER.replace("1.100.1", "1.101.0"), 0, 1),
                                        (COMPILER.replace("x86_64", "aarch64"), 0, 1), ("", 0, 1)):
            self.tool("rustc", f"printf '{installed}'; exit {status}")
            self.assertEqual(self.result("--install")[2], code, (installed, status))
        self.ready.unlink()
        self.tool("rustc", f"printf '{COMPILER}'")
        self.tool("rustup", "exit 7")
        self.assertEqual(self.result("--install")[2], 1)
        self.assertTrue(self.ready.exists(), "a waiting command must not outlast a failed installation")

    def test_any_other_command_waits_for_the_installation_and_keeps_its_result(self):
        self.tool("cargo", 'echo "real $*"; exit 3')
        saving = ["cargo", "metadata", "--all-features", "--format-version", "1"]
        step = self.start(*saving)
        time.sleep(0.5)
        self.assertIsNone(step.poll())
        self.ready.touch()
        self.assertEqual((*step.communicate(timeout=60), step.returncode), (f"real {' '.join(saving[1:])}\n", "", 3))

    @unittest.skipUnless(os.environ.get("CI"), "runs the pinned rust-cache from GitHub, which belongs on a runner")
    def test_the_pinned_rust_cache_asks_nothing_else_and_its_key_follows_the_inputs(self):
        [revision] = set(re.findall(r"Swatinem/rust-cache@(\w+)", WORKFLOW.read_text(encoding="utf-8")))
        action = self.directory / "action"
        subprocess.run(["git", "init", "-q", action], check=True)
        for pause in (5, 15, 0):
            if not subprocess.run(["git", "fetch", "-q", "--depth=1", "https://github.com/Swatinem/rust-cache", revision],
                                  cwd=action).returncode:
                break
            time.sleep(pause)
        subprocess.run(["git", "checkout", "-q", "FETCH_HEAD"], cwd=action, check=True)
        description = (action / "action.yml").read_text(encoding="utf-8")

        asked = self.directory / "asked"
        self.tool("ask", f'echo "$*" >> "{asked}"\nexec "{sys.executable}" "{SCRIPT}" "$@"')
        # A new question must show up at once instead of waiting for an installation.
        self.ready.touch()
        for name in ("cargo", "rustc", "rustup"):
            self.tool(name, f'echo "started {name} $*" >> "{asked}"')
        server = HTTPServer(("127.0.0.1", 0), EmptyCache)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.env |= {
            **{f"INPUT_{name.upper()}": value
               for name, value in re.findall(r'^  ([\w-]+):\n(?:    .*\n)*?    default: "(.*)"$', description, re.M)},
            "INPUT_SHARED-KEY": "test", "INPUT_CMD-FORMAT": "ask {0}",
            "ACTIONS_CACHE_URL": f"http://127.0.0.1:{server.server_port}/",
            **{name: os.devnull for name in ("GITHUB_ENV", "GITHUB_OUTPUT", "GITHUB_STATE")},
        }

        def key(pin="1.100.1", manifest=lambda text: text, lock=lambda text: text, **env):
            self.pin(pin)
            for name, change in (("Cargo.toml", manifest), ("Cargo.lock", lock)):
                Path(self.directory, name).write_text(change(Path(name).read_text(encoding="utf-8")), encoding="utf-8")
            asked.write_text("")
            server.requests = []
            restore = subprocess.run(["node", action / re.search(r'main: "(.*)"', description)[1]], cwd=self.directory,
                                     env={**self.env, **env}, capture_output=True, text=True)
            self.assertEqual(asked.read_text().splitlines(), [
                "rustc -vV",
                "rustup toolchain list --quiet",
                "cargo metadata --all-features --format-version 1 --no-deps",
            ], restore.stdout)
            self.assertEqual(len(server.requests), 1, restore.stdout)
            return server.requests[0]

        before = key()
        self.assertEqual(key(manifest=lambda text: re.sub('(?m)^version = ".*"', 'version = "99.0.0"', text, count=1)), before)
        changed = [key(pin="1.101.0"), key(manifest=lambda text: text + '[target.new.dependencies]\nnew = "1"\n'),
                   key(lock=lambda text: text.replace('checksum = "', 'checksum = "0', 1)), key(RUSTFLAGS="-Copt-level=1")]
        self.assertEqual(len({before, *changed}), 5)

    def test_the_only_manifest_is_part_of_the_key(self):
        manifest = Path("Cargo.toml")
        self.assertNotIn("workspace", tomllib.loads(manifest.read_text(encoding="utf-8")))
        shutil.copy(manifest, self.directory)
        answer, _, _ = self.result("cargo", "metadata", "--all-features", "--format-version", "1", "--no-deps")
        [package] = json.loads(answer)["packages"]
        self.assertTrue(Path(self.directory, "Cargo.toml").samefile(package["manifest_path"]))


if __name__ == "__main__":
    unittest.main()
