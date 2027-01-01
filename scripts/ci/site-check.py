"""Check that the generated website shows what Git says it should.

Nuxt also succeeds without its configuration, without a version or with old pages. So
nothing here asks the code of the site: the versions come from the tags, and the pages
of a version from its own Markdown files. Pass the DOCS_SOURCE of the build.
"""

import html
import io
import json
import re
import subprocess
import sys
import tarfile
from collections import Counter
from pathlib import Path

SITE = Path("apps/www/.output/public")


def git(*arguments, encoding="utf-8"):
    return subprocess.run(["git", *arguments], check=True, stdout=subprocess.PIPE, encoding=encoding).stdout


def read(address, name="index.html"):
    """Return a file in the folder of an address, or nothing if there is none."""
    path = SITE / address.strip("/") / name
    return path.read_text(encoding="utf-8") if path.is_file() else ""


def words(text):
    return re.findall(r"[^\W_]+", text)


def belongs(number, source):
    """Whether a part of the releases takes this number. Any other build takes them all."""
    part, parts = map(int, re.fullmatch(r"checkout|releases(?: (\d+)/(\d+))?", source).groups(1))
    return (number - part) % parts == 0


def versions(source):
    """Return the address, the revision and the redirected tags of each version, the default first."""
    tags = git("-c", "versionsort.suffix=-", "tag", "--list", "--sort=-version:refname")
    tags = re.findall(r"^v\d+\.\d+\.\d+(?:-.+)?$", tags, re.MULTILINE)
    if source == "checkout":
        return [("", "HEAD", []), (f"/{tags[0]}", tags[0], [])]
    lines = {}
    for tag in tags:
        # Tags before v0.10 have no docs/. From 1.0 on, a line is a major version.
        if "-" not in tag and not re.match(r"v0\.\d\.", tag):
            major, minor, _ = tag[1:].split(".")
            lines.setdefault(f"/0.{minor}.x" if major == "0" else f"/{major}.x", []).append(tag)

    def taken(tag):
        return belongs(int(tag.split(".")[1]), source)

    # Every part has the newest release. main takes the place that this leaves free.
    (_, newest), *older = lines.items()
    found = [("", newest[0], newest)]
    found += [(address, tags[0], tags) for address, tags in older if taken(tags[0])]
    return [*found, ("/main", "origin/main", [])] if taken(newest[0]) else found


def expected(shown):
    """Return the revision, the title and the Markdown of each page by its address."""
    default = shown[0][1]
    pages = {"/releases": (default, "Releases", "")}
    for release in re.findall(r"^#+ \[?(\d+\.\d+\.\d+[\w.-]*)", git("show", f"{default}:CHANGELOG.md"), re.MULTILINE):
        pages[f"/releases/v{release}"] = default, f"v{release}", ""
    for root, revision, _ in shown:
        with tarfile.open(fileobj=io.BytesIO(git("archive", revision, "docs", encoding=None))) as files:
            for file in files:
                if re.fullmatch(r"docs(?!.*/_)/.*(?<!\.draft)\.md", file.name):
                    address = root + re.sub(r"(?<=/)\d+\.|(/index)?\.md$", "", file.name.removeprefix("docs"))
                    markdown = files.extractfile(file).read().decode()
                    # A title with markup or a YAML comment looks different on the page, so it does not count.
                    title = re.search(r"""\A(?:---\n(?:.+\n)*?title:|#) +(["']?)([^][#\\<>|{}\n]+)\1$|\Z""", markdown, re.MULTILINE)[2]
                    pages[address] = revision, title, markdown
    # The landing page stands in for the first page of the default version.
    pages.pop("", None)
    return pages | {"/": (default, "", "")}


def visible(page):
    """Return the text of a page without its tags."""
    return html.unescape(re.sub(r"<(script|style)\b.*?</\1>|<[^>]*>", " ", page, flags=re.DOTALL))


def prose(markdown):
    """Return what a page shows for sure: the plain start of each paragraph.

    Code, comments and components decide on their own what they show. For example,
    a closed tab is not in the page. A later line can be part of a tag or a link."""
    hidden = r"\A---\n.*?\n---\n|<!--.*?(?:-->|\Z)|^([ \t]*(?:`{3,}|~{3,}|:{2,})).*?(?:^\1[ \t]*$|\Z)"
    markdown = re.sub(hidden, "\n\n", markdown, flags=re.DOTALL | re.MULTILINE)
    return " ".join(re.findall(r"(?:\A|\n\n)([A-Za-z][\w ,.;'’()-]*)", markdown))


def same(text, markdown):
    """Compare two files. apps/www/sources/releases/nuxt.config.ts points some links of old versions to GitHub."""
    links = r"https://github\.com/kirchDev/forgemap/blob/[^/\s]+/|(\.\./)+"
    return re.sub(links, "", text) == re.sub(links, "", markdown)


def drawn(card, source):
    """Whether a part draws this card of the newest release, see drawsCard in apps/www/sources/parts.ts."""
    byte = re.fullmatch(r"/_og/s/o_[0-9a-f]{14}([0-9a-f]{2})\.png", card)
    return not byte or belongs(int(byte[1], 16), source)


def fault(page, address, title, markdown, build, listed):
    """Return what is wrong with a page, or nothing."""
    if not page:
        return "has no page"
    if not (heading := re.search(r"<h1\b[^>]*>(.*?)</h1>", page, re.DOTALL)):
        return "only redirects or shows an error"
    if address not in listed:
        return "is not in the manifest"
    # Each build ID in the page and each link to its data has to be its own.
    builds = {*re.findall(r'buildId:"([^"]*)', page)}
    links = {*re.findall(r'="(/[^"\s]*|)/_payload\.json\?_b=([^"]*)', page)}
    if (builds, links) != ({build}, {(address.rstrip("/"), build)}):
        return "comes from another build or address"
    try:
        payload = json.loads(read(address, "_payload.json"))
        if payload[payload[0]["buildId"]] != build:
            raise ValueError
    except (IndexError, KeyError, TypeError, ValueError):
        return "has no data of this build"
    heading = visible(heading[1]).strip()
    if title and words(title) != words(heading):
        return f"has the title {heading!r} instead of {title!r}"
    # The button that copies a page brings its Markdown along, as it was written.
    texts = [payload[entry["rawbody"]] for entry in payload if isinstance(entry, dict) and "rawbody" in entry]
    if markdown and not any(same(text, markdown) for text in texts):
        return "shows another text than Git"
    # The page itself could still be empty. The menus have some of these words too, but
    # not three quarters. The rest leaves room for markup that prose() does not know.
    wanted = set(words(prose(markdown)))
    if len(wanted - set(words(visible(page)))) > len(wanted) / 4:
        return "does not show its text"
    return None


def problems(source):
    """Yield everything that is wrong with the site."""
    if not Path("apps/www/nuxt.config.ts").is_file():
        yield "apps/www/nuxt.config.ts is missing"
    try:
        latest = json.loads(read("_nuxt/builds", "latest.json"))
        build, time = latest["id"], latest["timestamp"]
        manifest = json.loads(read("_nuxt/builds/meta", f"{build}.json"))
        listed = Counter(manifest["prerendered"])
        if (manifest["id"], manifest["timestamp"]) != (build, time):
            raise ValueError
    except (KeyError, TypeError, ValueError):
        yield f"{SITE} has no build ID with a manifest of its own"
        return

    shown, needed = versions(source), {}
    pages, default, roots = expected(shown), shown[0][1], [root for root, *_ in shown]
    for address, (revision, title, markdown) in sorted(pages.items()):
        name, page = f"{revision}: {address}", read(address)
        overview = address not in roots and re.search(r"^::page-cards\b.*\n::\s*\Z", markdown, re.MULTILINE)
        if overview and address not in listed:
            # It would only list the pages of its folder, so the site opens the first of them.
            target = re.search(r'url=([^"]+)"', page)
            if not target or target[1] not in listed or not target[1].startswith(f"{address}/"):
                yield f"{name} does not lead to a page of its folder"
        elif wrong := fault(page, address, title, markdown, build, listed):
            yield f"{name} {wrong}"
        files = [file for name in ("href", "src") for file in re.findall(rf'{name}="(/(?!/)[^"#?]*)', page)]
        # The parts share the cards of the newest release, so each one lacks some of them.
        cards = re.findall(r'content="https://[^/"]+(/_og/[^"]*)', page)
        files += [card for card in cards if revision != default or drawn(card, source)]
        for file in files:
            needed.setdefault(file, name)
    for address, count in listed.items():
        if address not in pages:
            yield f"{address} is in the manifest, but no version has this page"
        elif count > 1:
            yield f"{address} is in the manifest {count} times"

    version = f"v{json.loads(git('show', f'{default}:package.json'))['version']}"
    if version not in read("/"):
        yield f"{default}: / does not name {version}"
    rules = [(f"/{tag} {root or '/'} 301", f"/{tag}/* {root}/:splat 301") for root, _, tags in shown for tag in tags]
    rules, found = Counter(sum(rules, ())), Counter(read("", "_redirects").splitlines())
    # Only the first rule for an address counts, so there must be no other one.
    for rule in rules - found:
        yield f"_redirects lacks {rule!r}"
    for rule in found - rules:
        yield f"_redirects also has {rule!r}"

    for script in SITE.glob("_nuxt/*.js"):
        text = script.read_text(encoding="utf-8")
        files = re.findall(r"""\b(?:from|import)\s*\(?\s*["'`]\./([\w.-]+)["'`]""", text)
        files += re.findall(r"""\bURL\(\s*["'`]([\w.-]+)["'`]\s*,\s*import\.meta\.url""", text)
        # The search of each version loads its pages from a file of its own.
        for file in [f"/_nuxt/{file}" for file in files] + re.findall(r"/__nuxt_content/\w+/sql_dump\.txt", text):
            needed.setdefault(file, script.name)
    for file, name in needed.items():
        path = SITE / file.strip("/")
        if not path.is_file() and not (path / "index.html").is_file():
            yield f"{name} needs {file}, which is missing"
    for path in SITE.rglob("*"):
        if path.is_file() and not path.stat().st_size:
            yield f"/{path.relative_to(SITE)} is empty"
    print(f"Compared {len(listed)} pages of {len(shown)} versions with Git")


def main():
    source = sys.argv[1]
    found = list(problems(source))
    if found:
        # Nuxt asks GitHub for main and the tags. They may be newer than this checkout.
        before = git("show-ref")
        subprocess.run(["git", "fetch", "--quiet", "--tags", "origin"])
        if git("show-ref") != before:
            found = list(problems(source))
    if found:
        print(*found[:10], sep="\n")
        more = f", and {len(found) - 1} more" if len(found) > 1 else ""
        print(f"::error::The website ({source}) is not what Git says. {found[0]}{more}.")
        sys.exit(1)


if __name__ == "__main__":
    main()
