"""An unclear change must select every job, and no job may read a file its rule leaves out."""

import json
import os
import posixpath
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import plan

EDIT = ":100644 100644 1 2 M"


def git(*args, cwd="."):
    identity = ["-c", "user.name=ci", "-c", "user.email=ci@example.com", "-c", "commit.gpgsign=false"]
    return subprocess.run(["git", *identity, *args], cwd=cwd, check=True, capture_output=True, text=True).stdout


def readers(path):
    try:
        return plan.select([(EDIT, path)])
    except ValueError:
        return plan.JOBS


class Rules(unittest.TestCase):
    def test_each_kind_of_change_selects_its_readers(self):
        rust = "rust cargo windows-build windows windows-extra coverage coverage-report"
        for paths, expected in {
            "README.md AGENTS.md": "",
            "docs/index.md docs/_assets/logo.png": "site",
            "apps/www/wrangler.jsonc forgemap.schema.json": "site",
            "tests/t3.py": "rust windows-build windows coverage coverage-report",
            "tests/deletion.rs": rust,
            "skills/forgemap/SKILL.md": rust,
            "src/shell/fcd.bash": rust + " binaries",
            "tests/shim/program.rs": rust + " binaries",
            "Cargo.lock docs/index.md": rust + " binaries site",
            "package.json pnpm-lock.yaml": "coverage coverage-report site",
            "scripts/release/assets.py .github/workflows/release.yml": "delivery",
            ".github/workflows/binaries.yml": "binaries",
        }.items():
            with self.subTest(paths=paths):
                changes = [(EDIT, path) for path in paths.split()]
                self.assertEqual(plan.select(changes), {"node", *expected.split()})

    def test_unknown_paths_and_modes_have_no_answer(self):
        for path in (".github/workflows/ci.yml", "scripts/ci/plan.py", "rust-toolchain.toml", "new.md",
                     "tests/data/new.rs", "tests/data.json", "docs", "src2/main.rs"):
            with self.subTest(path=path), self.assertRaises(ValueError):
                plan.select([(EDIT, "README.md"), (EDIT, path)])
        for entry in (":100644 100755 1 2 M", ":000000 120000 0 2 A", ":000000 160000 0 2 A", ":100644 120000 1 2 T"):
            with self.subTest(entry=entry), self.assertRaises(ValueError):
                plan.select([(entry, "docs/index.md")])
        with self.assertRaises(ValueError):
            plan.select([])

    def test_rules_name_tracked_files_and_complete_job_chains(self):
        tracked = git("ls-files").splitlines()
        for pattern, jobs in plan.RULES.items():
            with self.subTest(pattern=pattern):
                self.assertTrue(any(plan.matches(pattern, path) for path in tracked))
                self.assertLessEqual(jobs, plan.JOBS)
                for job, needed in (("windows", "windows-build"), ("coverage-report", "coverage")):
                    self.assertTrue(job not in jobs or needed in jobs)

    def test_sources_only_embed_files_with_the_same_readers(self):
        found = set()
        for sources, folder, name in (
            ("*.rs", None, r'(?:include_(?:str|bytes)!\(\s*|#\[path = )"([^"]+)"'),
            ("*.rs", "", r'CARGO_MANIFEST_DIR"\)[^"]*"/?([^"]+)"'),
            ("apps/www/*.ts", None, r"""["'](\.\.?/[^"']+)["']"""),
        ):
            for source in git("ls-files", sources).splitlines():
                root = posixpath.dirname(source) if folder is None else folder
                for embedded in re.findall(name, Path(source).read_text(encoding="utf-8")):
                    target = posixpath.normpath(posixpath.join(root, embedded))
                    found.add(target)
                    with self.subTest(source=source, target=target):
                        self.assertLessEqual(readers(source), readers(target))
        # Notice when the expressions above stop finding the known references.
        self.assertLessEqual({"minisign.pub", "skills/forgemap/SKILL.md", "skills/update-forgemap/upgrades",
                              "tests/shim/program.rs", "forgemap.schema.json", "package.json"}, found)

    def test_a_job_runs_when_a_file_named_in_its_definition_changes(self):
        workflow = Path(".github/workflows/ci.yml").read_text(encoding="utf-8").partition("\njobs:\n")[2]
        blocks = re.split(r"^  ([\w-]+):\n", workflow, flags=re.MULTILINE)
        definitions = dict(zip(blocks[1::2], blocks[2::2]))
        self.assertLessEqual(plan.JOBS, definitions.keys())
        for job in plan.JOBS:
            text = definitions[job]
            for called in re.findall(r"uses: \./(\S+)", text):
                text += Path(called).read_text(encoding="utf-8")
            for path in {posixpath.normpath(word) for word in re.findall(r"[\w./-]+/[\w./-]+", text)}:
                if os.path.exists(path):
                    with self.subTest(job=job, path=path):
                        self.assertIn(job, readers(path + "/" if os.path.isdir(path) else path))


class Checkouts(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.repo = Path(directory.name) / "repo"
        self.repo.mkdir()
        git("init", "-q", "-b", "dev", cwd=self.repo)
        self.base = self.commit("docs/index.md", "one")
        git("checkout", "-q", "-b", "topic", cwd=self.repo)
        self.head = self.commit("docs/index.md", "two")
        self.merge = self.merge_topic()

    def commit(self, path, text):
        (self.repo / path).parent.mkdir(parents=True, exist_ok=True)
        (self.repo / path).write_text(text)
        git("add", "--all", cwd=self.repo)
        git("commit", "-q", "-m", "change", cwd=self.repo)
        return git("rev-parse", "HEAD", cwd=self.repo).strip()

    def merge_topic(self):
        git("checkout", "-q", "--detach", self.base, cwd=self.repo)
        git("merge", "-q", "--no-ff", "-m", "merge", "topic", cwd=self.repo)
        return git("rev-parse", "HEAD", cwd=self.repo).strip()

    def plan(self, cwd=None, name="pull_request", **event):
        payload, output = self.repo.parent / "event.json", self.repo.parent / "output"
        refs = {"base": self.base, "head": self.head, **event}
        payload.write_text(json.dumps({"pull_request": {key: {"sha": sha} for key, sha in refs.items()}}))
        output.write_text("")
        run = subprocess.run(
            [sys.executable, Path(plan.__file__).resolve()], cwd=cwd or self.repo, check=True, capture_output=True,
            env={**os.environ, "GITHUB_EVENT_NAME": name, "GITHUB_EVENT_PATH": str(payload),
                 "GITHUB_SHA": self.merge, "GITHUB_OUTPUT": str(output)}, text=True)
        key, _, jobs = output.read_text().strip().partition("=")
        self.assertEqual(key, "jobs")
        jobs = json.loads(jobs)
        self.assertEqual(jobs.keys(), plan.JOBS)
        selected = {job for job, needed in jobs.items() if needed}
        self.assertEqual(selected == plan.JOBS, "::notice::Running every job." in run.stdout)
        return selected

    def test_the_merge_of_the_event_is_compared_with_its_base(self):
        self.assertEqual(self.plan(), {"node", "site"})

    def test_a_push_warms_every_shared_cache(self):
        self.assertEqual(self.plan(name="push"), plan.JOBS - plan.PULL_REQUEST_ONLY)

    def test_a_stale_event_runs_everything(self):
        self.assertEqual(self.plan(base=self.head), plan.JOBS)
        self.assertEqual(self.plan(head=self.base), plan.JOBS)
        git("checkout", "-q", "topic", cwd=self.repo)
        self.assertEqual(self.plan(), plan.JOBS)

    def test_a_checkout_without_the_parents_runs_everything(self):
        clone = self.repo.parent / "shallow"
        git("branch", "merged", self.merge, cwd=self.repo)
        git("clone", "-q", "--depth", "1", "--branch", "merged", self.repo.as_uri(), str(clone))
        self.assertEqual(self.plan(cwd=clone), plan.JOBS)

    def test_a_rename_counts_for_both_paths(self):
        git("checkout", "-q", "-B", "topic", self.base, cwd=self.repo)
        (self.repo / "src").mkdir()
        (self.repo / "docs/index.md").rename(self.repo / "src/index.md")
        self.head = self.commit("README.md", "three")
        self.merge = self.merge_topic()
        self.assertEqual(self.plan(), {"node", "site"} | plan.PROGRAM)
