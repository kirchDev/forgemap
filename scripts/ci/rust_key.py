"""Answer what rust-cache asks for its key, so that it need not wait for Rust.

The Windows jobs install the pinned toolchain while they restore the cache. Their
key follows from the pin alone, whatever else the runner image contains.
"""

import json
import subprocess
import sys
import tomllib
from pathlib import Path

command = sys.argv[1:]
if command == ["rustc", "-vV"]:
    pin = tomllib.loads(Path("rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]
    print(f"release: {pin}\nhost: x86_64-pc-windows-msvc\ncommit-hash: pinned")
elif command == ["rustup", "toolchain", "list", "--quiet"]:
    pass
elif command[:2] == ["cargo", "metadata"] and "--no-deps" in command:
    # rust-cache hashes the manifest of each workspace member. There is only one.
    manifest = str(Path("Cargo.toml").absolute())
    print(json.dumps({"packages": [{"name": "forgemap", "version": "0.0.0", "targets": [], "manifest_path": manifest}]}))
else:
    # Saving a cache needs the real answers. Rust is there by then.
    sys.exit(subprocess.run(command).returncode)
