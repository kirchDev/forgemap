"""The website goes online only with every page that Git says it should have."""

import contextlib
import hashlib
import html
import io
import json
import os
import re
import runpy
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from test_site import applies, evaluate
from test_site_push import IDENTITY, ROOT, git, step

SCRIPT, SITE = str(ROOT / "scripts/ci/site-check.py"), Path("apps/www/.output/public")
WORKFLOW = (ROOT / ".github/workflows/site.yml").read_text(encoding="utf-8")
BUILD, OLDER = "62dbc763-dead-4ecb-8da8-92ca369a49e2", "0d3b0a52-7c1f-4c55-9a0e-5f7f3a1f2b10"
# Every version has pages of its own: the file in docs/, the address and the title.
HOME, INSTALL = ("index.md", "", "Home"), ("1.start/1.install.md", "/start/install", "Install it")
DOCS = {
    "v0.9.0": [],
    "v0.10.0": [HOME, INSTALL],
    "v0.10.1": [HOME, INSTALL, ("1.start/index.md", "/start", "Start")],
    "v0.11.0": [HOME, INSTALL, ("2.use/index.md", "/use", "Use it"), ("99.adr/1.rust.md", "/adr/rust", "Use `Rust`")],
    "v0.12.0": [HOME, INSTALL, ("2.use/1.find.md", "/use/find", "What's there")],
    "v0.13.0": [HOME, INSTALL, ("2.use/1.search.md", "/use/search", "Search")],
    "origin/main": [HOME, INSTALL, ("2.use/2.sort.md", "/use/sort", "Sort")],
    "HEAD": [INSTALL, ("2.use/3.count.md", "/use/count", "Count")],
    # Only comes in one test, while the site is built.
    "v0.14.0": [HOME, INSTALL, ("3.new/1.page.md", "/new/page", "New")],
}
RELEASES = [version for version in DOCS if version[0] == "v"]
# The address of every version that a build has to show.
BUILDS = {
    "checkout": {"": "HEAD", "/v0.13.0": "v0.13.0"},
    "releases": {"": "v0.13.0", "/0.12.x": "v0.12.0", "/0.11.x": "v0.11.0", "/0.10.x": "v0.10.1", "/main": "origin/main"},
    "releases 1/4": {"": "v0.13.0", "/main": "origin/main"},
    "releases 2/4": {"": "v0.13.0", "/0.10.x": "v0.10.1"},
    "releases 3/4": {"": "v0.13.0", "/0.11.x": "v0.11.0"},
    "releases 4/4": {"": "v0.13.0", "/0.12.x": "v0.12.0"},
}


def markdown(version, file, title, links="../../"):
    """A page in docs/."""
    if title == "Count":
        return "The site names this page after its file.\n\n```sh\n# This is no title\n```\n"
    if title == "Sort":
        return """---\ntitle: Sort # or order\n---\n\n```html\n<a data-src="/_payload.json?_b=1">buildId:"1"</a>\n```\n"""
    if version == "v0.10.1" and file.endswith("index.md"):
        return f"---\ntitle: '{title}'\n---\n\nThese pages help.\n\n::page-cards\n::\n"
    quoted = title.replace("'", "''")
    top = f"# {title}" if file.startswith("99.adr/") else f"---\ntitle: '{quoted}'\nicon: lucide:book\n---"
    return f"{top}\n\nThe text of {version}, with [the script]({links}install.sh) and [a page](/start/install).\n"


def changelog(version):
    """The releases that CHANGELOG.md lists at this version."""
    return RELEASES[:RELEASES.index(version if version in RELEASES else "v0.13.0") + 1]


def commit(version):
    shutil.rmtree("docs", ignore_errors=True)
    # The last two are no pages of their own.
    for file, _, title in DOCS[version] and [*DOCS[version], ("_partials/note.md", "", "Note"), ("1.start/2.plan.draft.md", "", "Plan")]:
        Path("docs", file).parent.mkdir(parents=True, exist_ok=True)
        Path("docs", file).write_text(markdown(version, file, title), encoding="utf-8")
    Path("CHANGELOG.md").write_text("# Changelog\n" + "".join(
        f"\n## [{release[1:]}](https://example.com) (2026-12-31)\n\n- Need 1.2.3\n" for release in changelog(version)), encoding="utf-8")
    Path("package.json").write_text(json.dumps({"version": changelog(version)[-1][1:]}), encoding="utf-8")
    git("add", "--all")
    git("commit", "--quiet", "-m", version)


def write(name, text):
    path = SITE / name.strip("/")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def card(address):
    """The card of a page. Only one has no hash in its name."""
    name = f"o_{hashlib.sha256(address.strip('/').encode()).hexdigest()[:16]}"
    return f"/_og/s/{'releases' if address == '/releases' else name}.png"


def show(address, title, text=""):
    """Write a page with its payload and its card."""
    data = f"{address}/_payload.json?_b={BUILD}"
    write(f"{address}/index.html", f"""<html><head><link rel="stylesheet" href="/_nuxt/entry.css"><link rel="icon" href="//example.com/icon.svg">
        <link rel="preload" href="{data}"><meta property="og:image" content="https://forgemap.dev{card(address)}"></head>
        <body><a href="/start/install#top">Start</a><a href="/?from=page">Home</a><h1 class="title"><span>{html.escape(title.replace("`", ""))}</span></h1>
        <p>{html.escape(text)}</p><script type="module" src="/_nuxt/entry.js"></script><script>window.__NUXT__={{app:{{buildId:"{BUILD}"}}}}</script>
        <script type="application/json" data-src="{data}">[]</script></body></html>""")
    write(f"{address}/_payload.json", json.dumps([{"data": 1, "buildId": 2}, {"page": 3}, BUILD, {"title": 4, "rawbody": 5}, title, text]))
    write(card(address), "card")


def replace(name, old, new):
    write(name, (SITE / name).read_text(encoding="utf-8").replace(old, new))


def redirect(address, target):
    write(f"{address}/index.html", f'<html><head><meta http-equiv="refresh" content="0; url={target}"></head></html>')


def name_build(pages, build=BUILD, time=1):
    write("_nuxt/builds/latest.json", json.dumps({"id": BUILD, "timestamp": 1}))
    write(f"_nuxt/builds/meta/{BUILD}.json", json.dumps({"id": build, "timestamp": time, "prerendered": pages}))


def generate(source, versions=None):
    """Write what Nuxt generates for these versions, by default for those of the source."""
    shutil.rmtree(SITE, ignore_errors=True)
    versions = versions or BUILDS[source]
    releases, pages, redirects = changelog(versions[""]), ["/", "/releases"], ""
    show("", "Every repository in its place", f"{releases[-1]} released")
    show("/releases", "Releases")
    for release in releases:
        show(f"/releases/{release}", release)
        pages.append(f"/releases/{release}")
    for root, version in versions.items():
        # The build points the links of old versions to their tag.
        links = f"https://github.com/kirchDev/forgemap/blob/{version}/" if version[:5] in ("v0.10", "v0.11") else "../../"
        for file, address, title in DOCS[version]:
            if file == "1.start/index.md":
                redirect(root + address, f"{root}/start/install")
            elif root + address:
                show(root + address, title, markdown(version, file, title, links))
                pages.append(root + address)
        for tag in ["v0.10.1", "v0.10.0"] if version == "v0.10.1" else [version] if root != "/main" else []:
            redirects += f"/{tag} {root or '/'} 301\n/{tag}/* {root}/:splat 301\n"
    if source != "checkout":
        write("_redirects", redirects)
    if "/" in source:
        # The parts share the cards of the newest release that have a hash.
        for page in pages:
            if page != "/releases" and not page.startswith(("/0.", "/main")) and int(card(page)[-6:-4], 16) % 4 != int(source[-3]) % 4:
                (SITE / card(page)[1:]).unlink()
    write("_nuxt/entry.js", """import{a as b}from"./page.js";const later=()=>import("./lazy.js"),search=new URL(`search.wasm`,import.meta.url),
        rules={"/__nuxt_content/docs/sql_dump.txt":{}};fetch("./other.json");new URL("other.json",location.href)""")
    for name in "_nuxt/page.js", "_nuxt/lazy.js", "_nuxt/search.wasm", "_nuxt/entry.css", "__nuxt_content/docs/sql_dump.txt":
        write(name, "content")
    for name in "200.html", "404.html":
        write(name, f'<html><div id="__nuxt"></div><script>window.__NUXT__={{app:{{buildId:"{BUILD}"}}}}</script></html>')
    name_build(pages)
    return pages


def check(source):
    """Check the site as the workflow does. Return what is wrong with it, line by line."""
    output = io.StringIO()
    with patch("sys.argv", [SCRIPT, source]), contextlib.redirect_stdout(output):
        try:
            runpy.run_path(SCRIPT, run_name="__main__")
        except SystemExit as stop:
            assert stop.code == 1, stop.code
            return output.getvalue().splitlines()
    return []


def problems(source):
    """Return every line at once. The workflow shows only the first ones."""
    with contextlib.redirect_stdout(io.StringIO()):
        return [*runpy.run_path(SCRIPT)["problems"](source)]


class Repositories(unittest.TestCase):
    """A repository on GitHub and the checkout of a pull request on a runner."""

    @classmethod
    def setUpClass(cls):
        directory = tempfile.TemporaryDirectory()
        cls.addClassCleanup(directory.cleanup)
        cls.template = Path(directory.name)
        cls.enterClassContext(patch.dict(os.environ, IDENTITY, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull))
        git("init", "--quiet", "--initial-branch=main", cls.template / "github")
        with contextlib.chdir(cls.template / "github"):
            Path("apps/www").mkdir(parents=True)
            Path("apps/www/nuxt.config.ts").write_text("export default {};\n", encoding="utf-8")
            for version in RELEASES[:-1]:
                commit(version)
                git("tag", version)
            commit("origin/main")
            for other in "v1", "vnext", "nightly":
                git("tag", other)
            git("gc", "--quiet")  # Every test copies these files.
        git("clone", "--quiet", cls.template / "github", cls.template / "runner")
        with contextlib.chdir(cls.template / "runner"):
            git("remote", "set-url", "origin", "../github")
            git("checkout", "--quiet", "-b", "pull-request")
            commit("HEAD")
            git("branch", "--quiet", "--force", "main", "origin/main")
            Path("scripts").symlink_to(ROOT / "scripts")

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        shutil.copytree(self.template, directory.name, symlinks=True, dirs_exist_ok=True)
        self.enterContext(contextlib.chdir(Path(directory.name, "runner")))


class GeneratedSite(Repositories):
    def assert_fails(self, source, *faults, versions=None):
        """Each change of a complete site causes this line."""
        for message, change in faults:
            with self.subTest(message):
                generate(source, versions)
                change()
                self.assertIn(message, check(source))

    def test_a_complete_site_passes(self):
        for source in BUILDS:
            with self.subTest(source):
                generate(source)
                self.assertEqual(check(source), [])

    def test_a_build_without_the_site_fails(self):
        def default_app():
            shutil.rmtree(SITE)
            show("", "Welcome to Nuxt!")
            redirect("/start", "/")
            name_build(["/"])

        for source, versions in BUILDS.items():
            address, version = [*versions.items()][1]
            self.assert_fails(source, (f"{version}: {address} has no page", default_app),
                              ("apps/www/.output/public has no build ID with a manifest of its own", lambda: shutil.rmtree(SITE)))
        self.assert_fails("releases", ("apps/www/nuxt.config.ts is missing", Path("apps/www/nuxt.config.ts").unlink))

    def test_every_page_needs_its_own_text(self):
        address, text = "/0.11.x/start/install", markdown("v0.11.0", INSTALL[0], INSTALL[2])
        name, page, payload = f"v0.11.0: {address}", f"{address[1:]}/index.html", f"{address[1:]}/_payload.json"
        missing, no_page, other_page, no_data, other_text = (f"{name} {fault}" for fault in (
            "has no page", "only redirects or shows an error", "comes from another build or address", "has no data of this build",
            "shows another text than Git"))
        self.assert_fails(
            "releases 3/4",
            (missing, (SITE / page).unlink),
            (missing, lambda: write(page, "")),
            (no_page, lambda: redirect(address, "/0.11.x/adr/rust")),
            (no_page, lambda: shutil.copy(SITE / "404.html", SITE / page)),
            (f"{name} has the title 'Home' instead of 'Install it'", lambda: replace(page, "Install it", "Home")),
            (other_page, lambda: shutil.copy(SITE / "start/install/index.html", SITE / page)),
            (other_page, lambda: replace(page, f'buildId:"{BUILD}"', f'buildId:"{OLDER}"')),
            (other_page, lambda: replace(page, f'href="{address}/_payload.json?_b={BUILD}"', f'href="{address}/_payload.json?_b={OLDER}"')),
            (other_page, lambda: replace(page, f'data-src="{address}/', 'data-src="/start/install/')),
            (other_page, lambda: replace(page, f"?_b={BUILD}", "")),
            (other_page, lambda: replace(page, "buildId", "build")),
            (no_data, lambda: replace(payload, BUILD, OLDER)),
            (no_data, lambda: replace(payload, '"buildId": 2', '"buildId": 4')),
            (no_data, lambda: replace(payload, '"buildId": 2', '"buildId": 9')),
            (no_data, lambda: replace(payload, '"buildId": 2', '"build": 2')),
            (no_data, (SITE / payload).unlink),
            (no_data, lambda: write(payload, '[{"data":1')),
            (no_data, lambda: write(payload, "[null]")),
            (other_text, lambda: show(address, "Install it", text.replace("v0.11.0", "v0.10.1"))),
            (other_text, lambda: show(address, "Install it", text.replace("(/start/install)", "(/start)"))),
            (other_text, lambda: show(address, "Install it", f"{text}\nRemoved since then.\n")),
            (other_text, lambda: show(address, "Install it")),
            (f"{name} does not show its text", lambda: replace(page, "<p>", "<p hidden></p><script>")),
            ("v0.13.0: /releases/v0.11.0 has no page", (SITE / "releases/v0.11.0/index.html").unlink),
            ("v0.13.0: / does not name v0.13.0", lambda: show("", "Every repository in its place", "v0.12.0 released")),
        )

    def test_only_text_that_every_page_shows_counts(self):
        script = runpy.run_path(SCRIPT)
        text = script["prose"]("""---
title: Never
description: >-
  Never

Never: never
---
Shown one, [never](
https://example.com/never
"Never") and <img
alt="never">.

shown `never`. Never

<!--

Never in a comment.
-->
Shown two_three *never*.

````md
```

Never in code.
```

Never in code either.
````

::tab-group
:::tab{label="Never"}

Never in a tab.

~~~

Never
~~~
:::

Never in a component.

  ::field{name="never"}

  Never.
  ::

Never in a component.
::
Shown four: never

:partial{name="Never"}

| Never | in a table |

::callout

Never in a component that stays open.
""")
        self.assertEqual(set(script["words"](text)), {"Shown", "one", "shown", "two", "three", "four"})
        self.assertEqual(script["prose"]("shown, *never*"), "shown, ", "A page may start with its text")
        for start, end in ("```", "```"), ("~~~", "~~~"), ("<!--", ""), ("---\ntitle: Never", "---\n"), ("::callout", ""):
            self.assertEqual(script["prose"](f"{start}\n\nNever\n{end}"), "", start)

    def test_some_words_may_look_different_on_a_page(self):
        """Up to a quarter of them. This page has seven that count."""
        for removed, faults in ("The ", []), ("The text ", ["v0.11.0: /0.11.x/start/install does not show its text"]):
            generate("releases")
            replace("0.11.x/start/install/index.html", removed, "")
            self.assertEqual(check("releases")[1:-1], faults)

    def test_an_overview_may_open_a_page_of_its_folder_instead(self):
        message = "v0.10.1: /0.10.x/start does not lead to a page of its folder"
        self.assert_fails(
            "releases",
            (message, (SITE / "0.10.x/start/index.html").unlink),
            (message, lambda: redirect("/0.10.x/start", "/start/install")),
            (message, lambda: redirect("/0.10.x/start", "/0.10.x/start/removed")),
            ("v0.11.0: /0.11.x/use only redirects or shows an error", lambda: redirect("/0.11.x/use", "/0.11.x/start/install")),
        )
        pages = generate("releases")
        redirect("/0.10.x", "/0.10.x/start/install")
        name_build([page for page in pages if page != "/0.10.x"])
        self.assertIn("v0.10.1: /0.10.x only redirects or shows an error", check("releases"), "A version starts with a page")
        generate("releases")
        show("/0.10.x/start", "Start", markdown("v0.10.1", "1.start/index.md", "Start"))
        name_build([*pages, "/0.10.x/start"])
        self.assertEqual(check("releases"), [], "It may also be a page")

    def test_a_site_of_another_source_fails(self):
        first, *others = BUILDS
        for built, source in zip(BUILDS, [*others, first]):
            for built, source in (built, source), (source, built):
                with self.subTest(source, built=built):
                    generate(built)
                    self.assertNotEqual(check(source), [])

    def test_a_missing_version_fails(self):
        for source, versions in BUILDS.items():
            for address, version in [*versions.items()][1:]:
                self.assert_fails(source, (f"{version}: {address} has no page", lambda: None),
                                  versions={root: shown for root, shown in versions.items() if root != address})
        generate("releases", {"": "v0.12.0", "/0.11.x": "v0.11.0", "/0.10.x": "v0.10.1", "/main": "origin/main"})
        self.assertLessEqual({"v0.12.0: /0.12.x has no page", "v0.13.0: / does not name v0.13.0", "v0.13.0: /releases/v0.13.0 has no page",
                              "_redirects lacks '/v0.13.0 / 301'"}, {*problems("releases")})
        older = BUILDS["releases"] | {"/0.10.x": "v0.10.0"}
        self.assert_fails("releases", ("_redirects lacks '/v0.10.1 /0.10.x 301'", lambda: None), versions=older)

    def test_old_addresses_lead_to_their_version(self):
        generate("releases")
        lost = "/v0.10.0 /0.10.x 301", "/v0.10.1/* /0.10.x/:splat 301", "/v0.13.0 / 301", "/v0.13.0/* /:splat 301"
        for rule in lost:
            replace("_redirects", f"{rule}\n", "")
        self.assertCountEqual(problems("releases"), [f"_redirects lacks {rule!r}" for rule in lost])
        generate("releases")
        new = "/v0.13.0 /other 301", "/* / 301", "/v0.13.0 / 301"
        write("_redirects", "\n".join([*new, (SITE / "_redirects").read_text(encoding="utf-8")]))
        self.assertCountEqual(problems("releases"), [f"_redirects also has {rule!r}" for rule in new])

    def test_the_manifest_names_this_build_and_exactly_these_pages(self):
        pages, message = generate("releases 4/4"), "apps/www/.output/public has no build ID with a manifest of its own"
        latest, meta, page = "_nuxt/builds/latest.json", f"_nuxt/builds/meta/{BUILD}.json", "/0.12.x/use/find"
        self.assert_fails(
            "releases 4/4",
            (message, lambda: name_build(pages, OLDER)),
            (message, lambda: name_build(pages, time=2)),
            (message, lambda: write(latest, json.dumps({"id": BUILD}))),
            (message, lambda: write(latest, json.dumps({"id": OLDER, "timestamp": 1}))),
            (message, lambda: write(latest, "{}")),
            (message, (SITE / meta).unlink),
            (message, lambda: write(meta, json.dumps({"id": BUILD, "timestamp": 1}))),
            (f"v0.12.0: {page} is not in the manifest", lambda: name_build([other for other in pages if other != page])),
            ("/start/removed is in the manifest, but no version has this page", lambda: name_build([*pages, "/start/removed"])),
            (f"{page} is in the manifest 2 times", lambda: name_build([*pages, page])),
        )

    def test_everything_that_a_page_needs_is_there(self):
        needs, search = "{} needs /{}, which is missing", "__nuxt_content/docs/sql_dump.txt"
        generate("releases")
        for name in (names := ["_nuxt/lazy.js", "_nuxt/page.js", "_nuxt/search.wasm", search]):
            (SITE / name).unlink()
        self.assertCountEqual(problems("releases"), [needs.format("entry.js", name) for name in names])
        generate("releases")
        for name in "_nuxt/entry.js", "_nuxt/entry.css":
            (SITE / name).unlink()
        write(search, "")
        self.assertCountEqual(problems("releases"), [f"/{search} is empty", *(
            needs.format("v0.13.0: /", name) for name in ("_nuxt/entry.js", "_nuxt/entry.css"))])

    def test_every_build_needs_the_cards_that_it_draws(self):
        for source in BUILDS:
            with self.subTest(source):
                generate(source)
                drawn = [f"/_og/s/{path.name}" for path in (SITE / "_og/s").iterdir()]
                shutil.rmtree(SITE / "_og")
                lines = [re.sub(r".+: \S+ needs (\S+), which is missing", r"\1", line) for line in problems(source)]
                self.assertCountEqual(lines, drawn, "Another part draws the other ones")

    def test_the_error_is_short_and_names_a_version_and_an_address(self):
        generate("releases", {"": "v0.13.0"})
        *lines, error = check("releases")
        self.assertLess(len(lines), 12)
        self.assertRegex(error, r"^::error::The website \(releases\) is not what Git says\. v0\.10\.1: /0\.10\.x has no page, and \d+ more\.$")
        generate("releases")
        (SITE / "_nuxt/lazy.js").unlink()
        self.assertTrue(check("releases")[-1].endswith(" entry.js needs /_nuxt/lazy.js, which is missing."))

    def test_a_change_on_github_during_the_build_is_no_error(self):
        """Nuxt reads main and the tags from GitHub, and the checkout can be older."""
        with contextlib.chdir("../github"):
            commit("v0.14.0")
            git("tag", "v0.14.0")
        generate("releases")
        self.assertEqual(check("releases"), [], "The site has all that the checkout knows")
        before = git("show-ref")
        older = {address: version for address, version in BUILDS["releases"].items() if address not in ("", "/main")}
        generate("releases", {"": "v0.14.0", "/0.13.x": "v0.13.0", **older, "/main": "v0.14.0"})
        self.assertEqual(check("releases"), [])
        self.assertNotEqual(git("show-ref"), before)
        generate("releases")
        self.assertIn("v0.13.0: /0.13.x has no page", check("releases"), "Now the checkout knows the new release")

    def test_later_versions_get_their_addresses(self):
        versions = runpy.run_path(SCRIPT)["versions"]
        for tag in "v0.13.9", "v0.13.10", "v1.0.0", "v1.9.0", "v1.10.0", "v2.0.0-rc.1":
            git("tag", tag)
        lines = [("", "v1.10.0"), ("/0.13.x", "v0.13.10"), ("/0.12.x", "v0.12.0"), ("/0.11.x", "v0.11.0"), ("/0.10.x", "v0.10.1"),
                 ("/main", "origin/main")]
        found = versions("releases")
        self.assertEqual([version[:2] for version in found], lines)
        self.assertEqual([tags for *_, tags in found[:2]], [["v1.10.0", "v1.9.0", "v1.0.0"], ["v0.13.10", "v0.13.9", "v0.13.0"]])
        self.assertEqual([version[:2] for version in versions("releases 2/4")], [lines[0], lines[4], lines[5]])
        self.assertEqual(versions("checkout"), [("", "HEAD", []), ("/v2.0.0-rc.1", "v2.0.0-rc.1", [])])
        git("tag", "v2.0.0")
        self.assertEqual(versions("checkout"), [("", "HEAD", []), ("/v2.0.0", "v2.0.0", [])])


class Workflow(Repositories):
    def test_a_site_that_fails_counts_as_a_failed_build(self):
        command = re.search(r"- name: Check the generated pages\n(?: {8}.*\n)* {8}run: (.+)\n", WORKFLOW)[1]
        git("remote", "set-url", "origin", "/nowhere")
        for source, versions, code in ("releases 1/4", None, 0), ("releases 1/4", {"": "v0.13.0"}, 1):
            generate(source, versions)
            self.assertEqual(subprocess.run(["bash", "-e", "-c", command], env={**os.environ, "DOCS_SOURCE": source},
                                            capture_output=True).returncode, code)
        for outcome in "success", "failure", "skipped":
            context = {"steps.generate.outcome": "success", "steps.check.outcome": outcome, "matrix.source": "releases 1/4"}
            outputs = [evaluate(re.search(rf"^      {name}: \$\{{\{{ (.+) \}}\}}$", WORKFLOW, re.MULTILINE)[1], context)
                       for name in ("generated", "missing")]
            self.assertEqual(outputs, ["yes", ""] if outcome == "success" else ["", "releases 1/4"])

    def test_no_step_stores_or_uploads_an_unchecked_site(self):
        build, publish = WORKFLOW.split("\n  publish:\n")
        for job, *steps in (
            (build, "name: Generate the pages", "name: Check the generated pages", "uses: actions/cache/save@",
             "name: Check that the generated site is still current", "uses: actions/upload-artifact@"),
            (publish, "uses: actions/download-artifact@", "name: Check the downloaded site", "name: Upload to Cloudflare"),
        ):
            order = [job.index(f"\n      - {name}") for name in steps]
            self.assertEqual(order, sorted(order))
        self.assertNotRegex(WORKFLOW, r"(always|failure|cancelled)\(\)|continue-on-error", "A step must not run after a failure")
        for commit in "", "commit":
            for name in "Generate the pages", "Check the generated pages":
                part = build.partition(f"- name: {name}\n")[2]
                self.assertEqual(applies(part, {"steps.source.outputs.commit": commit}), commit != "")

    def transfer(self, artifact):
        name = step("Pack the checked site", SITE_NAME=artifact)["artifact"]
        self.assertTrue(name.startswith(artifact.rsplit("-", 1)[0] + "-"))
        self.assertTrue(name.endswith("-" + artifact.rsplit("-", 1)[1]))
        shutil.rmtree(SITE)
        SITE.mkdir()
        Path("site.tar.zst").rename(SITE / "site.tar.zst")
        return name

    def test_the_archive_must_match_before_it_is_opened(self):
        generate("releases")
        original = step("Check that the generated site is still current", COMMIT="commit",
                        GITHUB_EVENT_NAME="workflow_dispatch")["artifact"]
        artifact = self.transfer(original)
        archive = SITE / "site.tar.zst"
        archive.write_bytes(archive.read_bytes()[:-1])
        with self.assertRaises(subprocess.CalledProcessError) as failure:
            step("Check the downloaded site", ARTIFACT=artifact)
        self.assertIn("Site archive does not match the build", failure.exception.stderr)
        self.assertFalse(SITE.exists())

    def test_the_transfer_rejects_links_and_extra_files(self):
        generate("releases")
        original = step("Check that the generated site is still current", COMMIT="commit",
                        GITHUB_EVENT_NAME="workflow_dispatch")["artifact"]
        link = SITE / "other.html"
        link.symlink_to("index.html")
        with self.assertRaises(subprocess.CalledProcessError):
            step("Pack the checked site", SITE_NAME=original)
        link.unlink()
        artifact = self.transfer(original)
        write("other.html", "extra")
        with self.assertRaises(subprocess.CalledProcessError):
            step("Check the downloaded site", ARTIFACT=artifact)

    def test_only_the_checked_site_goes_online(self):
        def online(artifact):
            if SITE.is_dir():
                artifact = self.transfer(artifact)
            try:
                return step("Check the downloaded site", ARTIFACT=artifact) == {}
            except subprocess.CalledProcessError:
                return False

        for tag in "", "v0.13.0":
            generate("releases")
            write(".well-known/hidden", "hidden")
            artifact = step("Check that the generated site is still current", TAG=tag, COMMIT="commit",
                            GITHUB_EVENT_NAME="workflow_dispatch")["artifact"]
            self.assertTrue(online(artifact))
            self.assertEqual((SITE / ".well-known/hidden").read_text(), "hidden")
            page, other = SITE / "start/install/index.html", SITE / "index.html"
            for name, change in {
                "an older site": lambda: generate("releases", BUILDS["releases"] | {"/main": "v0.13.0"}),
                "another page": lambda: write("start/install/index.html", "older"),
                "a missing page": page.unlink,
                "a new page": lambda: write("new/index.html", "new"),
                "a renamed page": lambda: page.rename(page.with_name("index.htm")),
                "two swapped pages": lambda: (page.rename("page"), other.rename(page), Path("page").rename(other)),
                "nothing": lambda: shutil.rmtree(SITE),
            }.items():
                with self.subTest(name, tag=tag):
                    generate("releases")
                    write(".well-known/hidden", "hidden")
                    change()
                    self.assertFalse(online(artifact))


if __name__ == "__main__":
    unittest.main()
