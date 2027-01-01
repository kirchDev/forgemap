"""Checks of the Rust setup in CI, mostly of the Windows and macOS jobs. Run from the repository root."""

import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import textwrap
import threading
import time
import tomllib
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "background-rust.py"
WORKFLOWS = SCRIPT.parents[2] / ".github/workflows"
COMPILERS = {
    "Windows": "release: 1.100.1\nhost: x86_64-pc-windows-msvc\n",
    "macOS": "release: 1.100.1\nhost: aarch64-apple-darwin\n",
    "Linux": f"release: 1.100.1\nhost: {platform.machine()}-unknown-linux-gnu\n",
}
# Every TCP connection of Node starts here. Any other address than the test server ends the action.
GUARD = """
const { Socket } = require("node:net");
const connect = Socket.prototype.connect;
Socket.prototype.connect = function (...args) {
  const [to] = Array.isArray(args[0]) ? args[0] : args;
  if (to.host !== "127.0.0.1" || Number(to.port) !== PORT) {
    console.error("rust-cache connects to", to.host ?? to.path, to.port);
    process.exit(1);
  }
  return connect.apply(this, args);
};
"""


class EmptyCache(BaseHTTPRequestHandler):
    """Know no cache, but keep the keys of every request."""

    def do_GET(self):
        self.server.requests.append(self.path)
        self.send_response(204)
        self.end_headers()

    def log_message(self, *args):
        pass


class BackgroundRustTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.directory = Path(directory.name)
        self.ready = self.directory / "rust-ready"
        self.env = {**os.environ, "RUNNER_TEMP": directory.name, "PATH": f"{directory.name}{os.pathsep}{os.environ['PATH']}"}
        for name in ("TARGET", "RUSTUP_DOWNLOAD_TIMEOUT"):
            self.env.pop(name, None)
        self.pin("1.100.1")

    def pin(self, version):
        Path(self.directory, "rust-toolchain.toml").write_text(f'[toolchain]\nchannel = "{version}"\n')

    def tool(self, name, script):
        path = self.directory / name
        path.write_text(f"#!/bin/sh\n{script}\n")
        path.chmod(0o755)

    def rustc(self, compiler, toolchain=None, status=0):
        """The installed compiler. Without another name its toolchain is called like the pinned one."""
        toolchain = toolchain or "-".join(re.findall(": (.+)", compiler))
        self.tool("rustc", f"""case $* in
              -vV) printf '{compiler}' ;;
              '--print sysroot') echo '/rustup/toolchains/{toolchain}' ;;
            esac
            exit {status}""")

    def start(self, *args):
        return subprocess.Popen([sys.executable, SCRIPT, *args], cwd=self.directory, env=self.env,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

    def result(self, *args):
        step = self.start(*args)
        return *step.communicate(timeout=60), step.returncode

    def test_only_an_exact_version_gives_a_key_or_an_installation(self):
        self.tool("rustup", "echo installed")
        for system, compiler in COMPILERS.items():
            self.env["RUNNER_OS"] = system
            for version in ("1.100.1", "1.101.0"):
                self.pin(version)
                answer = compiler.replace("1.100.1", version) + "commit-hash: pinned\n"
                self.assertEqual(self.result("rustc", "-vV"), (answer, "", 0))
        for version in ("stable", "nightly", "nightly-2026-12-01", "1.100", "1.101.0-beta.1", "1.100.1-x86_64-pc-windows-gnu"):
            self.pin(version)
            for args in (["rustc", "-vV"], ["--install"]):
                output, error, code = self.result(*args)
                self.assertEqual((output, code), ("", 1))
                self.assertIn(f"not {version}", error)

    def test_only_the_pinned_toolchain_passes(self):
        self.tool("rustup", '[ "$*" = "toolchain install --no-self-update" ]')
        for system, compiler in COMPILERS.items():
            self.env["RUNNER_OS"] = system
            host = compiler.split()[-1]
            self.rustc(compiler)
            for step in ("--install", "--check"):
                self.assertEqual(self.result(step), ("", "", 0), (system, step))
            for broken in ({"status": 9}, {"compiler": ""}, {"compiler": compiler.replace("1.100.1", "1.101.0")},
                           {"compiler": compiler.replace(host, "other")}, {"toolchain": "1.100.1-other"},
                           # The same compiler under another name, such as the stable of the runner image.
                           {"toolchain": f"stable-{host}"}):
                self.rustc(**{"compiler": compiler, "toolchain": f"1.100.1-{host}", **broken})
                self.assertEqual(self.result("--check")[2], 1, (system, broken))
            self.assertEqual(self.result("--install")[2], 1, "the installation has to end with the same check")

    def test_a_failed_installation_fails_the_job_and_ends_the_waiting(self):
        self.env["RUNNER_OS"] = "macOS"
        self.rustc(COMPILERS["macOS"])
        for end in ("exit 7", "kill -9 $$"):
            self.tool("rustup", end)
            self.assertEqual(self.result("--install")[2], 1, end)
            self.assertTrue(self.ready.exists(), "a waiting command must not outlast a failed installation")
            self.ready.unlink()

    def test_every_native_build_starts_only_with_the_pinned_rust(self):
        [step] = (WORKFLOWS / "binaries.yml").read_text(encoding="utf-8").split("cargo build --release")[:-1]
        script = textwrap.dedent(step.split("        run: |\n")[-1]) + "cargo build --release"
        shutil.copytree(SCRIPT.parent, self.directory / "scripts/ci", ignore=shutil.ignore_patterns("test_*", "__pycache__"))
        built = self.directory / "built"
        self.tool("cargo", f'echo "$*" >> "{built}"')
        for system, compiler in COMPILERS.items():
            for toolchain, code in ((None, 0), ("stable-" + compiler.split()[-1], 1)):
                self.rustc(compiler, toolchain)
                built.unlink(missing_ok=True)
                step = subprocess.run(["bash", "-c", script], cwd=self.directory, capture_output=True, text=True,
                                      env={**self.env, "RUNNER_OS": system, "TARGET": "any"})
                self.assertEqual((step.returncode, built.exists()), (code, code == 0), step.stderr)

    def test_another_target_comes_with_the_toolchain(self):
        toolchain, target = "toolchain install --no-self-update", "target add x86_64-apple-darwin"
        asked = self.directory / "asked"
        self.env["RUNNER_OS"] = "macOS"
        self.rustc(COMPILERS["macOS"])
        for wanted, broken, expected, code in (("aarch64-apple-darwin", "none", [toolchain], 0),
                                               ("x86_64-apple-darwin", "none", [toolchain, target], 0),
                                               ("x86_64-apple-darwin", toolchain, [toolchain] * 2, 1),
                                               ("x86_64-apple-darwin", target, [toolchain, *[target] * 2], 1)):
            with self.subTest(wanted, broken=broken):
                self.env["TARGET"] = wanted
                asked.write_text("")
                self.ready.unlink(missing_ok=True)
                # Nothing else may start before the last of them is done.
                self.tool("rustup", f"""[ -e "{self.ready}" ] && echo 'too late' >> "{asked}"
                    echo "$*" >> "{asked}"
                    [ "$*" != '{broken}' ]""")
                self.assertEqual(self.result("--install")[2], code)
                self.assertEqual(asked.read_text().splitlines(), expected)
                self.assertTrue(self.ready.exists())

    def test_only_the_first_try_of_a_command_has_the_short_time_limit(self):
        commands = ["toolchain install --no-self-update", "target add x86_64-apple-darwin"]
        tries = self.directory / "tries"
        self.env |= {"RUNNER_OS": "macOS", "TARGET": "x86_64-apple-darwin", "CARGO_HOME": "kept"}
        self.rustc(COMPILERS["macOS"])
        # The second try gets whatever the job itself has set.
        for own in ("none", "37"):
            if own != "none":
                self.env["RUSTUP_DOWNLOAD_TIMEOUT"] = own
            for broken in range(3):
                with self.subTest(own=own, broken=broken):
                    tries.write_text("")
                    self.tool("rustup", f"""echo "${{RUSTUP_DOWNLOAD_TIMEOUT:-none}} $TARGET $CARGO_HOME $*" >> "{tries}"
                        [ $(grep -c -- "$*" "{tries}") -gt {broken} ]""")
                    self.assertEqual(self.result("--install")[2], broken == 2)
                    self.assertEqual(tries.read_text().splitlines(), [
                        f"{limit} x86_64-apple-darwin kept {command}"
                        for command in commands[:1 if broken == 2 else 2]
                        for limit in ["10", own][:broken + 1]
                    ])

    def test_any_other_command_waits_for_the_installation_and_keeps_its_result(self):
        self.env["RUNNER_OS"] = "macOS"
        self.tool("cargo", 'echo "real $*"; exit 3')
        saving = ["cargo", "metadata", "--all-features", "--format-version", "1"]
        step = self.start(*saving)
        time.sleep(0.5)
        self.assertIsNone(step.poll())
        self.ready.touch()
        self.assertEqual((*step.communicate(timeout=60), step.returncode), (f"real {' '.join(saving[1:])}\n", "", 3))

    @unittest.skipUnless(os.environ.get("CI"), "runs the pinned rust-cache from GitHub, which belongs on a runner")
    def test_the_pinned_rust_cache_asks_nothing_else_and_its_key_follows_the_inputs(self):
        [revision] = {pin for name in ("ci.yml", "binaries.yml")
                      for pin in re.findall(r"Swatinem/rust-cache@(\w+)", (WORKFLOWS / name).read_text(encoding="utf-8"))}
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
        guard = self.directory / "guard.cjs"
        guard.write_text(GUARD.replace("PORT", str(server.server_port)), encoding="utf-8")
        # The action sees no token, no real service and no program of the job, only what is here.
        clean = {
            **{f"INPUT_{name.upper()}": value
               for name, value in re.findall(r'^  ([\w-]+):\n(?:    .*\n)*?    default: "(.*)"$', description, re.M)},
            "INPUT_SHARED-KEY": "test", "INPUT_CMD-FORMAT": "ask {0}", "RUNNER_OS": "Windows",
            "ACTIONS_CACHE_URL": f"http://127.0.0.1:{server.server_port}/", "NODE_OPTIONS": f"--require={guard}",
            **{name: str(self.directory) for name in ("PATH", "HOME", "RUNNER_TEMP")},
            **{name: os.devnull for name in ("GITHUB_ENV", "GITHUB_OUTPUT", "GITHUB_STATE")},
        }
        command = [shutil.which("node"), action / re.search(r'main: "(.*)"', description)[1]]

        def restore(**env):
            return subprocess.run(command, cwd=self.directory, env={**clean, **env}, capture_output=True, text=True, timeout=60)

        def key(pin="1.100.1", manifest=lambda text: text, lock=lambda text: text, **env):
            self.pin(pin)
            for name, change in (("Cargo.toml", manifest), ("Cargo.lock", lock)):
                Path(self.directory, name).write_text(change(Path(name).read_text(encoding="utf-8")), encoding="utf-8")
            asked.write_text("")
            server.requests = []
            step = restore(**env)
            self.assertEqual(step.returncode, 0, step.stderr)
            self.assertEqual(asked.read_text().splitlines(), [
                "rustc -vV",
                "rustup toolchain list --quiet",
                "cargo metadata --all-features --format-version 1 --no-deps",
            ], step.stdout)
            self.assertEqual(len(server.requests), 1, step.stdout)
            return server.requests[0]

        before = key()
        self.assertEqual(key(manifest=lambda text: re.sub('(?m)^version = ".*"', 'version = "99.0.0"', text, count=1)), before)
        changed = [key(pin="1.101.0"), key(manifest=lambda text: text + '[target.new.dependencies]\nnew = "1"\n'),
                   key(lock=lambda text: text.replace('checksum = "', 'checksum = "0', 1)), key(RUSTFLAGS="-Copt-level=1"),
                   key(RUNNER_OS="macOS")]
        self.assertEqual(len({before, *changed}), 6)
        self.assertIn("rust-cache connects to elsewhere.invalid", restore(ACTIONS_CACHE_URL="http://elsewhere.invalid/").stderr)

    def test_the_only_manifest_is_part_of_the_key(self):
        manifest = Path("Cargo.toml")
        self.assertNotIn("workspace", tomllib.loads(manifest.read_text(encoding="utf-8")))
        shutil.copy(manifest, self.directory)
        self.env["RUNNER_OS"] = "macOS"
        answer, _, _ = self.result("cargo", "metadata", "--all-features", "--format-version", "1", "--no-deps")
        [package] = json.loads(answer)["packages"]
        self.assertTrue(Path(self.directory, "Cargo.toml").samefile(package["manifest_path"]))


if __name__ == "__main__":
    unittest.main()
