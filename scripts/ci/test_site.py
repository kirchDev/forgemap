"""A pull request must check every release line, and only a complete site goes online."""

import json
import operator
import os
import re
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

WORKFLOW = Path(".github/workflows/site.yml")


def evaluate(expression, context):
    """Evaluate an expression as GitHub does, down to the operand that decides. A missing value is empty."""
    expression = re.sub(r"\bcancelled\(\)|\b(?:github|inputs|matrix|needs|steps)\.[\w.-]+",
                        lambda name: repr(context.get(name[0], "")), " ".join(expression.split()))
    expression = re.sub(r"!(?!=)", "not ", expression.replace("&&", "and").replace("||", "or"))
    return eval(expression, {"endsWith": str.endswith})


def applies(part, context):
    """Evaluate the first condition in a part of the workflow."""
    return bool(evaluate(re.search(r"\bif: (?:>-\n)?(.+?)\n +[\w-]+:", part, re.DOTALL)[1], context))


def sources(event_name, base_ref=""):
    """Evaluate the matrix as GitHub does: the first value whose conditions hold."""
    workflow = WORKFLOW.read_text(encoding="utf-8")
    expression = re.search(r"source: >-\s+\$\{\{ fromJSON\((.+?)\) \}\}", workflow, re.DOTALL)[1]
    context = {"github.event_name": event_name, "github.base_ref": base_ref}
    compare = {"==": operator.eq, "!=": operator.ne}
    for choice in expression.split("||"):
        *conditions, value = choice.split("&&")
        if all(compare[sign](context[name], other.strip("'")) for name, sign, other in map(str.split, conditions)):
            return json.loads(value.strip().strip("'"))


class ReleaseLines(unittest.TestCase):
    def test_a_pull_request_to_dev_builds_the_checkout_and_every_part(self):
        checkout, *lines = sources("pull_request", "dev")
        self.assertEqual(checkout, "checkout")
        self.assertGreater(len(lines), 1)
        self.assertEqual(lines, [f"releases {part}/{len(lines)}" for part in range(1, len(lines) + 1)])

    def test_every_other_pull_request_builds_the_checkout_and_the_whole(self):
        for base in "main", "another-branch":
            self.assertEqual(sources("pull_request", base), ["checkout", "releases"])

    def test_production_builds_the_whole(self):
        for event in "push", "workflow_dispatch":
            self.assertEqual(sources(event), ["releases"])


class Publish(unittest.TestCase):
    def test_the_digest_waits_for_both_wrangler_and_the_download(self):
        publish = WORKFLOW.read_text(encoding="utf-8").split("\n  publish:\n")[1]
        steps = publish.split("\n      - name: Install Wrangler\n")[1]
        install, download, wait, check, *_ = steps.split("\n      - ")
        self.assertIn("        background: true\n", install)
        installer = re.search(r"^        id: (\S+)$", install, re.MULTILINE)[1]
        self.assertTrue(download.startswith("uses: actions/download-artifact@"))
        self.assertNotIn("background:", download)
        self.assertEqual(wait.splitlines()[0], f"wait: {installer}")
        self.assertTrue(check.startswith("name: Check the downloaded site\n"))


class TimeLimit(unittest.TestCase):
    def test_a_page_that_never_ends_stops_the_build_before_its_job(self):
        """A step at its limit fails like any other. A job at its limit would have held a pull request for 30 minutes."""
        workflow = WORKFLOW.read_text(encoding="utf-8")
        job = re.search(r"\n    timeout-minutes: \$\{\{ (.+?) \}\}\n", workflow)[1]
        step = re.search(r"- name: Generate the pages\n(?: {8}.*\n)+", workflow)[0]
        self.assertRegex(step, r"(?m)^ {8}timeout-minutes: \d+$")
        limit = int(re.search(r"(?m)^ {8}timeout-minutes: (\d+)$", step)[1])
        slowest = 235  # seconds, for the whole site in December 2026
        self.assertGreaterEqual(60 * limit, 2 * slowest)
        for release in "", "v1.2.3":
            self.assertLess(limit, evaluate(job, {"inputs.build-for": release}) - 1, "The other steps need a minute")


class CardCache(unittest.TestCase):
    """A stored social card must look like the one that a build would draw."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        (self.root / "bin").mkdir()

    def program(self, name, script):
        path = self.root / "bin" / name
        path.write_text(f"#!/bin/sh\n{script}\n", encoding="utf-8")
        path.chmod(0o755)

    def step(self, name, directory, **env):
        """Run a step of the workflow and return its outputs."""
        step = WORKFLOW.read_text(encoding="utf-8").partition(f"- name: {name}\n")[2]
        script = textwrap.dedent(re.search(r"\n +run: \|\n((?: {10}.*\n)+)", step)[1])
        output = self.root / "output"
        output.write_text("", encoding="utf-8")
        path = f"{self.root / 'bin'}{os.pathsep}{os.environ['PATH']}"
        subprocess.run(["bash", "-e"], input=script, text=True, cwd=directory, check=True, env={
            **os.environ, "PATH": path, "GITHUB_OUTPUT": str(output), "RUNNER_OS": "Linux", "RUNNER_ARCH": "X64", **env})
        return dict(line.split("=", 1) for line in output.read_text(encoding="utf-8").splitlines())

    def test_a_change_of_any_file_but_two_draws_the_cards_again(self):
        repository = self.root / "repository"
        listed = subprocess.run(["git", "ls-files", "apps/www", "docs/index.md"], capture_output=True, text=True, check=True)
        files = {name: Path(name).read_bytes() for name in listed.stdout.splitlines()}
        for name, content in files.items():
            (repository / name).parent.mkdir(parents=True, exist_ok=True)
            (repository / name).write_bytes(content)
        subprocess.run(["git", "init", "-q", repository], check=True)
        self.program("node", 'echo "$NODE_RELEASE"')

        def key(node="v24.22.3"):
            subprocess.run(["git", "add", "-A"], cwd=repository, check=True)
            return self.step("Identify the card renderer", repository, NODE_RELEASE=node)

        unchanged = key()
        kept = set()
        for name, content in files.items():
            (repository / name).write_bytes(content + b"\n")
            if key() == unchanged:
                kept.add(name)
            (repository / name).write_bytes(content)
        self.assertEqual(kept, {"docs/index.md", "apps/www/sources/parts.ts", "apps/www/sources/releases/nuxt.config.ts"})
        self.assertEqual(key(), unchanged)
        self.assertNotEqual(key(node="v24.24.0"), unchanged)
        (repository / "apps/www/sources/releases/new.ts").touch()
        self.assertNotEqual(key(), unchanged)

    def test_a_set_of_cards_is_named_after_the_newest_release_line(self):
        def git(*arguments):
            subprocess.run(["git", "-c", "user.name=test", "-c", "user.email=test", *arguments], cwd=self.root, check=True,
                           env={**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull})

        git("init", "-q")
        git("commit", "-q", "--allow-empty", "-m", "test")
        for tag, line in ("v0.9.0", "v0.9"), ("v0.28.0", "v0.28"), ("v0.28.10", "v0.28"), ("v0.10.1", "v0.28"), ("v1.0.0", "v1.0"):
            git("tag", tag)
            self.assertEqual(self.step("Identify the card renderer", self.root)["line"], line)

    def test_the_release_layer_has_no_setting_that_draws_a_card(self):
        layer = Path("apps/www/sources/releases/nuxt.config.ts").read_text(encoding="utf-8")
        settings = layer.partition("export default defineNuxtConfig({\n")[2]
        self.assertEqual(re.findall(r"(?m)^  (\w+):", settings), ["appConfig", "hooks"])

    def saved(self, event, restored, cards):
        """Does a build save its cards?"""
        step = WORKFLOW.read_text(encoding="utf-8").partition("- uses: actions/cache/save@")[2]
        return applies(step, {"github.event_name": event, "steps.restored.outputs.cache-matched-key": restored,
                              "steps.generate.outputs.cards": cards})

    def test_a_card_that_expired_is_stored_again_even_if_it_looks_the_same(self):
        # nuxt-og-image stores a card as its image and an expiry date.
        self.program("pnpm", """
            cards=node_modules/.cache/nuxt-seo/og-image
            mkdir -p $cards
            printf '{"data":"iVBORw0KGgo=","expiresAt":%s}' $EXPIRES > $cards/0123456789abcdef.png
        """)

        def cards(expires):
            return self.step("Generate the pages", self.root, EXPIRES=expires, RUNNER_TEMP=str(self.root), LINE="v0.28")["cards"]

        stored = cards("1")
        self.assertRegex(stored, "^v0[.]28-[0-9a-f]{16}$")
        for event in "push", "pull_request":
            self.assertTrue(self.saved(event, "", stored))
            self.assertFalse(self.saved(event, f"key-releases-{stored}", cards("1")))
        drawn_again = cards("2")
        self.assertTrue(self.saved("push", f"key-releases-{stored}", drawn_again))
        # A pull request leaves that to main, so that it does not fill the shared space.
        self.assertFalse(self.saved("pull_request", f"key-releases-{stored}", drawn_again))
        self.assertFalse(self.saved("push", "", ""))


class CardsOnDev(unittest.TestCase):
    """dev draws the cards once, so that its pull requests find them."""

    def setUp(self):
        workflow = WORKFLOW.read_text(encoding="utf-8")
        self.trigger, build, self.publish = re.split(r"\n  (?:build|publish):\n", workflow)
        steps = build.split("\n      - ")
        self.lookup, self.restore = (step for step in steps if step.startswith("uses: actions/cache/restore@"))
        self.select, self.save = (step for step in steps if step.startswith(("name: Select", "uses: actions/cache/save@")))

    def keys(self, step, source, line="v0.28"):
        """The keys of a step in the build of this source when that is the newest release line."""
        for name, value in {"steps.cards.outputs.prefix": "cards-", "matrix.source": source, "steps.cards.outputs.line": line,
                            "steps.generate.outputs.cards": f"{line}-0123456789abcdef"}.items():
            step = step.replace(f"${{{{ {name} }}}}", value)
        return re.findall(r"cards-.*", step)

    def test_a_push_to_dev_builds_only_if_no_cards_are_stored(self):
        self.assertIn("\n  push:\n    branches: [main, dev]\n", self.trigger)
        self.assertIn("lookup-only: true", self.lookup)
        for ref in "refs/heads/dev", "refs/heads/main", "refs/pull/1/merge":
            self.assertEqual(applies(self.lookup, {"github.ref": ref}), ref == "refs/heads/dev")
        for stored in "", "cards-releases-0123456789abcdef":
            self.assertEqual(applies(self.select, {"steps.stored.outputs.cache-matched-key": stored}), not stored)

    def test_a_pull_request_finds_the_cards_of_dev_unless_they_lack_the_newest_line(self):
        """GitHub searches dev before main, so an older set of dev would hide a newer one of main."""
        for line in "v0.2", "v0.27", "v0.28":
            [stored] = self.keys(self.save, *sources("push"), line)
            for keys in self.keys(self.lookup, "releases"), *(self.keys(self.restore, s) for s in sources("pull_request", "dev")):
                self.assertEqual(any(map(stored.startswith, keys)), line == "v0.28", keys)
            # A build of dev starts from the older set and only draws the rest.
            self.assertTrue(any(map(stored.startswith, self.keys(self.restore, "releases"))))

    def test_dev_never_publishes(self):
        for ref in "refs/heads/dev", "refs/heads/main":
            context = {"github.event_name": "push", "github.ref": ref, "needs.build.outputs.commit": "commit"}
            self.assertEqual(applies(self.publish, context), ref == "refs/heads/main")


if __name__ == "__main__":
    unittest.main()
