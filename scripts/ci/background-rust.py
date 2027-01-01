"""Install the pinned Rust on Windows or macOS and meanwhile answer what rust-cache asks for its key.

--install runs in the background. --check also works on Linux and fails unless the pinned
Rust is the active one. Everything else is a command of rust-cache. Its key follows from
the pin alone, whatever other toolchains the runner image contains.
"""

import json
import os
import platform
import re
import subprocess
import sys
import time
import tomllib
from pathlib import Path

READY = Path(os.environ["RUNNER_TEMP"], "rust-ready")
HOST = {"Windows": "x86_64-pc-windows-msvc", "macOS": "aarch64-apple-darwin",
        "Linux": f"{platform.machine()}-unknown-linux-gnu"}[os.environ["RUNNER_OS"]]


def pinned():
    """The version that the key names. An exact one leaves no choice of the commit."""
    version = tomllib.loads(Path("rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        sys.exit(f"rust-toolchain.toml must pin an exact version such as 1.100.1, not {version}")
    return version


def rustc(*question):
    return subprocess.run(["rustc", *question], stdout=subprocess.PIPE, text=True, check=True).stdout.strip()


def check():
    """The `stable` of a runner image can be the same compiler under another name.

    It builds the same code. But macOS programs get an ID that depends on the path of the
    compiler, and a release has to be reproducible. So the name has to be right as well.
    """
    version, compiler, path = pinned(), rustc("-vV"), rustc("--print", "sysroot")
    if (not {f"release: {version}", f"host: {HOST}"} <= set(compiler.splitlines())
            or Path(path).name != f"{version}-{HOST}"):
        sys.exit(f"Only the pinned {version}-{HOST} may build, but {path} is active:\n{compiler}")


def rustup(*command):
    """Replace a connection after ten silent seconds.

    Otherwise a connection that never opens holds rustup until the system gives up, and macOS
    takes 75 seconds for that. rustup repeats a download only once. So up to two more tries
    follow, with the patience that rustup has on its own.
    """
    for limit in ({"RUSTUP_DOWNLOAD_TIMEOUT": "10"}, {}, {}):
        if subprocess.run(["rustup", *command], env={**os.environ, **limit}).returncode == 0:
            return
    sys.exit(f"rustup {' '.join(command)} failed three times")


def install():
    try:
        pinned()
        rustup("toolchain", "install", "--no-self-update")
        target = os.environ.get("TARGET", HOST)
        if target != HOST:
            rustup("target", "add", target)
    finally:
        READY.touch()
    check()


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
    if sys.argv[1:] == ["--install"]:
        install()
    elif sys.argv[1:] == ["--check"]:
        check()
    else:
        answer(sys.argv[1:])
