"""Offline Windows shard contracts. Run from the repository root with Python 3.13."""

import ast
import base64
import contextlib
import json
import math
import os
import re
import runpy
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest.mock import patch

from windows_inventory import inventory, rust_tests

HERE = Path(__file__).resolve().parent
RUNNER = runpy.run_path(str(HERE / "windows-run.py"))
WORKFLOWS = HERE.parents[1] / ".github/workflows"


def workflow_step(name, commands="", workflow="ci.yml", **env):
    """Run the shell code of a CI step in the current directory, after stand-ins for its commands."""
    _, step = (WORKFLOWS / workflow).read_text(encoding="utf-8").split(f"name: {name}\n")
    script = textwrap.dedent(re.search(r"\n +run: \|\n((?: {10}.*\n)+)", step)[1])
    return subprocess.run(["bash", "-eo", "pipefail", "-c", f"{commands}\n{script}"],
                          env={**os.environ, **env}, capture_output=True, text=True)


def unpack_archive(digest):
    return workflow_step("Verify the archive before unpacking it", CI_DIGEST=digest)


class WindowsTests(unittest.TestCase):
    def test_planner_covers_every_declared_method_and_rust_test(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "output"
            subprocess.run(
                [sys.executable, HERE / "windows-plan.py"],
                env={**os.environ, "GITHUB_OUTPUT": str(output)}, check=True,
            )
            plan = dict(line.split("=", 1) for line in output.read_text(encoding="utf-8").splitlines())
        cases, timings = json.loads(plan["tests"]), json.loads(plan["timings"])
        self.assertCountEqual(cases, inventory().keys())
        self.assertCountEqual(cases, timings.keys())
        self.assertTrue(all(math.isfinite(seconds) and seconds > 0 for seconds in timings.values()))
        # A name without a test means that a case got lost or has another name now.
        planner = runpy.run_path(str(HERE / "windows-plan.py"))
        self.assertEqual(planner["SECONDS"].keys() - timings.keys(), set())

        # Check declarations independently of discovery on the planner's OS.
        declared = []
        for source in Path("tests").glob("*.py"):
            tree = ast.parse(source.read_text(encoding="utf-8"))
            for suite in (node for node in ast.walk(tree) if isinstance(node, ast.ClassDef)):
                for method in ast.walk(suite):
                    if isinstance(method, ast.FunctionDef) and method.name.startswith("test"):
                        declared.append(f"{source.stem}.{suite.name}.{method.name}")
        self.assertCountEqual(declared, [case for case in cases if "::" not in case])
        for target in ("deletion", "windows"):
            selected = [case for case in cases if case.startswith(target + "::")]
            source = Path(f"tests/{target}.rs").read_text(encoding="utf-8")
            self.assertEqual(len(selected), source.count("#[test]"))
            self.assertGreater(len(selected), 1)

    def test_malformed_missing_duplicate_and_unknown_ids_fail(self):
        tests = inventory()
        valid = next(iter(tests))
        for raw in (None, "", "{", "null", "true", "{}", "[]", '[""]', "[{}]", "[1]",
                    json.dumps(valid), json.dumps([valid, valid]), json.dumps([valid, valid[:-1]])):
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                RUNNER["selection"](raw, tests)

    def test_missing_and_duplicate_python_suites_fail_discovery(self):
        discovered = unittest.TestLoader().discover("tests", pattern="*.py")
        suites = [suite for suite in discovered if suite.countTestCases()]
        for invalid in ([], suites[:-1], suites * 2):
            with patch.object(unittest.TestLoader, "discover", return_value=invalid):
                with self.assertRaises(ValueError):
                    inventory()

    def test_rust_discovery_includes_new_tests_and_rejects_ambiguous_source(self):
        test = "#[test]\nfn added() {}\n"
        with patch.object(Path, "read_text", return_value=test):
            self.assertEqual(rust_tests("deletion")[1], ["added"])
        for source in ("", test * 2, test + "#[test]\n#[ignore]\nfn hidden() {}"):
            with patch.object(Path, "read_text", return_value=source), self.assertRaises(ValueError):
                rust_tests("deletion")

    @staticmethod
    def artifact(name, executable):
        return json.dumps({"reason": "compiler-artifact", "target": {"kind": ["test"], "name": name},
                           "executable": executable})

    def test_only_exact_selected_names_run_and_failure_propagates(self):
        tests = inventory()
        wrapper = ("collection", "collection_workflows")
        cases = [case for case in tests if tests[case] == wrapper][:2]
        deletion = next(case for case in tests if case.startswith("deletion::"))
        windows = next(case for case in tests if case.startswith("windows::"))
        selected = RUNNER["selection"](json.dumps([*cases, deletion, windows]), tests)
        targets = ["collection", "deletion", "windows"]

        def invoke(args, **kwargs):
            if args[0] == "cargo":
                artifacts = [self.artifact(name, name + ".exe") for name in targets]
                artifacts.append(json.dumps({"reason": "build-finished", "success": True}))
                return subprocess.CompletedProcess(args, 0, stdout="\n".join(artifacts))
            if args[1] == "--list":
                names = {name for target, name in tests.values() if args[0] == target + ".exe"}
                listing = "".join(f"{name}: test\n" for name in sorted(names))
                return subprocess.CompletedProcess(args, 0, stdout=listing)
            return subprocess.CompletedProcess(args, 101 if args[0] == "deletion.exe" else 0)

        with patch("subprocess.run", side_effect=invoke) as cargo:
            binaries = RUNNER["build"](targets)
            self.assertEqual(RUNNER["run"](tests, selected, binaries), 101)
        build, *calls = cargo.call_args_list
        self.assertEqual(build.args[0], ["cargo", "test", "--locked", "--no-run",
                         "--message-format=json-render-diagnostics", "--test", "collection",
                         "--test", "deletion", "--test", "windows"])
        self.assertTrue(build.kwargs["capture_output"])
        self.assertCountEqual([c.args[0] for c in calls[:3]],
                              [[t + ".exe", "--list", "--format", "terse"] for t in targets])
        self.assertCountEqual([c.args[0] for c in calls[3:]],
                              [[tests[case][0] + ".exe", "--exact", tests[case][1]]
                               for case in (cases[0], deletion, windows)])
        execute = next(c for c in calls[3:] if c.args[0][0] == "collection.exe")
        self.assertEqual(execute.kwargs["env"]["FORGEMAP_WINDOWS_CASES"].splitlines(), cases)

    def test_missing_extra_and_duplicate_executables_fail_before_listing(self):
        artifact = self.artifact("deletion", "deletion.exe")
        for output in ("", "bad JSON", self.artifact("deletion", None), artifact + "\n" + artifact,
                       artifact + "\n" + self.artifact("other", "other.exe")):
            with self.subTest(output=output), patch("subprocess.run") as cargo:
                cargo.return_value = subprocess.CompletedProcess([], 0, stdout=output)
                with self.assertRaises(ValueError):
                    RUNNER["build"](["deletion"])
                cargo.assert_called_once()

    def test_compiler_failure_stops_the_build(self):
        with patch("subprocess.run", return_value=subprocess.CompletedProcess([], 101, stdout="")):
            with self.assertRaises(subprocess.CalledProcessError):
                RUNNER["build"](["deletion"])

    @contextlib.contextmanager
    def prepared(self):
        """Build the archive with stand-ins for the compilers in a temporary workspace."""
        targets = ("collection", "deletion", "windows")
        with (tempfile.TemporaryDirectory() as td, contextlib.chdir(td),
              patch.dict(os.environ, GITHUB_REPOSITORY="a/b", GITHUB_RUN_ID="42", GITHUB_SHA="a" * 40,
                         GITHUB_OUTPUT="out"), patch("subprocess.check_output",
                         return_value="Git/mingw64/libexec/git-core") as git):
            shell = Path("Git/usr/bin/sh.exe")
            shell.parent.mkdir(parents=True)
            shell.touch()
            debug = Path("target/debug")
            debug.mkdir(parents=True)
            # A previous cache generation also stored the transfer directory.
            cached = Path("target/windows-fixtures")
            cached.mkdir()
            (cached / "forgemap.exe").write_text("stale")
            (debug / "forgemap.exe").write_text("cli")
            for name in targets:
                (debug / name).write_text(name)
            for source in ("scripts/ci/windows-run.py", "scripts/ci/windows_inventory.py", "tests/shim/mod.rs"):
                Path(source).parent.mkdir(parents=True, exist_ok=True)
                Path(source).write_text(source)

            def compile_target(args, **kwargs):
                if args[0] == "cargo":
                    messages = [self.artifact(name, str(debug / name)) for name in targets]
                    return subprocess.CompletedProcess(args, 0, stdout="\n".join(messages))
                self.assertEqual(args[0], "rustc")
                self.assertEqual(Path(kwargs["env"]["FIXTURE_SH"]), shell)
                self.assertTrue(kwargs["check"])
                exe = Path(args[args.index("-o") + 1])
                exe.write_text("shim")
                exe.with_suffix(".pdb").write_text("debug symbols")

            with patch("subprocess.run", side_effect=compile_target):
                RUNNER["prepare"]()
            self.assertEqual((cached / "forgemap.exe").read_text(), "stale")
            key, digest = Path("out").read_text().strip().split("=")
            self.assertEqual(key, "digest")
            # A group starts with the archive in an empty workspace.
            archive = RUNNER["ARCHIVE"].read_bytes()
            for path in ("dist", "target", "scripts", "tests"):
                shutil.rmtree(path)
            RUNNER["ARCHIVE"].parent.mkdir()
            RUNNER["ARCHIVE"].write_bytes(archive)
            yield digest, git

    def test_a_group_unpacks_everything_it_runs_from_the_archive_of_its_build(self):
        with self.prepared() as (digest, _):
            step = unpack_archive(digest)
            self.assertEqual(step.returncode, 0, step.stderr)
            for source in ("scripts/ci/windows-run.py", "scripts/ci/windows_inventory.py", "tests/shim/mod.rs"):
                self.assertEqual(Path(source).read_text(), source)
            binaries = RUNNER["unpack"]()
            self.assertEqual(Path("target/debug/forgemap.exe").read_text(), "cli")
            self.assertEqual((RUNNER["BUNDLE"] / "launcher.exe").read_text(), "shim")
            self.assertEqual({t: Path(b).read_text() for t, b in binaries.items()},
                             {t: t for t in ("collection", "deletion", "windows")})
            self.assertFalse(list(RUNNER["BUNDLE"].glob("*.pdb")))

    def test_a_wrong_digest_or_a_damaged_archive_stops_before_anything_is_unpacked(self):
        with self.prepared() as (digest, _):
            archive = RUNNER["ARCHIVE"].read_bytes()
            damaged = bytearray(archive)
            damaged[len(archive) // 2] ^= 1
            for expected, content in (("", archive), ("0" * 64, archive), (digest[:-1], archive),
                                      (digest, bytes(damaged)), (digest, archive[:-512]), (digest, None)):
                RUNNER["ARCHIVE"].unlink(missing_ok=True)
                if content is not None:
                    RUNNER["ARCHIVE"].write_bytes(content)
                self.assertNotEqual(unpack_archive(expected).returncode, 0)
                self.assertFalse(any(Path(p).exists() for p in ("scripts", "tests", "dist/windows-fixtures")))

    def test_a_group_requires_the_run_revision_workspace_and_git_of_the_build(self):
        with self.prepared() as (digest, git):
            self.assertEqual(unpack_archive(digest).returncode, 0)
            for key in ("GITHUB_RUN_ID", "GITHUB_SHA", "GITHUB_REPOSITORY"):
                with patch.dict(os.environ, {key: "changed"}), self.assertRaises(ValueError):
                    RUNNER["unpack"]()
            with patch.object(Path, "cwd", return_value=Path("elsewhere")), self.assertRaises(ValueError):
                RUNNER["unpack"]()
            git.return_value = "C:/Other/bin"
            with self.assertRaises(ValueError):
                RUNNER["unpack"]()
            self.assertFalse(Path("target/debug/forgemap.exe").exists())
            git.return_value = "Git/mingw64/libexec/git-core"
            self.assertCountEqual(RUNNER["unpack"](), ["collection", "deletion", "windows"])

    def test_the_checkout_holds_the_tested_revision_and_its_parent_but_no_token(self):
        with tempfile.TemporaryDirectory() as td, contextlib.chdir(td), patch.dict(
                os.environ, {"PATH": os.environ["PATH"], "HOME": td, "GIT_CONFIG_NOSYSTEM": "1"}, clear=True):
            def git(*args, cwd="server/a/b"):
                return subprocess.check_output(["git", *args], cwd=cwd, text=True).strip()

            # The only hook in this home keeps what a checkout passes on to filters and hooks.
            Path(".gitconfig").write_text(f"[user]\nname = ci\nemail = ci@localhost\n[core]\nhooksPath = {td}/hooks\n")
            Path("hooks").mkdir()
            Path("hooks/post-checkout").write_text("#!/bin/sh\nenv > .git/environment\n")
            Path("hooks/post-checkout").chmod(0o755)
            Path("server/a/b").mkdir(parents=True)
            git("init", "-q")
            git("config", "uploadpack.allowAnySHA1InWant", "true")
            revisions = []
            for number in range(4):
                Path("server/a/b/file").write_text(str(number))
                git("add", "file")
                git("commit", "-qm", "ci")
                revisions.append(git("rev-parse", "HEAD"))

            def checkout(name, sha, failures=0, step="Check out the revision", workflow="ci.yml"):
                Path(name).mkdir()
                # Count the attempts and let the first ones fail like a network error.
                stub = f"""cd {name}
                    sleep() {{ echo "pause $1"; }}
                    git() {{
                      if [[ $1 == fetch ]]; then
                        echo x >> ../{name}.attempts
                        (( $(wc -l < ../{name}.attempts) > {failures} )) || return 128
                        [[ $(command git config --get-urlmatch http.extraheader "$GITHUB_SERVER_URL/a/b") ]] || return 1
                      fi
                      command git "$@"
                    }}"""
                return workflow_step(step, stub, workflow, TOKEN="secret-token", RUNNER_TEMP="D:\\a\\_temp",
                                     GITHUB_SERVER_URL=f"file://{td}/server", GITHUB_REPOSITORY="a/b",
                                     GITHUB_SHA=sha, GITHUB_ENV=f"{td}/{name}.env")

            # Not the newest commit: a push during the run must not change what is tested.
            # The native build counts all commits for its version. The others need the parent.
            for name, failures, commits, *step in (("first", 0, 2), ("retried", 2, 2), (
                    "native", 1, 3, "Check out the revision on Windows", "binaries.yml")):
                step = checkout(name, revisions[2], failures, *step)
                self.assertEqual(step.returncode, 0, step.stderr)
                self.assertEqual(step.stdout.count("pause"), failures)
                self.assertEqual(git("rev-list", "HEAD", cwd=name).split(), revisions[2::-1][:commits])
                self.assertEqual(Path(name, "file").read_text(), "2")
                self.assertEqual(git("status", "--porcelain", cwd=name), "")
                if commits == 2:
                    self.assertEqual(Path(name + ".env").read_text(), "CARGO_HOME=D:\\a\\_temp\\cargo\n")
                self.assertIn(f"GITHUB_SHA={revisions[2]}\n", Path(name, ".git/environment").read_text())
                secrets = ("secret-token", base64.b64encode(b"x-access-token:secret-token").decode())
                for file in Path(name).rglob("*"):
                    if file.is_file():
                        self.assertFalse(any(secret.encode() in file.read_bytes() for secret in secrets), file)
            for name, sha, failures in (("offline", revisions[2], 3), ("unknown", "0" * 40, 0)):
                step = checkout(name, sha, failures)
                self.assertNotEqual(step.returncode, 0)
                self.assertEqual(Path(name + ".attempts").read_text().count("x"), 3)
                self.assertFalse(Path(name, "file").exists() or Path(name + ".env").exists())

    def test_the_key_of_the_crate_sources_follows_the_crates_and_rust(self):
        lock = Path("Cargo.lock").read_text(encoding="utf-8")
        release = re.sub('(?<=name = "forgemap"\nversion = ").*(?=")', "99.0.0", lock)
        other_crate = lock.replace('checksum = "', 'checksum = "0', 1)
        self.assertEqual(len({lock, release, other_crate}), 3)

        def key(content, rust="1.100.1"):
            with tempfile.TemporaryDirectory() as td, contextlib.chdir(td):
                if content is not None:
                    Path("Cargo.lock").write_text(content, encoding="utf-8")
                Path("rust-toolchain.toml").write_text(rust, encoding="utf-8")
                Path("output").touch()
                step = workflow_step("Name the crate sources", CARGO_HOME=f"{td}/cargo", GITHUB_OUTPUT=f"{td}/output")
                self.assertEqual(step.returncode, 0, step.stderr)
                self.assertTrue(Path("cargo/registry/src").is_dir())
                return Path("output").read_text(encoding="utf-8")

        self.assertRegex(key(lock), r"\Akey=windows-crate-sources-[0-9a-f]{64}\n\Z")
        self.assertEqual(key(release), key(lock))
        self.assertEqual(len({key(lock), key(other_crate), key(lock, "1.101.0")}), 3)
        for content in (None, "", 'version = 4\n\n[[package]]\nname = "forgemap"\n'):
            self.assertEqual(key(content), "", "nothing may be restored or saved without a key")

    def test_a_failed_restore_leaves_only_the_crates_of_the_other_cache(self):
        with tempfile.TemporaryDirectory() as td:
            index = Path(td, "registry/src/index.crates.io-1")
            for file in ("aws-lc-sys-0.1.0/.cargo-ok", "url-2.5.0/.cargo-ok", "windows-sys-0.61.2/src/lib.rs"):
                (index / file).parent.mkdir(parents=True)
                (index / file).touch()
            step = workflow_step("Drop what a failed restore left", CARGO_HOME=td)
            self.assertEqual(step.returncode, 0, step.stderr)
            self.assertEqual({crate.name for crate in index.iterdir()}, {"aws-lc-sys-0.1.0", "windows-sys-0.61.2"})

    def test_only_the_tested_parent_can_supply_a_fallback_key(self):
        base = "a" * 40
        commands = f"""
            git() {{
                case "$*" in
                    'rev-parse --verify HEAD^1') echo {base} ;;
                    'show HEAD^1:Cargo.lock') cat previous ;;
                    *) exit 1 ;;
                esac
            }}
        """
        with tempfile.TemporaryDirectory() as td, contextlib.chdir(td):
            Path("rust-toolchain.toml").write_text("1.100.1")
            Path("previous").write_text('checksum = "before"\n')

            def keys(parent, current):
                Path("Cargo.lock").write_text(f'checksum = "{current}"\n')
                Path("output").write_text("")
                step = workflow_step("Name the crate sources", commands, CARGO_HOME=td,
                                     GITHUB_OUTPUT=f"{td}/output", BASE=parent)
                self.assertEqual(step.returncode, 0, step.stderr)
                return dict(line.split("=", 1) for line in Path("output").read_text().splitlines())

            current = keys("", "after")
            old = keys(base, "before")
            self.assertEqual(current.keys(), {"key"})
            self.assertEqual(old.keys(), {"key"})
            self.assertNotEqual(old, current)
            self.assertEqual(keys("b" * 40, "after"), current)
            self.assertEqual(keys(base, "after"), {**current, "base": old["key"]})
            Path("previous").unlink()
            self.assertEqual(keys(base, "after"), current)

    def test_a_fallback_requires_the_same_crate_version_registry_and_checksum(self):
        def lock(version, checksum, registry):
            return "".join(
                f'[[package]]\nname = "{name}"\nsource = "registry+{source}"\n'
                f'version = "{number}"\nchecksum = "{digest}"\n'
                for name, number, digest, source in (
                    ("same", "1", "abc", crates),
                    ("new", version, "abc", crates),
                    ("changed", "1", checksum, crates),
                    ("moved", "1", "abc", registry),
                )
            )

        crates = "https://github.com/rust-lang/crates.io-index"
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            index = root / "index.crates.io-1"
            for name in ("same-1", "new-1", "changed-1", "moved-1", "stale-1", "keep-sys-1"):
                (index / name).mkdir(parents=True)
                (index / name / ".cargo-ok").touch()
            (root / "other" / "same-1").mkdir(parents=True)
            prune = runpy.run_path(str(HERE / "windows-sources.py"))["prune"]
            prune(root, lock("1", "before", crates), lock("2", "after", "https://other.invalid"))
            self.assertEqual(set(root.glob("*/*")), {index / "same-1", index / "keep-sys-1"})

    def test_zero_matches_new_compiled_tests_and_duplicates_fail_before_execution(self):
        tests = {"deletion::one": ("deletion", "one")}
        for listing in ("", "renamed: test\n", "one: test\nnew: test\n", "one: test\none: test\n"):
            with self.subTest(listing=listing), patch("subprocess.run") as cargo:
                cargo.return_value = subprocess.CompletedProcess([], 0, stdout=listing)
                with self.assertRaises(ValueError):
                    RUNNER["run"](tests, list(tests), {"deletion": "test.exe"})
                cargo.assert_called_once()


if __name__ == "__main__":
    unittest.main()
