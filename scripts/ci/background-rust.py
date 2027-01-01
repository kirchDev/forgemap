"""Install the pinned Rust on Windows or macOS and meanwhile answer what rust-cache asks for its key.

--install runs in the background. Everything else is a command of rust-cache. Its key
follows from the pin alone, whatever other toolchains the runner image contains.
"""

import json
import os
import re
import subprocess
import sys
import time
import tomllib
from pathlib import Path

READY = Path(os.environ["RUNNER_TEMP"], "rust-ready")
HOST = {"Windows": "x86_64-pc-windows-msvc", "macOS": "aarch64-apple-darwin"}[os.environ["RUNNER_OS"]]


def pinned():
    """The version that the key names. An exact one leaves no choice of the commit."""
    version = tomllib.loads(Path("rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        sys.exit(f"rust-toolchain.toml must pin an exact version such as 1.100.1, not {version}")
    return version


def compiler(*question):
    return subprocess.run(["rustc", *question], stdout=subprocess.PIPE, text=True, check=True).stdout


def install():
    try:
        version = pinned()
        subprocess.run(["rustup", "toolchain", "install", "--no-self-update"], check=True)
        target = os.environ.get("TARGET", HOST)
        if target != HOST:
            subprocess.run(["rustup", "target", "add", target], check=True)
    finally:
        READY.touch()
    actual = compiler("-vV")
    if not {f"release: {version}", f"host: {HOST}"} <= set(actual.splitlines()):
        sys.exit(f"The cache key names {version} for {HOST}, but this compiler is active:\n{actual}")
    # The `stable` of a runner image can be the same compiler under another name.
    # Its path alone changes the program, so only the pinned toolchain may build it.
    toolchain = Path(compiler("--print", "sysroot").strip())
    if toolchain.name != f"{version}-{HOST}":
        sys.exit(f"The pinned {version}-{HOST} is not active, but {toolchain}")


def answer(command):
    if command == ["rustc", "-vV"]:
        print(f"release: {pinned()}", f"host: {HOST}", "commit-hash: pinned", sep="\n")
    elif command == ["rustup", "toolchain", "list", "--quiet"]:
        pass
    elif command == ["cargo", "metadata", "--all-features", "--format-version", "1", "--no-deps"]:
        # rust-cache hashes the manifest of each workspace member. There is only one.
        manifest = str(Path("Cargo.toml").absolute())
        print(json.dumps({"packages": [{"name": "forgemap", "version": "0.0.0", "targets": [], "manifest_path": manifest}]}))
    else:
        # Saving a cache needs the real tools. Before Rust is there, their rustup
        # proxies would start a second installation beside the first.
        for _ in range(3000):
            if READY.exists():
                sys.exit(subprocess.run(command).returncode)
            time.sleep(0.2)
        sys.exit(f"Rust was not there in time to run {command}")


if __name__ == "__main__":
    install() if sys.argv[1:] == ["--install"] else answer(sys.argv[1:])
