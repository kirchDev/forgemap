"""On a lockfile change, keep only the crates common to both revisions."""

import os
import shutil
import subprocess
import tomllib
from pathlib import Path


def crates(lock):
    return {
        (package["name"], package["version"], package["checksum"])
        for package in tomllib.loads(lock)["package"]
        if package.get("source") == "registry+https://github.com/rust-lang/crates.io-index"
    }


def prune(sources, before, after):
    common = crates(before) & crates(after)
    keep = {f"{name}-{version}" for name, version, _ in common}
    for path in sources.glob("*/*"):
        # The -sys directories belong to rust-cache. It restores them separately.
        if "-sys-" in path.name:
            continue
        if path.parent.name.startswith("index.crates.io-") and path.name in keep:
            continue
        shutil.rmtree(path)


if __name__ == "__main__":
    prune(
        Path(os.environ["CARGO_HOME"], "registry/src"),
        subprocess.check_output(["git", "show", "HEAD^1:Cargo.lock"], encoding="utf-8"),
        Path("Cargo.lock").read_text(encoding="utf-8"),
    )
