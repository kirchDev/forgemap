"""Offline Windows shard contracts. Run from the repository root with Python 3.13."""

import ast
import contextlib
import json
import math
import os
import runpy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from windows_inventory import inventory, rust_tests

HERE = Path(__file__).resolve().parent
RUNNER = runpy.run_path(str(HERE / "windows-run.py"))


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

    def test_prepare_produces_the_only_bundle_accepted_by_the_shards(self):
        with (tempfile.TemporaryDirectory() as td, contextlib.chdir(td),
              patch.dict(os.environ, GITHUB_REPOSITORY="a/b", GITHUB_RUN_ID="42", GITHUB_SHA="a" * 40,
                         GITHUB_OUTPUT="out"), patch("subprocess.check_output",
                         return_value="Git/mingw64/libexec/git-core")):
            targets = ("collection", "deletion", "windows")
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
            (debug / "forgemap.exe").unlink()
            key, digest = Path("out").read_text().strip().split("=")
            self.assertEqual(key, "digest")
            binaries = RUNNER["unpack"](digest)
            self.assertEqual((debug / "forgemap.exe").read_text(), "cli")
            self.assertEqual((RUNNER["BUNDLE"] / "launcher.exe").read_text(), "shim")
            self.assertEqual([Path(binaries[t]).read_text() for t in targets], list(targets))

    def test_bundle_requires_the_same_run_revision_workspace_git_and_every_file(self):
        with (tempfile.TemporaryDirectory() as td, contextlib.chdir(td),
              patch.dict(os.environ, GITHUB_REPOSITORY="a/b", GITHUB_RUN_ID="42", GITHUB_SHA="a" * 40),
              patch("subprocess.check_output", return_value="C:/Git/bin") as git):
            bundle = RUNNER["BUNDLE"]
            bundle.mkdir(parents=True)
            for name in ("collection", "deletion", "windows", "launcher", "forgemap"):
                (bundle / f"{name}.exe").write_text(name)
            digest = RUNNER["bundle_digest"]()
            for key in ("GITHUB_RUN_ID", "GITHUB_SHA", "GITHUB_REPOSITORY"):
                with patch.dict(os.environ, {key: "changed"}), self.assertRaises(ValueError):
                    RUNNER["unpack"](digest)
            with patch.object(Path, "cwd", return_value=Path("elsewhere")), self.assertRaises(ValueError):
                RUNNER["unpack"](digest)
            git.return_value = "C:/Other/bin"
            with self.assertRaises(ValueError):
                RUNNER["unpack"](digest)
            git.return_value = "C:/Git/bin"
            for invalid in ("", None, "unknown"):
                with self.assertRaises(ValueError):
                    RUNNER["unpack"](invalid)
            self.assertFalse(Path("target/debug/forgemap.exe").exists())
            binaries = RUNNER["unpack"](digest)
            self.assertCountEqual(binaries, ["collection", "deletion", "windows"])
            self.assertEqual(Path("target/debug/forgemap.exe").read_text(), "forgemap")
            extra = bundle / "extra"
            extra.touch()
            with self.assertRaises(ValueError):
                RUNNER["unpack"](digest)
            extra.unlink()
            file = bundle / "windows.exe"
            file.write_text("changed")
            with self.assertRaises(ValueError):
                RUNNER["unpack"](digest)
            file.unlink()
            with self.assertRaises(ValueError):
                RUNNER["unpack"](digest)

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
