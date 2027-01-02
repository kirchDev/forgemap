"""Reuse parsed documents from release tags. Never restore a database or generated pages."""

import hashlib
import json
import os
import re
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path

SITE = Path("apps/www")
DATABASE = SITE / ".data/content/contents.sqlite"
TABLE = 'CREATE TABLE _development_cache (id TEXT PRIMARY KEY, "checksum" VARCHAR, "value" VARCHAR, "__hash__" TEXT UNIQUE)'
VERSION = "__DATABASE_VERSION__"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def key():
    """Name the parser, including project hooks that Content's file checksum does not see."""
    files = subprocess.check_output([
        "git", "ls-files", "-s", "--", "apps/www", ".nvmrc", "scripts/ci/site-content.py", ".github/workflows/site.yml",
    ])
    tags = subprocess.check_output(["git", "for-each-ref", "--sort=refname", "--format=%(objectname) %(refname)", "refs/tags"])
    node = subprocess.check_output(["node", "--version"])
    return f"tagged-docs-v1-{os.environ['RUNNER_OS']}-{os.environ['RUNNER_ARCH']}-{digest(files + tags + node)}-"


def tagged(name):
    """Exclude the moving main branch, generated release notes and every other collection."""
    return name == VERSION or re.fullmatch(r"docs(?:_\d+(?:_\d+)?_x)?/.+", name)


def save(path):
    # Content stores more than the parse cache here. Only this table's values travel.
    with sqlite3.connect(f"file:{DATABASE}?mode=ro", uri=True) as db:
        if db.execute("SELECT sql FROM sqlite_master WHERE name='_development_cache'").fetchone() != (TABLE,):
            raise ValueError("Unknown Content schema")
        rows = [r for r in db.execute("SELECT id, value, checksum, __hash__ FROM _development_cache ORDER BY id")
                if tagged(r[0])]
    if len(rows) < 2 or rows[0][0] != VERSION:
        raise ValueError("Missing parsed documents")
    data = json.dumps(rows, separators=(",", ":"), ensure_ascii=False).encode()
    path.write_bytes(data)
    return key() + digest(data)


def restore(path, matched):
    if not matched or DATABASE.exists():
        return False
    data = path.read_bytes()
    if matched != key() + digest(data):
        raise ValueError("Wrong tagged documents")
    rows = json.loads(data)
    if len(rows) < 2 or rows[0][0] != VERSION or not all(tagged(name) for name, *_ in rows):
        raise ValueError("Wrong collection")
    DATABASE.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=DATABASE.parent) as temp:
        target = Path(temp, DATABASE.name)
        with sqlite3.connect(target) as db:
            db.execute(TABLE)
            db.executemany("INSERT INTO _development_cache (id, value, checksum, __hash__) VALUES (?, ?, ?, ?)", rows)
        db.close()
        target.rename(DATABASE)
    return True


def main():
    path = Path(os.environ["RUNNER_TEMP"], "tagged-docs.json")
    if os.environ.get("DOCS_SOURCE") != "releases":
        return
    try:
        if sys.argv[1] == "key":
            print(f"prefix={key()}")
        elif sys.argv[1] == "restore":
            if restore(path, os.environ.get("MATCHED_KEY")):
                print("restored=yes")
        elif sys.argv[1] == "save":
            print(f"key={save(path)}")
        else:
            sys.exit("Expected key, restore or save")
    except (OSError, sqlite3.Error, subprocess.CalledProcessError, ValueError, TypeError, IndexError):
        print("::warning::Ignoring incompatible tagged documents", file=sys.stderr)


if __name__ == "__main__":
    main()
