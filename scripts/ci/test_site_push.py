"""A push to main may leave the site only to a release that surely publishes it."""

import contextlib
import json
import os
import re
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest.mock import patch

from test_site import applies

ROOT = Path(__file__).resolve().parents[2]
IDENTITY = {f"GIT_{role}_{key}": "test" for role in ("AUTHOR", "COMMITTER") for key in ("NAME", "EMAIL")}
# Stands in for GitHub, which lists the pull requests of a commit.
GITHUB = """
sleep() { :; }
gh() {
  local call="$*"
  [[ "${call/ --paginate/}" == "api repos/$GITHUB_REPOSITORY/commits/$GITHUB_SHA/pulls" ]] || exit 99
  echo >> requests
  [[ "$PULLS" != offline ]] && printf %s "$PULLS"
}
"""


def git(*arguments):
    return subprocess.check_output(["git", *arguments], text=True)


def release(version):
    """The files that bumpthis writes. A dependency carries the number of an older release."""
    changelog = Path("CHANGELOG.md")
    older = changelog.read_text(encoding="utf-8").removeprefix("# Changelog\n") if changelog.exists() else ""
    return {
        "CHANGELOG.md": f"# Changelog\n\n## {version}\n{older}",
        "Cargo.lock": f'[[package]]\nname = "other"\nversion = "0.28.0"\n\n[[package]]\nname = "forgemap"\nversion = "{version}"\n',
        "Cargo.toml": f'[package]\nname = "forgemap"\nversion = "{version}"\n\n[dependencies]\nother = "0.28.0"\n',
        "package.json": json.dumps({"name": "forgemap", "version": version, "type": "module"}, indent=2) + "\n",
    }


def push(*commits):
    """Merge a pull request into main. Each commit names its files, None deletes one."""
    main = ["-p", "HEAD"] if git("for-each-ref") else []
    parent = main
    for changes in commits:
        for name, text in changes.items():
            path = Path(name)
            path.parent.mkdir(exist_ok=True)
            path.unlink() if text is None else path.write_text(text, encoding="utf-8")
        git("add", "--all")
        parent = ["-p", git("commit-tree", git("write-tree").strip(), *parent, "-m", "change").strip()]
    merge = git("commit-tree", git("write-tree").strip(), *main, *parent, "-m", "merge").strip()
    git("update-ref", "refs/heads/main", merge)
    return merge


def pull_request(commit, **other):
    """What GitHub lists after the merge of a release PR."""
    return {"number": 1, "merged_at": "2026-12-31T00:39:31Z", "merge_commit_sha": commit, "base": {"ref": "main"},
            "head": {"ref": "bumpthis/release/main", "repo": {"full_name": "kirchDev/forgemap"}}, **other}


def step(name, workflow="site.yml", check=True, **environment):
    """Run a step of a workflow and return its outputs."""
    text = (ROOT / ".github/workflows" / workflow).read_text(encoding="utf-8")
    script = textwrap.dedent(re.search(r"\n +run: \|\n((?: {10}.*\n)+)", text.partition(f"- name: {name}\n")[2])[1])
    with tempfile.NamedTemporaryFile("r", encoding="utf-8") as output:
        environment = {"GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/heads/main", "GITHUB_REPOSITORY": "kirchDev/forgemap",
                       "GITHUB_RUN_ATTEMPT": "1", "GITHUB_OUTPUT": output.name, "REFRESH": "false", "ARTIFACT": "", "TAG": "",
                       "PULLS": "offline", **environment}
        subprocess.run(["bash", "-e"], input=GITHUB + script, text=True, env={**os.environ, **environment}, check=check,
                       capture_output=True)
        return dict(line.split("=", 1) for line in output.read().splitlines())


def selected(before, commit, *pulls, **environment):
    """The commit that the run of this push builds, or nothing. GitHub lists these pull requests for it."""
    environment = {"BEFORE": before, "GITHUB_SHA": commit, "COMMIT": commit, "PULLS": json.dumps(pulls), **environment}
    return step("Select this build", **environment).get("commit", "")


def current(built, **environment):
    """The commit that goes online once its site is generated, or nothing."""
    return step("Check that the generated site is still current", COMMIT=built, **environment).get("commit", "")


class Pushes(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.enterContext(contextlib.chdir(directory.name))
        self.enterContext(patch.dict(os.environ, IDENTITY, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull))
        git("init", "--quiet", "--initial-branch=main")
        git("remote", "add", "origin", ".")
        Path(".git/info/exclude").write_text("/requests\n/scripts\n", encoding="utf-8")
        Path("scripts").symlink_to(ROOT / "scripts")
        Path("apps/www/.output/public").mkdir(parents=True)
        self.first = push({**release("0.28.0"), "README.md": "forgemap 0.28.0\n", "docs/index.md": "forgemap 0.28.0\n"})

    def test_the_merge_of_a_release_pr_leaves_the_site_to_its_release(self):
        before = self.first
        for version in "0.28.1", "0.29.0", "1.0.0-rc.1":
            commit = push(release(version))
            self.assertEqual(selected(before, commit, pull_request(commit)), "")
            self.assertEqual(Path("requests").read_text(), "\n", "One request is enough")
            Path("requests").unlink()
            before = commit

    def test_only_the_pull_request_that_starts_a_release_counts(self):
        commit = push(release("0.28.1"))
        head = pull_request(commit)["head"]
        for name, starts_release, answer in (
            ("the release PR", True, [pull_request(commit)]),
            ("another PR besides", True, [pull_request(commit, merged_at=None), pull_request(commit)]),
            ("no PR yet", False, []),
            ("not merged", False, [pull_request(commit, merged_at=None)]),
            ("merged as another commit", False, [pull_request(self.first)]),
            ("merged into dev", False, [pull_request(commit, base={"ref": "dev"})]),
            ("another branch", False, [pull_request(commit, head={**head, "ref": "dev"})]),
            ("a similar branch", False, [pull_request(commit, head={**head, "ref": "bumpthis/release/main-2"})]),
            ("a fork", False, [pull_request(commit, head={**head, "repo": {"full_name": "someone/forgemap"}})]),
            ("a deleted fork", False, [pull_request(commit, head={**head, "repo": None})]),
        ):
            with self.subTest(name):
                self.assertEqual(selected(self.first, commit, *answer), "" if starts_release else commit)
                found = step("Find the release PR merged at this commit", "release.yml", check=False,
                             GITHUB_SHA=commit, PULLS=json.dumps(answer))
                self.assertEqual(found, {"pr": "1"} if starts_release else {}, "Both workflows must agree")
        for answer in "offline", "", "[", "<html>", '{"message": "Not Found"}', json.dumps(pull_request(commit)):
            with self.subTest(answer):
                self.assertEqual(selected(self.first, commit, PULLS=answer), commit)

    def test_a_push_with_any_other_change_publishes_even_as_a_release_pr(self):
        new = release("0.28.1")
        for name, changes in {
            "a page": {"docs/index.md": "New\n"},
            "a page besides the release": {**new, "docs/new.md": "New\n"},
            "a page that names the version": {**new, "docs/index.md": "forgemap 0.28.1\n"},
            "another file that names the version": {**new, "README.md": "forgemap 0.28.1\n"},
            "a file that sorts first": {**new, ".nvmrc": "24\n"},
            "a file that sorts last": {**new, "src/main.rs": "fn main() {}\n"},
            "a deleted page": {**new, "docs/index.md": None},
            "a deleted file": {**new, "README.md": None},
            "a deleted changelog": {**new, "CHANGELOG.md": None},
            "an edited changelog": {**new, "CHANGELOG.md": "# Changelog\n\n## 0.28.1\n"},
            "a deleted manifest": {**new, "Cargo.toml": None},
            "a dependency with the same number": {**new, "Cargo.toml": new["Cargo.toml"].replace("0.28.0", "0.28.1")},
            "a locked dependency": {**new, "Cargo.lock": new["Cargo.lock"].replace("0.28.0", "0.30.0")},
            "an added line": {**new, "Cargo.toml": new["Cargo.toml"] + "\n"},
            "a broken manifest": {**new, "package.json": "{\n"},
            "only package.json": {"package.json": new["package.json"]},
            "only the manifests": {name: text for name, text in new.items() if name != "CHANGELOG.md"},
            "only the changelog": {"CHANGELOG.md": new["CHANGELOG.md"]},
        }.items():
            with self.subTest(name):
                git("reset", "--quiet", "--hard", self.first)
                commit = push(changes)
                self.assertEqual(selected(self.first, commit, pull_request(commit)), commit)
                self.assertFalse(Path("requests").exists(), "No other push needs an answer from GitHub")
                self.assertEqual(current(self.first), "", "This push publishes, so an older build may stop")

    def test_a_release_pr_publishes_unless_all_manifests_raise_one_version(self):
        """release.yml would stop before it publishes the site."""
        old, new = release("0.28.0"), release("0.28.1")
        for name, changes in {
            "a lower version": release("0.27.9"),
            "an unreadable package.json": {**new, "package.json": new["package.json"].replace('"0.28.1"', "0.28.1")},
            "an unreadable Cargo.lock": {**new, "Cargo.lock": old["Cargo.lock"].replace('name = "forgemap"', "%")},
            "a dependency instead of Cargo.toml": {**new, "Cargo.toml": old["Cargo.toml"].replace('other = "0.28.0"', 'other = "0.28.1"')},
            "a dependency instead of Cargo.lock": {**new, "Cargo.lock": old["Cargo.lock"].replace("0.28.0", "0.28.1", 1)},
            "a name instead of the version": {**new, "Cargo.toml": old["Cargo.toml"].replace("forgemap", "example")},
            "another version in Cargo.toml": {**new, "Cargo.toml": release("0.28.2")["Cargo.toml"]},
            "another version in Cargo.lock": {**new, "Cargo.lock": release("0.28.2")["Cargo.lock"]},
        }.items():
            with self.subTest(name):
                git("reset", "--quiet", "--hard", self.first)
                commit = push(changes)
                self.assertEqual(selected(self.first, commit, pull_request(commit)), commit)

    def test_a_push_with_an_unclear_start_publishes(self):
        page = push({"docs/index.md": "New\n"})
        commit = push(release("0.28.1"))
        self.assertEqual(selected(page, commit, pull_request(commit)), "")
        for before in self.first, "0" * 40, "f" * 40, "":
            with self.subTest(before):
                self.assertEqual(selected(before, commit, pull_request(commit)), commit)

    def test_a_superseded_push_builds_nothing(self):
        """Its page goes online with the newer push, or with the release that this one waits for."""
        page = push({"docs/index.md": "New\n"})
        for newest in push(release("0.28.1")), push({"docs/index.md": "Newer\n"}):
            self.assertEqual(selected(self.first, page, pull_request(page), COMMIT=newest), "")

    def test_a_finished_build_goes_online_unless_a_newer_push_publishes(self):
        built = push({"docs/index.md": "New\n"})
        self.assertEqual(current(built), built)
        push(release("0.28.1"))
        self.assertEqual(current(built), built)
        push({"docs/index.md": "Newer\n"})
        self.assertEqual(current(built), "")
        push(release("0.28.2"))
        self.assertEqual(current(built), built, "The newer page only goes online with the release")
        push({"docs/index.md": "Newest\n"})
        self.assertEqual(current(built), "")
        self.assertEqual(current(built, REFRESH="true"), built)
        self.assertEqual(current(built, GITHUB_EVENT_NAME="workflow_dispatch"), built)

    def test_a_release_and_a_manual_run_always_publish_the_newest_main(self):
        commit = push(release("0.28.1"))
        self.assertEqual(selected(self.first, commit, pull_request(commit), REFRESH="true"), commit)
        newest = push({"docs/index.md": "New\n"})
        self.assertEqual(selected(self.first, commit, COMMIT=newest, REFRESH="true"), newest)
        self.assertEqual(selected("", commit, COMMIT=newest, GITHUB_EVENT_NAME="workflow_dispatch"), newest)

    def test_only_a_push_to_main_gets_a_token(self):
        workflow = (ROOT / ".github/workflows/site.yml").read_text(encoding="utf-8")
        token = re.search(r"GH_TOKEN: \$\{\{ (.+) \|\| '' }}\n", workflow)[1]
        for event, ref, given in (("push", "refs/heads/main", True), ("push", "refs/heads/dev", False),
                                  ("pull_request", "refs/pull/1/merge", False), ("workflow_dispatch", "refs/heads/main", False)):
            with self.subTest(event=event, ref=ref):
                context = {"github.event_name": event, "github.ref": ref, "github.token": "token"}
                self.assertEqual(applies(f"if: {token}\n  env:", context), given)

    def test_dev_still_draws_its_cards_after_a_release(self):
        commit = push(release("0.28.1"))
        self.assertEqual(selected(self.first, commit, pull_request(commit), GITHUB_REF="refs/heads/dev"), commit)


if __name__ == "__main__":
    unittest.main()
