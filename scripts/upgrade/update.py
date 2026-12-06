"""Exercise the native update contract in a disposable HOME, using only loopback.

Pass --s0 with the published 0.14.0 npm tarball for the cross-version check.
Pass --s0-deps with the node_modules installed from the historical S0 lockfile.
"""
import argparse
import base64
import collections
import concurrent.futures
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import pty
import select
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import tomllib
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[2]
S0 = "sha512-t+y9ugQruTZy4ZbDBCmZtbELMAcmc6pzeMeCRpuHc9SbcamWevolsPO2Cyn52sOMuhzmZYXkx/pNZQwxGz2ipQ=="
CURRENT = "0.15.0"
NEW = "0.16.0"


def integrity(data):
    return "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()


def run(args, env=None, code=0, **kwargs):
    out = subprocess.run(args, env=env, text=True, capture_output=True, timeout=180, **kwargs)
    assert out.returncode == code, (args, out.returncode, out.stdout, out.stderr)
    return out


class Registry:
    def __init__(self):
        self.routes = {}
        self.redirects = {}
        self.requests = collections.Counter()
        registry = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                path = unquote(self.path)
                registry.requests[path] += 1
                if path in registry.redirects:
                    self.send_response(302)
                    self.send_header("Location", registry.redirects[path])
                    self.end_headers()
                    return
                body = registry.routes.get(path)
                self.send_response(200 if body is not None else 404)
                if isinstance(body, dict):
                    body = json.dumps(body).encode()
                    self.send_header("Content-Type", "application/json")
                body = body or b""
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        self.thread = threading.Thread(target=self.server.serve_forever)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.server.shutdown()
        self.thread.join()
        self.server.server_close()

    def package(self, path):
        with tarfile.open(path) as archive:
            pkg = json.load(archive.extractfile("package/package.json"))
        name, version = pkg["name"], pkg["version"]
        data = path.read_bytes()
        asset = "/tarballs/" + path.name
        self.routes[asset] = data
        pkg["dist"] = {"tarball": self.url + asset, "integrity": integrity(data)}
        self.routes["/" + name] = {"name": name, "dist-tags": {"latest": version}, "versions": {version: pkg}}
        self.routes["/" + name + "/latest"] = pkg


def archive(path, binary):
    with tarfile.open(path, "w:gz", compresslevel=1) as tar:
        info = tarfile.TarInfo("forgemap")
        info.size, info.mode = len(binary), 0o755
        tar.addfile(info, io.BytesIO(binary))


def stage(root, registry, coverage_binary=None):
    """Build the host Rust package with a disposable trust anchor and stage via #150."""
    source = root / "source"
    source.mkdir()
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "build.rs", "LICENSE",
                 "README.md", "package.json", "forgemap.schema.json", "install.sh"):
        shutil.copy(ROOT / name, source / name)
    for name in ("src", "shell", "benches", "npm", "scripts/distribution"):
        shutil.copytree(ROOT / name, source / name)
    key = root / "fixture.key"
    run(["minisign", "-G", "-W", "-p", source / "minisign.pub", "-s", key])
    pub = (source / "minisign.pub").read_text().splitlines()[1]
    old = (ROOT / "minisign.pub").read_text().splitlines()[1]
    cargo = source / "Cargo.toml"
    original = tomllib.loads(cargo.read_text())["package"]["version"]
    cargo.write_text(cargo.read_text().replace(f'version = "{original}"', f'version = "{CURRENT}"', 1).replace(old, pub))
    lock = source / "Cargo.lock"
    lock.write_text(lock.read_text().replace(f'name = "forgemap"\nversion = "{original}"', f'name = "forgemap"\nversion = "{CURRENT}"'))
    installer = source / "install.sh"
    installer.write_text(installer.read_text().replace(old, pub))
    pkg = source / "package.json"
    pkg.write_text(json.dumps(dict(json.loads(pkg.read_text()), version=CURRENT)))
    (source / ".release-please-manifest.json").write_text(json.dumps({".": CURRENT}))
    target = Path(os.environ.get("CARGO_TARGET_DIR", source / "target")).resolve()
    build_env = os.environ.copy()
    profile = "release"
    if coverage_binary:
        # Keep the instrumented binary for llvm-cov after the fixture is removed.
        # Attribute its disposable build paths to the checked-out sources.
        profile = "dev"
        build_env["RUSTFLAGS"] = build_env.get("RUSTFLAGS", "") + f" --remap-path-prefix={source}={ROOT}"
    run(["cargo", "build", "--locked", "--profile", profile, "--target-dir", target], cwd=source, env=build_env)
    executable = target / ("debug" if coverage_binary else "release") / "forgemap"
    if coverage_binary:
        shutil.copyfile(executable, coverage_binary)
    binary = executable.read_bytes()
    platform = run(["node", "-p", "process.platform+'-'+process.arch"]).stdout.strip()
    host = {"linux-x64": "x86_64-unknown-linux-musl", "linux-arm64": "aarch64-unknown-linux-musl",
            "darwin-x64": "x86_64-apple-darwin", "darwin-arm64": "aarch64-apple-darwin"}[platform]
    assets = root / "stage"
    assets.mkdir()
    for arch in ("aarch64", "x86_64"):
        for os_name in ("unknown-linux-musl", "apple-darwin"):
            triple = arch + "-" + os_name
            archive(assets / f"forgemap-{triple}.tar.gz", binary if triple == host else b"fixture")
    (assets / f"forgemap-{CURRENT}.crate").write_bytes(b"fixture")
    for action in (["prepare"], ["sign", key], ["verify"]):
        run([sys.executable, source / "scripts/distribution/stage.py", action[0], "v" + CURRENT, assets, *action[1:]])
    for pkg in assets.glob("*.tgz"):
        registry.package(pkg)
    return binary, host, key


def signed_update(root, registry, host, key, version=NEW, reported=None):
    """Serve release-shaped files for replacement and refusal checks."""
    name = f"forgemap-{host}.tar.gz"
    archive(root / name, f"#!/bin/sh\necho 'forgemap {reported or version}'\n".encode())
    sums = root / "SHA256SUMS"
    sums.write_text(hashlib.sha256((root / name).read_bytes()).hexdigest() + "  " + name + "\n")
    for file in [root / name, sums]:
        comment = f"forgemap tag=v{version} file={file.name} sha256={hashlib.sha256(file.read_bytes()).hexdigest()}"
        sig = str(file) + ".sig"
        run(["minisign", "-S", "-s", key, "-m", file, "-x", sig, "-t", comment])
        for asset in (file, Path(sig)):
            registry.routes[f"/assets/v{version}/{asset.name}"] = asset.read_bytes()
    registry.routes["/releases/latest"] = {"tag_name": "v" + version}
    return f"/assets/v{version}/{name}"


def tty(argv, env, choices=None, code=0):
    """Attach stderr to a PTY and drive dialoguer only after its menu is visible."""
    master, slave = pty.openpty()
    try:
        p = subprocess.Popen(argv, env=env, stdin=slave, stderr=slave, stdout=slave)
        os.close(slave)
        data = b""
        end = time.monotonic() + 10
        while time.monotonic() < end:
            if select.select([master], [], [], 0.1)[0]:
                try:
                    data += os.read(master, 8192)
                except OSError:
                    break
            if choices and b"Cancel" in data:
                os.write(master, choices)
                choices = None
        if p.poll() is None and time.monotonic() >= end:
            p.kill()
        status = p.wait(timeout=2)
        assert status == code, (argv, status, data[-1500:])
        return data.decode().replace("\r", "")
    finally:
        os.close(master)


def until(fn):
    for _ in range(150):
        if fn():
            return
        time.sleep(0.02)
    raise AssertionError("timed out waiting for detached worker")


def base_env(root, registry):
    home = root / "home"
    home.mkdir()
    # Do not inherit the caller's manager homes, rc files, CI or repository config.
    return dict({k: os.environ[k] for k in ("LLVM_PROFILE_FILE",) if k in os.environ},
                PATH=os.environ["PATH"], HOME=str(home), TERM="xterm",
                XDG_CACHE_HOME=str(root / "cache"), FORGEMAP_REGISTRY=registry.url,
                FORGEMAP_API_URL=registry.url, FORGEMAP_DOWNLOAD_URL=registry.url + "/assets",
                npm_config_prefix=str(root / "global"), npm_config_registry=registry.url,
                npm_config_cache=str(root / "npm-cache"), npm_config_audit="false",
                npm_config_fund="false", npm_config_fetch_retries="0", npm_config_ignore_scripts="true")


def standalone(root, env, registry, binary, host, key):
    exe = Path(env["HOME"]) / ".local/bin/forgemap"
    exe.parent.mkdir(parents=True)
    exe.write_bytes(binary)
    exe.chmod(0o755)
    cmd = [exe, "self-update"]
    asset = signed_update(root, registry, host, key)
    assert json.loads(run(cmd + ["--json"], env, 1).stdout)["install"]["kind"] == "curl"
    custom = root / "custom bin/forgemap"
    custom.parent.mkdir()
    shutil.copy(exe, custom)
    assert json.loads(run([custom, "self-update", "--json"], env, 1).stdout)["install"]["kind"] == "unknown"
    receipt = custom.parent / ".forgemap-standalone"
    os.link(custom, receipt)
    run([custom, "self-update", "--yes"], env)
    assert custom.samefile(receipt)
    assert run([custom, "--version"], env).stdout.strip() == "forgemap " + NEW
    before = exe.stat().st_ino
    for path in (asset, asset + ".sig", f"/assets/v{NEW}/SHA256SUMS", f"/assets/v{NEW}/SHA256SUMS.sig"):
        original = registry.routes[path]
        registry.routes[path] = b"corrupt"
        run(cmd + ["--yes"], env, 1)
        assert exe.stat().st_ino == before
        registry.routes[path] = original
    # Both signatures may verify and still belong to another tag.
    sig = root / "SHA256SUMS.sig"
    run(["minisign", "-S", "-s", key, "-m", root / "SHA256SUMS", "-x", sig,
         "-t", "forgemap tag=v0.1.0 file=SHA256SUMS sha256=" + hashlib.sha256((root / "SHA256SUMS").read_bytes()).hexdigest()])
    registry.routes[f"/assets/v{NEW}/SHA256SUMS.sig"] = sig.read_bytes()
    assert "another release" in run(cmd + ["--yes"], env, 1).stderr
    assert exe.stat().st_ino == before
    signed_update(root, registry, host, key, reported="0.0.1")
    run(cmd + ["--yes"], env, 1)
    assert exe.stat().st_ino == before
    signed_update(root, registry, host, key)
    run(cmd + ["--yes"], env)
    assert exe.stat().st_ino != before and run([exe, "--version"], env).stdout.strip() == "forgemap " + NEW
    exe.write_bytes(binary)
    signed_update(root, registry, host, key, "0.14.0")
    run(cmd + ["--yes"], env)
    assert run([exe, "--version"], env).stdout.strip() == "forgemap " + CURRENT
    run(cmd + ["--yes", "--force"], env)
    assert run([exe, "--version"], env).stdout.strip() == "forgemap 0.14.0"
    exe.unlink()


def cargo_update(root, env, registry, binary):
    """Check Cargo ownership, metadata redirects, and the manager's postcondition."""
    cargo_home = root / "cargo-install"
    tools = cargo_home / "bin"
    tools.mkdir(parents=True)
    exe = tools / "forgemap"
    exe.write_bytes(binary)
    exe.chmod(0o755)
    cmd = [exe, "self-update"]
    env = dict(env, CARGO_HOME=str(cargo_home), PATH=str(tools) + ":" + env["PATH"])

    endpoint = "/releases/latest"
    registry.redirects[endpoint] = "/mirror/current"
    registry.routes["/mirror/current"] = {"tag_name": "v" + CURRENT}
    assert "up to date" in run(cmd + ["--check"], env).stdout
    assert registry.requests["/mirror/current"] > 0
    for invalid, message in [(b"offline", "sent no JSON"), ({}, "named no tag"),
                             ({"tag_name": "nightly"}, "no release tag")]:
        registry.routes["/mirror/current"] = invalid
        result = json.loads(run(cmd + ["--json"], env, 1).stdout)
        assert result["install"]["kind"] == "cargo" and message in result["error"]
        assert run([exe, "--version"], env).stdout.strip() == "forgemap " + CURRENT
    registry.redirects["/mirror/current"] = endpoint
    assert "redirected too often" in run(cmd + ["--check"], env, 1).stderr
    registry.redirects.clear()

    registry.routes[endpoint] = {"tag_name": "v" + NEW}
    report = json.loads(run(cmd + ["--json"], env, 1).stdout)
    assert report["command"] == "cargo install --locked forgemap@" + NEW
    assert run(cmd + ["--print"], env).stdout.strip() == report["command"]
    # Model both a failed Cargo invocation and an exact-version install. Only
    # the fixture owns this prefix; it never consults the real Cargo registry.
    manager = tools / "cargo"
    manager.write_text("#!/bin/sh\nexit 19\n")
    manager.chmod(0o755)
    run(cmd + ["--yes"], env, 19)
    assert run([exe, "--version"], env).stdout.strip() == "forgemap " + CURRENT
    replacement = root / "cargo-replacement"
    replacement.write_text("#!/bin/sh\necho 'forgemap " + NEW + "'\n")
    replacement.chmod(0o755)
    manager.write_text('#!/bin/sh\nprintf "%s\\n" "$@" > "$HOME/cargo-argv"\n'
                       'mv "$REPLACEMENT" "$CARGO_HOME/bin/forgemap"\n')
    result = run(cmd + ["--yes"], dict(env, REPLACEMENT=str(replacement)))
    assert "Updated forgemap to v" + NEW in result.stdout
    assert (Path(env["HOME"]) / "cargo-argv").read_text().splitlines() == ["install", "--locked", "forgemap@" + NEW]


def install_managed(prefix, env, registry, s0, s0_deps):
    entry = prefix / "bin/forgemap"
    cache = Path(env["XDG_CACHE_HOME"]) / "forgemap/update-check.json"
    if s0:
        data = s0.read_bytes()
        assert integrity(data) == S0, "S0 must be the exact npm 0.14.0 tarball"
        wrapper = prefix / "lib/node_modules/forgemap"
        wrapper.mkdir(parents=True)
        with tarfile.open(s0) as tar:
            tar.extractall(wrapper.parent / "unpacked", filter="data")
        for file in (wrapper.parent / "unpacked/package").iterdir():
            file.rename(wrapper / file.name)
        (wrapper / "node_modules").symlink_to(s0_deps.resolve(strict=True))
        entry.parent.mkdir()
        entry.symlink_to(wrapper / "dist/bin/forgemap.mjs")
        assert run([entry, "--version"], env).stdout.strip() == "0.14.0"
        cache.unlink(missing_ok=True)
        marker = cache.with_name("update-check.attempt")
        marker.unlink(missing_ok=True)
        tty([entry, "shell-init", "bash"], env)
        until(lambda: cache.exists())
        s0_cache = json.loads(cache.read_text())
        assert (s0_cache["source"], s0_cache["latest"], s0_cache["lastNotifiedAt"]) == ("npm", CURRENT, 0)
        cmd = [entry, "self-update"]
        assert json.loads(run(cmd + ["--json"], env, 1).stdout)["latest"] == CURRENT
        # The published S0 launcher invokes real npm, which reads the fixture registry.
        run(cmd + ["--yes"], env)
        assert json.loads(cache.read_text()) == s0_cache
        print("Published S0 0.14.0 → staged native 0.15.0 via actual npm; S0 cache preserved.", flush=True)
    else:
        run(["npm", "install", "-g", "forgemap@" + CURRENT], env)
    assert run([entry, "--version"], env).stdout.strip() == "forgemap " + CURRENT
    return entry, cache


def manager_layouts(root, env, registry):
    installed = Path(env["npm_config_prefix"]) / "lib/node_modules"
    registry.routes["/forgemap/latest"] = {"version": NEW}
    registry.routes["/releases/latest"] = {"tag_name": "v99.0.0"}
    layouts = [
        ("pnpm/global/v11/gen", "pnpm-global", "pnpm add -g"),
        (".bun/install/global", "bun-global", "bun add -g"),
        ("yarn/global", "yarn-global", "yarn global add"),
        (".volta/tools/image/packages/forgemap/lib", "volta", "volta install"),
        ("store/v11/links/hash", "unknown", None),
        ("project", "project", None),
        ("_npx/hash", "ephemeral", None),
    ]
    for directory, kind, cmd in layouts:
        modules = root / directory / "node_modules"
        shutil.copytree(installed, modules, symlinks=True)
        launcher = modules / "forgemap/bin/forgemap.mjs"
        out = run([launcher, "self-update", "--json"], env, 1)
        data = json.loads(out.stdout)
        assert data["install"]["kind"] == kind, (kind, data)
        if cmd:
            assert data["command"] == f"{cmd} forgemap@{NEW}" and data["latest"] == NEW
        else:
            assert data["blocked"] and data["command"] is None and data["latest"] == "99.0.0"
        if kind == "pnpm-global":
            tools = root / "pnpm-bin"
            tools.mkdir()
            pm = tools / "pnpm"
            pm.write_text('#!/bin/sh\ncase "$1" in root) echo "$FIXTURE_MODULES";; add) printf "%s\\n" "$@" > "$HOME/pnpm-argv";; esac\n')
            pm.chmod(0o755)
            fixture = dict(env, PATH=str(tools) + ":" + env["PATH"], FIXTURE_MODULES=str(modules))
            result = run([launcher, "self-update", "--yes"], fixture, 1)
            assert "minimumReleaseAge" in result.stderr and NEW in result.stderr and CURRENT in result.stderr
            assert (Path(env["HOME"]) / "pnpm-argv").read_text().splitlines() == ["add", "-g", "forgemap@" + NEW]


def notices(entry, cache, env, registry):
    registry.routes["/forgemap/latest"] = {"version": NEW}
    marker = cache.with_name("update-check.attempt")
    marker.unlink(missing_ok=True)
    cache.parent.mkdir(parents=True, exist_ok=True)
    entry_args = [entry, "shell-init", "bash"]
    # Eligible commands must respect S0's recent check, even across a binary switch.
    if cache.exists() and json.loads(cache.read_text())["source"] == "npm":
        before = registry.requests.copy()
        tty(entry_args, env)
        assert registry.requests == before
    cache.write_text('{"source":"github","latest":"wrong","checkedAt":0,"lastNotifiedAt":0}')
    before = registry.requests["/forgemap/latest"]
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        output = list(pool.map(lambda _: tty(entry_args, env), range(4)))
    assert all("is available" not in msg for msg in output)
    until(lambda: json.loads(cache.read_text()).get("latest") == NEW)
    assert registry.requests["/forgemap/latest"] == before + 1
    cached = json.loads(cache.read_text())
    assert set(cached) == {"latest","source","checkedAt","lastNotifiedAt"} and cached["source"] == "npm"
    assert abs(time.time() - cached["checkedAt"]) < 5
    literal = f"ℹ forgemap {NEW} is available (you have {CURRENT}). Run npm install -g forgemap@{NEW}"
    for arg in (["shell-init", "bash"], ["completion", "bash"], ["info", "--json"]):
        assert literal not in tty([entry, *arg], env)
    for opt in ("FORGEMAP_NO_UPDATE_CHECK","NO_UPDATE_NOTIFIER","CI"):
        assert literal not in tty([entry, "info"], dict(env, **{opt:"1"}))
    assert literal not in run([entry, "info"], env).stderr
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        texts = list(pool.map(lambda _: tty([entry, "info"], env), range(4)))
    assert sum(text.count(literal) for text in texts) == 1, texts
    before = registry.requests.copy()
    assert run([entry, "self-update", "--print"], env).stdout.strip() == "npm install -g forgemap@" + NEW
    assert registry.requests == before
    cache.unlink()
    marker.unlink()
    for opt in ("FORGEMAP_NO_UPDATE_CHECK", "NO_UPDATE_NOTIFIER", "CI"):
        tty(entry_args, dict(env, **{opt: "1"}))
    run(entry_args, env)
    tty([entry, "info", "--json"], env)
    tty([entry, "--version"], env)
    assert not marker.exists() and registry.requests == before
    del registry.routes["/forgemap/latest"]
    tty(entry_args, env)
    until(lambda: registry.requests["/forgemap/latest"] == before["/forgemap/latest"] + 1)
    tty(entry_args, env)
    assert not cache.exists() and registry.requests["/forgemap/latest"] == before["/forgemap/latest"] + 1
    registry.routes["/forgemap/latest"] = {"version": NEW}


def managed(root, entry, env, registry, host, key):
    cmd = [entry, "self-update"]
    # A fixture manager accepts the exact argument but leaves the old package installed.
    tools = root / "manager"
    tools.mkdir()
    npm = tools / "npm"
    npm.write_text('#!/bin/sh\ncase "$1" in root) echo "$npm_config_prefix/lib/node_modules";; install) printf "%s\\n" "$@" > "$HOME/argv";; uninstall) exit 7;; esac\n')
    npm.chmod(0o755)
    env = dict(env, PATH=str(tools) + ":" + env["PATH"])
    run(cmd, env, 1)
    assert not (Path(env["HOME"]) / "argv").exists()
    assert "minimumReleaseAge" in run(cmd + ["--yes"], env, 1).stderr
    assert (Path(env["HOME"]) / "argv").read_text().splitlines() == ["install", "-g", "forgemap@" + NEW]
    signed_update(root, registry, host, key)
    registry.routes["/releases/latest"] = {"tag_name": "v99.0.0"}
    dest = Path(env["HOME"]) / ".local/bin/forgemap"
    env["PATH"] = str(dest.parent) + ":" + env["PATH"]
    # Default is Cancel. Up twice selects the standalone path.
    switch = b"kk\n"
    tty(cmd, env, b"\n")
    assert not dest.exists()
    sig = registry.routes.pop(f"/assets/v{NEW}/SHA256SUMS.sig")
    tty(cmd, env, switch, 1)
    assert not dest.exists() and entry.exists()
    registry.routes[f"/assets/v{NEW}/SHA256SUMS.sig"] = sig
    msg = tty(cmd, env, switch, 1)
    assert "Removal failed" in msg and entry.exists()
    assert run([dest, "--version"], env).stdout.strip() == "forgemap " + NEW
    # Retry a partial switch using real npm and verify the manager's package is gone.
    env["PATH"] = env["PATH"].replace(str(tools) + ":", "")
    tty(cmd, env, switch)
    assert not entry.exists() and dest.exists()
    print("Signed replacement, refusals, exact manager argv, release-age mismatch, switch and retry passed.", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--s0", type=Path)
    parser.add_argument("--s0-deps", type=Path, help="node_modules installed from the v0.14.0 lockfile")
    parser.add_argument("--coverage-binary", type=Path, help="retain the instrumented update fixture for llvm-cov")
    args = parser.parse_args()
    if bool(args.s0) != bool(args.s0_deps):
        parser.error("--s0 and --s0-deps must be supplied together")
    with tempfile.TemporaryDirectory() as work, Registry() as registry:
        root = Path(work)
        env = base_env(root, registry)
        binary, host, key = stage(root, registry, args.coverage_binary)
        cargo_update(root, env, registry, binary)
        standalone(root, env, registry, binary, host, key)
        prefix = Path(env["npm_config_prefix"])
        env["PATH"] = str(prefix / "bin") + ":" + env["PATH"]
        entry, cache = install_managed(prefix, env, registry, args.s0, args.s0_deps)
        notices(entry, cache, env, registry)
        manager_layouts(root, env, registry)
        managed(root, entry, env, registry, host, key)


if __name__ == "__main__":
    main()
