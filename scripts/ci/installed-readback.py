"""One-off verification of v0.29.0. No registry writes, deployment or toolchain configuration."""
import hashlib
import http.server
import io
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
from urllib.parse import unquote
from urllib.request import urlopen


def digest(body):
    return hashlib.sha256(body).hexdigest()


def read(url, expected=None, limit=16000000):
    with urlopen(url, timeout=30) as response:
        assert response.status == 200 and response.url.startswith("https://")
        data = response.read(limit + 1)
    assert 0 < len(data) <= limit
    if expected:
        assert digest(data) == expected
    return data


def mark(k, then, **info):
    print("PROOF", json.dumps(dict(target=target, measurement=k, duration=round(time.monotonic() - then, 5),
                                 **info)), flush=True)
    return time.monotonic()


def command(argv, env, cwd, quiet=False):
    if quiet:
        return subprocess.check_output(argv, cwd=cwd, env=env, text=True, timeout=150).strip()
    subprocess.run(argv, cwd=cwd, env=env, timeout=150, check=True)


def check_npm(tmp):
    start = time.monotonic()
    files = {}
    for key in ["launcher", target]:
        name = "forgemap" if key == "launcher" else "@kirchdev/forgemap-" + key
        url = f"https://registry.npmjs.org/{name}/-/{name.split('/')[-1]}-{version}.tgz"
        archive = read(url, npm[key])
        with tarfile.open(fileobj=io.BytesIO(archive)) as tar:
            metadata = json.load(tar.extractfile("package/package.json"))
            assert metadata["name"] == name and metadata["version"] == version
        import base64
        sri = "sha512-" + base64.b64encode(hashlib.sha512(archive).digest()).decode()
        files[name] = (metadata, archive, sri, key)
        start = mark("download-" + key, start, sha256=digest(archive), size=len(archive))

    seen = []

    class Registry(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            path = unquote(self.path).lstrip("/")
            if path in files:
                metadata, archive, sri, key = files[path]
                dist = dict(tarball=base + key + ".tgz", integrity=sri)
                result = {"name": path, "dist-tags": {"latest": version},
                          "versions": {version: {**metadata, "dist": dist}}}
                data, kind = json.dumps(result).encode(), "application/json"
            elif path in [k + ".tgz" for _, _, _, k in files.values()]:
                data, = [blob for _, blob, _, k in files.values() if path == k + ".tgz"]
                kind = "application/octet-stream"
                seen.append(path)
            else:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    home = tmp / "local"
    home.mkdir()
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Registry) as server:
        base = f"http://127.0.0.1:{server.server_port}/"
        threading.Thread(target=server.serve_forever, daemon=True).start()
        (home / "package.json").write_text('{"private":true}')
        env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "PATHEXT", "ComSpec", "TMP", "TEMP") if k in os.environ}
        env.update(HOME=str(home), USERPROFILE=str(home), APPDATA=str(home), LOCALAPPDATA=str(home),
                   FORGEMAP_NO_UPDATE_CHECK="1", CI="true", GIT_CONFIG_NOSYSTEM="1")
        command([shutil.which("npm.cmd" if os.name == "nt" else "npm"), "install", "forgemap@" + version,
                 "--registry", base, "--no-audit", "--no-fund", "--ignore-scripts", "--no-package-lock",
                 "--include=optional", "--cache", str(home / "cache"), "--fetch-retries", "0"], env, home)
        assert sorted(seen) == sorted(["launcher.tgz", target + ".tgz"]), seen
        before = mark("npm-install", start, requests=seen)
        exe = home / "node_modules/@kirchdev" / ("forgemap-" + target) / "bin" / program
        assert digest(exe.read_bytes()) == image[target]
        launcher = home / "node_modules/.bin" / ("forgemap.cmd" if os.name == "nt" else "forgemap")
        result = command([str(launcher), "--version"], env, home, True)
        assert result == "forgemap " + version, result
        mark("npm-run", before, sha256=image[target], cli=result)
        server.shutdown()


def check_brew(tmp):
    # Use a private prefix, an existing local Homebrew checkout and a local tap of just this formula.
    start = time.monotonic()
    existing = shutil.which("brew") or "/home/linuxbrew/.linuxbrew/bin/brew"
    env = {**os.environ, "HOMEBREW_NO_AUTO_UPDATE": "1", "HOMEBREW_NO_ANALYTICS": "1",
           "HOMEBREW_NO_INSTALL_CLEANUP": "1", "HOMEBREW_NO_ENV_HINTS": "1",
           "HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK": "1", "FORGEMAP_NO_UPDATE_CHECK": "1"}
    for k in ["HOMEBREW_PREFIX", "HOMEBREW_REPOSITORY", "HOMEBREW_CELLAR"]:
        env.pop(k, None)
    root = Path(command([existing, "--repository"], env, tmp, True))
    prefix = tmp / "private"
    dest = prefix / "Homebrew"
    (tmp / "home").mkdir()
    env.update(HOME=str(tmp / "home"), HOMEBREW_CACHE=str(tmp / "cache"), HOMEBREW_LOGS=str(tmp / "logs"))
    command(["git", "clone", "--quiet", "--shared", str(root), str(dest)], env, tmp)
    portable = Path("Library/Homebrew/vendor/portable-ruby")
    if (root / portable).is_dir():
        shutil.copytree(root / portable, dest / portable, dirs_exist_ok=True, symlinks=True)
    (prefix / "bin").mkdir()
    brew = prefix / "bin/brew"
    brew.symlink_to(dest / "bin/brew")
    env["PATH"] = str(prefix / "bin") + os.pathsep + env["PATH"]
    assert Path(command([brew, "--prefix"], env, tmp, True)).resolve() == prefix.resolve()
    assert Path(command([brew, "--repository"], env, tmp, True)).resolve() == dest.resolve()
    assert Path(command([brew, "--cellar"], env, tmp, True)).resolve().is_relative_to(prefix.resolve())
    command([brew, "--version"], env, tmp)
    formula = read("https://raw.githubusercontent.com/kirchDev/homebrew-tap/"
                   "dad55e9897db0ab109ec31c5136ab72b10a054b9/Formula/forgemap.rb", formula_sha, 8192)
    tap = tmp / "tap"
    (tap / "Formula").mkdir(parents=True)
    (tap / "Formula/forgemap.rb").write_bytes(formula)
    command(["git", "init", "-q", "-b", "main"], env, tap)
    command(["git", "add", "Formula/forgemap.rb"], env, tap)
    command(["git", "-c", "user.name=CI", "-c", "user.email=ci@example.invalid", "commit", "-qm", "test: read one formula"], env, tap)
    command([brew, "tap", "forgemap/fixture", tap.as_uri()], env, tmp)
    before = mark("tap-private", start, sha256=formula_sha)
    identifier = "forgemap/fixture/forgemap"
    command([brew, "install", "--formula", identifier], env, tmp)
    before = mark("brew-install", before)
    exe = (prefix / "bin/forgemap").resolve(strict=True)
    assert exe.is_relative_to(prefix.resolve()) and digest(exe.read_bytes()) == image[target]
    result = command([exe, "--version"], env, tmp, True)
    assert result == "forgemap " + version, result
    mark("brew-run", before, sha256=image[target], cli=result)
    command([brew, "test", identifier], env, tmp)


version = "0.29.0"
npm = {
    "darwin-arm64": "454b67491fbc8ade0f148411da06c52ae25c6c1d028df22372ffef8fa24ce1e3",
    "darwin-x64": "d8b481d35d5b42bb4742281da4e04e695aeedae6e240922a60fb312d94c2be45",
    "launcher": "d2a34543494d53ffc7d93f6b91dc3abe137d589580c79c2113aac2bf72ffbfad",
    "linux-arm64": "88632f87c38fbb85a0a0cc2279a6ebdce193cec18599ebf57cbd76e802be8546",
    "linux-x64": "facd39f99ebff45bb3f86b1c977b8657d9ef0ffe2ace5735b52acb1b3d6e7303",
    "win32-x64": "c446848a336236abf83f913d1cad60dda17064357d8d13bd201e1a58f45ce705"
}
image = {
    "darwin-arm64": "54a2d200ff501cfd22640f5c8fa20d0d37458a6ba3e32486c1afabd86332b50f",
    "darwin-x64": "1a82754f2016b0271614714843ee596cf96540c0ca62643cfa4ee627cdf4d48c",
    "linux-arm64": "130024c4e577fe0f1d7b6d064dd0236db8115734676c0e8096b0190bbf43eb82",
    "linux-x64": "7afbdee7c6c962eccd3e5625cfec01be7965b9ecf38b3ca73bdfbd4b6001d28c",
    "win32-x64": "df9962769ef06c44371be124ae9eeaa1cad453e2584c3da6047836c7e92e992b"
}
formula_sha = "ac8bd2fbeb322deea0ec7dcf888022011dfd30428c2d68635dca942543b99fa6"

if __name__ == "__main__":
    target = os.environ["TARGET"]
    assert target == subprocess.check_output(["node", "-p", "process.platform+'-'+process.arch"], text=True).strip()
    print(platform.platform(), target)
    program = "forgemap.exe" if os.name == "nt" else "forgemap"
    with tempfile.TemporaryDirectory(dir=os.environ["GITHUB_WORKSPACE"]) as temp:
        {"npm": check_npm, "brew": check_brew}[sys.argv[1]](Path(temp).resolve())
