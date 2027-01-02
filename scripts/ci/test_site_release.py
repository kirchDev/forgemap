"""A release publishes the site it has built early only while main and every tag stay the same."""

import contextlib
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from test_site import applies, evaluate
from test_site_push import IDENTITY, ROOT, git, push, release, step

RELEASE, SITE = ((ROOT / ".github/workflows" / name).read_text(encoding="utf-8") for name in ("release.yml", "site.yml"))
SELECT, CHECK, DOWNLOAD, REPEAT = ("Select this build", "Check that the generated site is still current",
                                   "Check the downloaded site", "Check that nothing has changed since that build")
# A repetition starts with one of these jobs of a release and runs those after it.
JOBS = "site-build", "site", "publish"


def rename(old, new):
    git("tag", new, old)
    git("tag", "--delete", old)


# All that can happen on GitHub before the release is public.
CHANGES = {
    "a new commit on main": lambda: push({"docs/index.md": "New\n"}),
    "a new tag": lambda: git("tag", "v0.28.2"),
    "a moved tag": lambda: git("tag", "--force", "v0.28.0", "v0.28.1"),
    "a new tag object for the same commit": lambda: git("tag", "--force", "-m", "New", "v0.28.1", "v0.28.1"),
    "a renamed tag": lambda: rename("v0.28.1", "v0.28.2"),
    "a deleted tag": lambda: git("tag", "--delete", "v0.28.0"),
}


class EarlyBuild(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.enterContext(contextlib.chdir(directory.name))
        self.enterContext(patch.dict(os.environ, IDENTITY, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull))
        Path("github").mkdir()
        with contextlib.chdir("github"):
            git("init", "--quiet", "--initial-branch=main")
            for version in "0.28.0", "0.28.1":
                self.main = push(release(version))
                git("tag", f"v{version}")
        self.offline = {"GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "url./nowhere/.insteadOf",
                        "GIT_CONFIG_VALUE_0": os.getcwd()}
        self.archives = {}

    def each_change(self):
        """Offer every change and undo it afterwards."""
        shutil.copytree("github", "unchanged")
        for name, change in CHANGES.items():
            yield name, change
            shutil.rmtree("github")
            shutil.copytree("unchanged", "github")

    def on_a_runner(self, name, shows=("v0.28.1", "v0.28.0"), meanwhile=None, **environment):
        """Run a step in a new checkout. Something may change on GitHub after that."""
        shutil.rmtree("runner", ignore_errors=True)
        # Only the job that builds has the tags and a branch.
        git("clone", "--quiet", *(("--no-tags",) if name == REPEAT else ()), "github", "runner")
        with contextlib.chdir("runner"):
            commit = git("rev-parse", "HEAD").strip()
            if name == REPEAT:
                git("checkout", "--quiet", "--detach")
                git("branch", "--quiet", "--delete", "--force", "main")
            Path("scripts").symlink_to(ROOT / "scripts")
            public = Path("apps/www/.output/public")
            public.mkdir(parents=True)
            if name == DOWNLOAD:
                (public / "site.tar.zst").write_bytes(self.archives[environment["ARTIFACT"]])
            else:
                (public / "_redirects").write_text(
                    "".join(f"/{tag} / 301\n/{tag}/* /:splat 301\n" for tag in shows), encoding="utf-8")
        if meanwhile:
            with contextlib.chdir("github"):
                meanwhile()
        with contextlib.chdir("runner"):
            return step(name, COMMIT=commit, **environment)

    def pack(self, site):
        artifact = step("Pack the checked site", SITE_NAME=site)["artifact"]
        self.archives[artifact] = Path("site.tar.zst").read_bytes()
        return artifact

    def early_build(self, **options):
        """The artifact that the early build leaves for the release."""
        site = self.on_a_runner(CHECK, TAG="v0.28.1", **options).get("artifact", "")
        with contextlib.chdir("runner"):
            return self.pack(site) if site else ""

    def attempt(self, number, earlier=None, job="site-build", early="success", **options):
        """Run a release from this job on. GitHub keeps the rest and all artifacts of the earlier attempt."""
        run = {"artifacts": [], **(earlier or {}), "github.run_attempt": number}

        def upload(outputs):
            self.assertNotIn(outputs["artifact"], run["artifacts"], "A download could get either artifact of this name")
            run["artifacts"] = [*run["artifacts"], outputs["artifact"]]
            return outputs

        if job == "site-build":
            artifact = upload({"artifact": self.early_build(GITHUB_RUN_ATTEMPT=str(number))})["artifact"]
            run["inputs.artifact"] = artifact if early == "success" else ""
        if job != "publish":
            source = self.on_a_runner(SELECT, ARTIFACT=run["inputs.artifact"], REFRESH="true", **options)
            built, bundle = {}, {}
            if commit := source.get("commit"):
                with contextlib.chdir("runner"):
                    built = step(CHECK, COMMIT=commit, REFRESH="true", GITHUB_RUN_ATTEMPT=str(number))
                    bundle = upload({"artifact": self.pack(built["artifact"])})
            steps = {f"steps.{name}.outputs.{key}": value
                     for name, outputs in (("source", source), ("publish", built), ("bundle", bundle))
                     for key, value in outputs.items()}
            for name in "commit", "artifact", "attempt":
                output = re.search(rf"^      {name}: \$\{{\{{ (.+) \}}\}}$", SITE, re.MULTILINE)[1]
                run[f"needs.build.outputs.{name}"] = evaluate(output, run | steps)
        publish = SITE.partition("\n  publish:\n")[2]
        self.assertTrue(applies(publish, run | {"github.event_name": "push", "github.ref": "refs/heads/main"}))
        self.assertIn(run["needs.build.outputs.artifact"], run["artifacts"])
        self.on_a_runner(DOWNLOAD, ARTIFACT=run["needs.build.outputs.artifact"])
        if applies(publish.partition(f"- name: {REPEAT}\n")[2], run):
            self.on_a_runner(REPEAT, ARTIFACT=run["needs.build.outputs.artifact"])
        return run

    def test_an_unchanged_release_publishes_the_prepared_site(self):
        artifact = self.early_build()
        self.assertRegex(artifact, r"^site-[0-9a-f]{40}-early-1-[0-9a-f]{64}-[0-9a-f]{40}$")
        self.assertEqual(self.on_a_runner(SELECT, ARTIFACT=artifact, REFRESH="true"), {"prepared": self.main})

    def test_any_change_builds_the_site_again(self):
        artifact = self.early_build()
        for name, change in self.each_change():
            with self.subTest(name):
                again = self.on_a_runner(SELECT, ARTIFACT=artifact, REFRESH="true", meanwhile=change)
                self.assertEqual(again, {"commit": self.main})
                with contextlib.chdir("github"):
                    newest = git("rev-parse", "main").strip()
                self.assertEqual(self.on_a_runner(SELECT, ARTIFACT=artifact, REFRESH="true"), {"commit": newest})

    def test_any_change_during_the_early_build_leaves_no_artifact(self):
        for name, change in self.each_change():
            with self.subTest(name):
                self.assertEqual(self.early_build(meanwhile=change), "")

    def test_an_early_build_that_does_not_know_the_release_leaves_no_artifact(self):
        for shows in ("v0.28.0",), ("v0.28.10", "v0.28.0"), ("v0.28.1-rc.1",), ("v0x28x1",), ():
            with self.subTest(shows):
                self.assertEqual(self.early_build(shows=shows), "")

    def test_a_failed_early_build_does_not_stop_the_site(self):
        job = RELEASE.partition("\n  site:\n")[2]
        condition, artifact = (re.search(rf"^ +{key}: \$\{{\{{ (.+) \}}\}}$", job, re.MULTILINE)[1]
                               for key in ("if", "artifact"))

        def after(assets, build, cancelled=False):
            # An upload can fail after the artifact has its name.
            return {"needs.assets.result": assets, "needs.site-build.result": build,
                    "needs.site-build.outputs.artifact": "site", "cancelled()": cancelled}

        for build in "success", "failure", "cancelled", "skipped":
            self.assertTrue(evaluate(condition, after("success", build)))
            for assets in "failure", "skipped":
                self.assertFalse(evaluate(condition, after(assets, build)))
            self.assertEqual(evaluate(artifact, after("success", build)), "site" if build == "success" else "")
        self.assertFalse(evaluate(condition, after("success", "success", cancelled=True)))
        self.assertEqual(self.on_a_runner(SELECT, REFRESH="true"), {"commit": self.main})

    def test_an_early_build_starts_at_once_and_never_publishes(self):
        group, limit, refresh = (re.search(rf"^ +{key}\$\{{\{{ (.+) \}}\}}$", SITE, re.MULTILINE)[1]
                                 for key in ("group: site-", "timeout-minutes: ", "REFRESH: "))
        for tag in "", "v0.28.1":
            context = {"github.event_name": "push", "github.ref": "refs/heads/main", "github.run_id": "1",
                       "needs.build.outputs.commit": self.main, "inputs.build-for": tag}
            self.assertEqual(evaluate(refresh, context), tag != "", "No newer push may replace it")
            self.assertEqual(evaluate(group, context), "1" if tag else "production", "It must not hold up the site")
            self.assertEqual(evaluate(limit, context), 10 if tag else 30, "A release waits for it even if it hangs")
            self.assertEqual(applies(SITE.partition("\n  publish:\n")[2], context), not tag)

    def test_a_site_built_again_has_a_name_of_its_own(self):
        """It can show the same state as the early one, and both can belong to the same attempt."""
        self.assertNotIn("overwrite:", SITE)
        for fault, options in {"GitHub does not answer": self.offline,
                               "main changes after the checkout": {"meanwhile": CHANGES["a new commit on main"]},
                               "the early build fails after its upload": {"early": "failure"}}.items():
            with self.subTest(fault):
                first = self.attempt(1, **options)
                self.assertEqual(len(first["artifacts"]), 2)
                for job in "site-build", "site":
                    self.attempt(2, first, job, **options)

    def test_a_repetition_publishes_the_current_site_or_none(self):
        first = self.attempt(1)

        def online(job):
            try:
                # Compare the state, kind and attempt without the archive and file digests.
                return self.attempt(2, first, job)["needs.build.outputs.artifact"].rsplit("-", 2)[0]
            except subprocess.CalledProcessError:
                return ""

        def state():
            return subprocess.check_output(["bash", ROOT / "scripts/ci/site-state.sh", "github"], text=True).strip()

        early = f"site-{state()}-early"
        self.assertEqual([online(job) for job in JOBS], [f"{early}-2", f"{early}-1", f"{early}-1"])
        for name, change in self.each_change():
            with self.subTest(name):
                with contextlib.chdir("github"):
                    change()
                self.assertEqual([online(job) for job in JOBS], [f"site-{state()}-early-2", f"site-{state()}-2", ""])

    def test_without_an_answer_from_github_nothing_counts_as_unchanged(self):
        artifact = self.early_build()
        self.assertEqual(self.early_build(**self.offline), "")
        self.assertEqual(self.on_a_runner(SELECT, ARTIFACT=artifact, REFRESH="true", **self.offline),
                         {"commit": self.main})
        with self.assertRaises(subprocess.CalledProcessError):
            self.on_a_runner(REPEAT, ARTIFACT=artifact, **self.offline)


if __name__ == "__main__":
    unittest.main()
