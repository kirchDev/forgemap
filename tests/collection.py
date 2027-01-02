"""Public CLI workflows against isolated local Git repositories and tool doubles."""

import contextlib
import ctypes
import functools
import json
import os
import re
import shutil
import signal
import sqlite3
import sys
from pathlib import Path
from urllib.parse import quote, unquote

import subprocess
import tempfile
import time
import unittest

WINDOWS = os.name == "nt"
BASH = "bash"
GIT = "git"
if WINDOWS:
    import _winapi

    # System32 can hold a bash.exe that starts WSL.
    # <install>/<system>/libexec/git-core, where the system is mingw64 or a newer one.
    GIT_SYSTEM = Path(subprocess.check_output(["git", "--exec-path"], text=True).strip()).parents[1]
    GIT_HOME = GIT_SYSTEM.parent
    # The git.exe on PATH would prefer its own ssh to the double.
    GIT = str(GIT_SYSTEM / "bin/git.exe")
    BASH = str(GIT_HOME / "usr/bin/bash.exe")
    # Shell scripts must not get Windows line endings.
    Path.write_text = functools.partialmethod(Path.write_text, newline="\n")

# The shell of Git for Windows has paths of its own. Show those that forgemap sees. The
# launcher passes them, and the script only asks for them if a shell starts it.
TOOL_PATHS = """[ -z "$HOME" ] || HOME=${FIXTURE_HOME:-$(cygpath -m "$HOME")}
pwd() { builtin pwd -W; }
PWD=${FIXTURE_PWD:-$(pwd)}
unset FIXTURE_HOME FIXTURE_PWD
""" if WINDOWS else ""
PWD = 'pwd() { cygpath -w "$PWD"; }\n' if WINDOWS else ""
# To find a command, PowerShell reads every manifest in its module path. CI images
# install dozens of modules there. Its own modules are enough for these scripts.
MODULES = '$env:PSModulePath = "$PSHOME/Modules"\n'
SETUP = {"bash": PWD, "powershell": MODULES}


def allocated(path):
    """The space that Windows reserves for a file or folder."""
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateFileW.restype = ctypes.c_void_p
    # Read the attributes of the entry itself, also if it is a folder or a link.
    handle = ctypes.c_void_p(kernel.CreateFileW(str(path), 0x80, 7, None, 3, 0x02200000, None))
    info = (ctypes.c_int64 * 3)()
    if not kernel.GetFileInformationByHandleEx(handle, 1, info, ctypes.sizeof(info)):
        raise ctypes.WinError(ctypes.get_last_error())
    kernel.CloseHandle(handle)
    return info[0]


def remove_tree(path, ignore_errors=False):
    if not WINDOWS:
        shutil.rmtree(path, ignore_errors=ignore_errors)
    elif path.exists() or not ignore_errors:
        # Git makes its objects read-only, and Windows does not delete such files.
        def make_writable(function, name, _error):
            os.chmod(name, 0o600)
            function(name)

        shutil.rmtree(path, onexc=make_writable)


def link_dir(link, target):
    """Link to a folder. On Windows this is a junction, which every user can create."""
    if WINDOWS:
        _winapi.CreateJunction(str(target), str(link))
    else:
        link.symlink_to(target, target_is_directory=True)


def find_shell(name):
    return BASH if name == "bash" else shutil.which(name)


class Fixture(unittest.TestCase):
    """A home, tools and a layout of its own for each test."""

    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.remove, scratch)
        self.root = Path(scratch.name).resolve()
        self.tools = self.root / "tools"
        self.tools.mkdir()
        self.home = self.root / "home"
        self.home.mkdir()
        self.env = {
            "PATH": str(self.tools) + os.pathsep + os.defpath,
            "HOME": str(self.home),
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CEILING_DIRECTORIES": str(self.root),
            "GIT_TERMINAL_PROMPT": "0",
            "GIT_AUTHOR_NAME": "Fixture",
            "GIT_COMMITTER_NAME": "Fixture",
            "GIT_AUTHOR_EMAIL": "test@example.invalid",
            "GIT_COMMITTER_EMAIL": "test@example.invalid",
            "GIT_AUTHOR_DATE": "2018-01-02T03:04:05Z",
            "GIT_COMMITTER_DATE": "2018-01-02T03:04:05Z",
            "FORGEMAP_NO_UPDATE_CHECK": "1",
        }
        if WINDOWS:
            system = Path(os.environ["SystemRoot"])
            # Without MSYSTEM, Git puts its own ssh in front of the double.
            self.env["MSYSTEM"] = GIT_SYSTEM.name.upper()
            paths = [self.tools, GIT_SYSTEM / "bin", GIT_HOME / "usr/bin", system / "System32", system,
                     Path(shutil.which("gh")).parent]
            self.env["PATH"] = os.pathsep.join(map(str, paths))
            for name in ("SystemRoot", "TEMP", "TMP", "PATHEXT"):
                self.env[name] = os.environ[name]
        else:
            self.env["TMPDIR"] = str(self.root)
        if "LLVM_PROFILE_FILE" in os.environ:
            self.env["LLVM_PROFILE_FILE"] = os.environ["LLVM_PROFILE_FILE"]

    def remove(self, scratch):
        # Windows keeps the working directory of an ended process for a moment.
        deadline = time.monotonic() + 10
        while True:
            try:
                return scratch.cleanup()
            except PermissionError:
                if not WINDOWS or time.monotonic() >= deadline:
                    raise
                time.sleep(0.1)

    def cli(self, *args, cwd=None, code=0):
        out = subprocess.run(
            [os.environ["FORGEMAP_FIXTURE_BINARY"], *args],
            env=self.env,
            cwd=cwd or self.root,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            # Only ends a hanging command. Several Git calls take long on a busy Windows runner.
            timeout=120,
        )
        self.assertEqual(out.returncode, code, (args, out.stdout, out.stderr))
        return out

    def screen(self, master):
        """All that programs wrote to a terminal, once its other end is closed."""
        text = b""
        # One read can return only a part. Linux reports the end as an error, macOS as no data.
        with contextlib.suppress(OSError):
            while part := os.read(master, 65536):
                text += part
        return text

    def tool(self, name, body):
        path = self.tools / name
        if WINDOWS:
            git = f"/{GIT_SYSTEM.name}/bin/git"
            body = body.replace("/usr/bin/git", git).replace("command -p git", git)
            shutil.copy(os.environ["FORGEMAP_FIXTURE_LAUNCHER"], f"{path}.exe")
        if name == "gh":
            reply = r'''github_repo() { printf 'HTTP/2.0 200 OK\r\n\r\n{"full_name":"%s"}' "$1"; }
'''
            body = reply + body
        path.write_text("#!/bin/sh\n" + TOOL_PATHS + body + "\n")
        path.chmod(0o755)

    def opener(self, body):
        """The program that shows folders and web pages on this system."""
        for name in ("xdg-open", "open", "explorer"):
            self.tool(name, body)

    def link_forgemap(self):
        suffix = ".exe" if WINDOWS else ""
        (self.tools / f"forgemap{suffix}").symlink_to(os.environ["FORGEMAP_FIXTURE_BINARY"])

    def git(self, repo, *args):
        return subprocess.check_output([GIT, "-C", repo, *args], env=self.env, text=True).strip()

    def repo(self, path, origin=None):
        p = self.root / path
        p.mkdir(parents=True)
        self.git(p, "init", "-qb", "main")
        # These new repositories need no maintenance. A background Git process
        # can otherwise remove objects/maintenance.lock during a tree assertion.
        self.git(p, "-c", "maintenance.auto=false", "commit", "-qm", "seed", "--allow-empty")
        if origin:
            self.git(p, "remote", "add", "origin", origin)
            self.git(p, "update-ref", "refs/remotes/origin/main", "HEAD")
        return p

    def mirror(self, path, origin):
        mirror = self.root / path
        mirror.mkdir(parents=True)
        self.git(self.root, "clone", "--mirror", str(origin), str(mirror / ".git"))
        return mirror


class Collection(Fixture):
    def test_list_gone_keeps_findings_when_a_lookup_fails(self):
        (self.root / "forgemap.config.json").write_text("{}")
        missing = self.repo("comGithub/team/backup", "git@github.com:team/old.git")
        self.repo("comGithub/team/denied", "git@github.com:team/denied.git")
        self.repo("comGithub/team/folder", "git@github.com:Team/current.git")
        self.repo("comGithub/team/repointed", "git@github.com:team/repointed.git")
        self.tool("gh", """
test "$GH_HOST" = github.com && test "$1" = api && test "$3" = --include || exit 9
case "$2" in
    repos/team/old) printf 'HTTP/2.0 404 Not Found\\r\\n\\r\\n{"message":"Not Found"}'; exit 1;;
    repos/team/denied) printf 'HTTP/2.0 403 Forbidden\\r\\n\\r\\n{"message":"Forbidden"}'; exit 1;;
    repos/Team/current) printf 'HTTP/2.0 200 OK\\r\\n\\r\\n{"full_name":"team/Current","archived":true,"fork":true}';;
    repos/team/repointed)
        git -C "$HOME/../comGithub/team/repointed" remote set-url origin git@github.com:team/current.git
        printf 'HTTP/2.0 404 Not Found\\r\\n\\r\\n{"message":"Not Found"}'; exit 1;;
    *) exit 9;;
esac
""")
        self.cli("freeze", "team/backup")
        (missing / "notes").write_text("keep this")
        out = self.cli("list", "--gone", "--format", "json", code=1)
        self.assertEqual(json.loads(out.stdout), [{"forge": "github", "owner": "team",
                         "repo": "backup", "localPath": str(missing), "status": "gone"}])
        self.assertIn("github:team/denied", out.stderr)
        self.assertIn("403", out.stderr)
        self.assertIn("github:team/repointed", out.stderr)
        self.assertIn("Origin changed during the check", out.stderr)
        self.assertEqual((missing / "notes").read_text(), "keep this")
        self.assertEqual(self.git(missing, "remote", "get-url", "origin"), "git@github.com:team/old.git")

    def test_list_gone_reads_the_origin_of_a_mirror(self):
        (self.root / "forgemap.config.json").write_text("{}")
        mirror = self.mirror("comGithub/team/backup", self.repo("origin"))
        self.git(mirror / ".git", "remote", "set-url", "origin", "git@github.com:team/old.git")
        self.tool("gh", """
test "$1" = api && test "$2" = repos/team/old && test "$3" = --include || exit 9
printf 'HTTP/2.0 404 Not Found\\r\\n\\r\\n{"message":"Not Found"}'; exit 1
""")
        out = self.cli("list", "--gone", "--format", "json")
        self.assertEqual(json.loads(out.stdout), [{"forge": "github", "owner": "team",
                         "repo": "backup", "localPath": str(mirror), "status": "gone"}])

    def test_list_gone_distinguishes_git_transport_failures_from_missing_repositories(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({"defaultForge": "plain", "forges": {
            "plain": {"type": "git", "host": "git.example", "dir": "plain"},
            "azure": {"type": "azure-devops", "host": "dev.azure.com", "dir": "azure"},
            "codeberg": {"type": "codeberg", "host": "codeberg.org", "dir": "codeberg"},
        }}))
        azure_url = "https://dev.azure.com/team/infra/_git/lost"
        gone = self.repo("azure/team/infra/lost", azure_url)
        self.repo("plain/team/denied", "git@git.example:team/denied.git")
        self.repo("plain/team/empty", "git@git.example:team/empty.git")
        self.repo("plain/team/no-origin")
        self.repo("codeberg/team/unchecked", "https://codeberg.org/team/unchecked.git")
        self.tool("git", f"""
case " $* " in
    *" ls-remote -- {azure_url} ")
        echo "fatal: repository '{azure_url}/' not found" >&2; exit 128;;
    *" ls-remote -- git@git.example:team/denied.git ")
        echo 'ssh: key 404 not found, Permission denied (publickey).' >&2; exit 128;;
    *" ls-remote -- git@git.example:team/empty.git ") exit 0;;
    *" ls-remote "*) exit 9;;
esac
exec /usr/bin/git "$@"
""")
        out = self.cli("list", "--gone", "--limit=1", "--format", "json", code=1)
        self.assertEqual([(r["status"], r["localPath"]) for r in json.loads(out.stdout)], [("gone", str(gone))])
        for repository in ("plain:team/denied", "plain:team/no-origin", "codeberg:team/unchecked"):
            self.assertIn(repository, out.stderr)
        self.assertIn("Git authentication or access was denied", out.stderr)
        self.assertEqual(self.cli("list", "--gone", "empty", "--format", "json").stdout.strip(), "[]")
        self.cli("list", "--gone", "--limit=-1", code=2)

    def test_list_gone_matches_git_diagnostics_that_omit_http_userinfo(self):
        base = self.azure_config()
        gone = self.repo(base / "org/infra/lost", "https://org@dev.azure.com/org/infra/_git/lost")
        self.repo(base / "org/infra/denied", "https://org@dev.azure.com/org/infra/_git/denied")
        self.repo(base / "org/infra/other", "https://org@dev.azure.com/org/infra/_git/other")
        self.tool("git", """
case " $* " in
    *" ls-remote -- https://org@dev.azure.com/org/infra/_git/lost ")
        echo "fatal: repository 'https://dev.azure.com/org/infra/_git/lost/' not found" >&2; exit 128;;
    *" ls-remote -- https://org@dev.azure.com/org/infra/_git/denied ")
        echo "fatal: unable to access 'https://dev.azure.com/org/infra/_git/denied/': The requested URL returned error: 403" >&2; exit 128;;
    *" ls-remote -- https://org@dev.azure.com/org/infra/_git/other ")
        echo "fatal: unable to access 'https://dev.azure.com/org/infra/_git/unrelated/': The requested URL returned error: 404" >&2; exit 128;;
esac
exec /usr/bin/git "$@"
""")
        out = self.cli("list", "--gone", "--format", "json", code=1)
        self.assertEqual([(r["status"], r["localPath"]) for r in json.loads(out.stdout)], [("gone", str(gone))])
        self.assertIn("az:org/infra/denied Git lookup failed (HTTP 403)", out.stderr)
        self.assertIn("az:org/infra/other Git could not check the remote", out.stderr)

    def test_list_gone_uses_repository_lookups_on_gitlab_and_gitea(self):
        self.gitea()
        config_path = self.root / "forgemap.config.json"
        config = json.loads(config_path.read_text())
        config["forges"]["lab"] = {"type": "gitlab", "host": "lab.example", "dir": "lab"}
        config_path.write_text(json.dumps(config))
        self.repo("lab/team/sub/backup", "git@lab.example:team/sub/old.git")
        self.repo("lab/team/sub/missing", "git@lab.example:team/sub/missing.git")
        self.repo("lab/team/sub/ambiguous", "git@lab.example:team/sub/ambiguous.git")
        self.repo("tea/me/backup", "https://git.example:3000/me/old.git")
        self.repo("tea/me/gone", "https://git.example:3000/me/gone.git")
        self.gitea_repo("me/old", full_name="other/renamed")
        self.tool("glab", """
test "$GITLAB_HOST" = lab.example && test "$GLAB_SEND_TELEMETRY" = false || exit 9
test "$1" = api && test "$3" = --include || exit 9
case "$2" in
    projects/team%2Fsub%2Fold) printf 'HTTP/2.0 200 OK\\nContent-Type: application/json\\r\\n\\r\\n{"path_with_namespace":"team/new/renamed"}';;
    projects/team%2Fsub%2Fmissing) printf 'HTTP/2.0 404 Not Found\\nContent-Type: application/json\\r\\n\\r\\n{"message":"404 Project Not Found"}'; exit 1;;
    projects/team%2Fsub%2Fambiguous) echo 'proxy for host ending in 404 not found' >&2; exit 1;;
    *) exit 9;;
esac
""")
        out = self.cli("list", "--gone", "--format", "json", code=1)
        results = [(r["forge"], r["repo"], r["status"], r.get("destination")) for r in json.loads(out.stdout)]
        self.assertEqual(results, [("tea", "backup", "moved", "tea:other/renamed"),
                                   ("tea", "gone", "gone", None),
                                   ("lab", "backup", "moved", "lab:team/new/renamed"),
                                   ("lab", "missing", "gone", None)])
        self.assertIn("lab:team/sub/ambiguous", out.stderr)
        self.assertIn("status: gone", self.cli("list", "--gone", "--filter=tea", "--format", "yaml").stdout)

    def test_mirror_clone_checks_origins_before_publishing_each_target(self):
        (self.root / "forgemap.config.json").write_text("{}")
        origin = self.repo("origin/team/good.git")
        self.git(origin, "config", "--global", f"url.{(self.root / 'origin').as_uri()}/.insteadOf", "https://github.com/")
        self.tool("gh", """
[ "$1 $2 $5 $6 $7" = 'repo clone --no-upstream -- --mirror' ] || exit 5
exec /usr/bin/git clone --mirror https://github.com/team/good.git "$4"
""")
        occupied = self.root / "comGithub/team/occupied"
        occupied.mkdir(parents=True)
        (occupied / "keep").write_text("keep this")
        result = self.cli("clone", "--mirror", "team/bad", "team/good", "team/occupied", "--format=json", code=1)
        bad, good, existing = json.loads(result.stdout)
        self.assertIn("Origin", bad["error"])
        self.assertIn("occupied", existing["error"])
        self.assertEqual(good["path"], str(self.root / "comGithub/team/good"))
        self.assertEqual(sorted(p.name for p in occupied.parent.iterdir()), ["good", "occupied"])
        self.assertEqual((occupied / "keep").read_text(), "keep this")
        self.assertIn("mirror", self.cli("clone", "team/good").stderr)

    def test_gitlab_and_gitea_mirror_clones_use_their_forge_clients(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "lab",
            "forges": {
                "lab": {"type": "gitlab", "host": "gitlab.example.test", "dir": "lab"},
                "tea": {"type": "gitea", "host": "gitea.example.test", "dir": "tea", "protocol": "https"},
            },
        }))
        origin = self.repo("origin/team/app.git")
        for prefix in ("ssh://git@gitlab.example.test:2222/", "https://gitea.example.test/"):
            self.git(origin, "config", "--global", "--add", f"url.{(self.root / 'origin').as_uri()}/.insteadOf", prefix)
        self.tool("glab", r"""
[ "$GITLAB_HOST" = gitlab.example.test ] || exit 5
case "$1 $2 $3" in
  'config get git_protocol') [ "$4 $5" = '--host gitlab.example.test' ] && echo ssh ;;
  'api projects/team%2Fapp --include')
    printf 'HTTP/2.0 200 OK\r\nContent-Type: application/json\r\n\r\n%s' '{"path_with_namespace":"team/app","ssh_url_to_repo":"ssh://git@gitlab.example.test:2222/team/app.git"}' ;;
  'repo clone ssh://git@gitlab.example.test:2222/team/app.git')
    [ "$5 $6" = '-- --mirror' ] && exec /usr/bin/git clone --mirror "$3" "$4" ;;
  *) exit 6 ;;
esac
""")
        self.tool("gt", r"""
if [ "$1" = --version ]; then printf 'gt version 2.1.0 (2026-12-01)\nbuilt with go1.27\n'; exit; fi
[ "$1 $2" = '--host gitea.example.test' ] || exit 5
shift 2
[ "$1 $2 $3 $5 $6 $7 $8" = 'repo clone https://gitea.example.test/team/app.git --no-upstream --no-input -- --mirror' ] || exit 6
exec /usr/bin/git clone --mirror "$3" "$4"
""")
        self.cli("clone", "--mirror", "lab:team/app", "tea:team/app")
        for place, url in (("lab", "ssh://git@gitlab.example.test:2222/team/app.git"),
                           ("tea", "https://gitea.example.test/team/app.git")):
            mirror = self.root / place / "team/app/.git"
            self.assertEqual(self.git(mirror, "remote"), "origin")
            self.assertEqual(self.git(mirror, "config", "remote.origin.url"), url)

    def test_archived_github_mirror_job_uses_a_token_and_is_idempotent(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "forges": {"github": {"type": "github", "host": "github.com", "dir": "comGithub",
                                  "protocol": "https", "mirror": True}},
        }))
        origin = self.repo("origin/team/archived.git")
        self.repo("comGithub/team/keep", "https://github.com/team/keep.git")
        self.git(origin, "config", "--global", f"url.{(self.root / 'origin').as_uri()}/.insteadOf", "https://github.com/")
        self.env["GH_TOKEN"] = "fixture-read-token"
        credential = r"""check_token() {
    result=$(printf 'protocol=https\nhost=github.com\n\n' | /usr/bin/git credential fill) || exit 5
    case "$result" in *"password=$GH_TOKEN"*) ;; *) exit 5 ;; esac
}
"""
        self.tool("gh", credential + r"""
[ "$GH_TOKEN" = fixture-read-token ] || exit 9
case "$1 $2 $3" in
  'auth git-credential get')
    cat >/dev/null
    printf 'username=x-access-token\npassword=%s\n' "$GH_TOKEN" ;;
  'repo clone https://github.com/team/archived.git')
    [ "$5 $6 $7" = '--no-upstream -- --mirror' ] || exit 6
    check_token
    exec /usr/bin/git clone --mirror "$3" "$4" ;;
  api\ user/repos\?*)
    printf 'HTTP/2 200 OK\r\n\r\n[{"full_name":"team/archived","archived":true,"fork":true},{"full_name":"team/keep","archived":false}]' ;;
  *) exit 8 ;;
esac
""")
        self.tool("git", credential + """
if [ "$1" = fetch ]; then check_token; fi
exec /usr/bin/git "$@"
""")
        args = ("clone", "--all", "--yes", "--archived", "--namespace", "team", "--format=json")
        first = self.cli(*args)
        mirror = self.root / "comGithub/team/archived"
        self.assertEqual(json.loads(first.stdout), [{"slug": "github:team/archived", "path": str(mirror)}])
        self.assertEqual(json.loads(self.cli(*args).stdout), [])
        self.assertEqual(self.git(mirror / ".git", "remote"), "origin")
        self.cli("sync", "--query", "archived")
        config = (mirror / ".git/config").read_text()
        self.assertIn("url = https://github.com/team/archived.git", config)
        self.assertNotIn("fixture-read-token", config + first.stdout + first.stderr)

    def test_sync_mirror_overwrites_and_prunes_refs_with_the_existing_safeguards(self):
        (self.root / "forgemap.config.json").write_text("{}")
        origin = self.repo("origin")
        self.git(origin, "branch", "old")
        self.git(origin, "tag", "old")
        mirror = self.mirror("comGithub/team/backup", origin) / ".git"
        self.git(origin, "branch", "-D", "old")
        self.git(origin, "tag", "-d", "old")
        self.git(origin, "commit", "-qm", "second", "--allow-empty")
        self.git(origin, "update-ref", "refs/notes/backup", "HEAD")
        fork = self.git(mirror, "commit-tree", "HEAD^{tree}", "-m", "diverged")
        self.git(mirror, "update-ref", "refs/heads/main", fork)

        for options in (("--pull", "--dry-run"), ("--pull",), ("--skip-mirrors",)):
            row, = json.loads(self.cli("sync", *options, "--format=json").stdout)
            self.assertEqual((row["action"], row["reason"]), ("skip", "mirror"))
            self.assertEqual(self.git(mirror, "rev-parse", "refs/heads/main"), fork)
        self.cli("sync", "--no-prune")
        self.assertEqual(self.git(mirror, "rev-parse", "refs/heads/main"), self.git(origin, "rev-parse", "HEAD"))
        self.assertEqual(self.git(mirror, "for-each-ref", "--format=%(refname)"),
                         "refs/heads/main\nrefs/heads/old\nrefs/notes/backup\nrefs/tags/old")
        self.cli("sync")
        self.assertEqual(self.git(mirror, "for-each-ref", "--format=%(refname)"), "refs/heads/main\nrefs/notes/backup")

    def test_sync_changed_reports_only_mirrors_with_ref_changes(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "forges": {"github": {"type": "github", "host": "github.com", "dir": "comGithub", "protocol": "https"}},
        }))
        changed = self.repo("origin/team/changed.git")
        self.repo("origin/team/stable.git")
        old = self.git(changed, "rev-parse", "HEAD")
        self.git(changed, "branch", "gone")
        self.git(changed, "config", "--global", f"url.{(self.root / 'origin').as_uri()}/.insteadOf", "https://github.com/")
        self.tool("gh", r"""
case "$1 $2 $3" in
  'repo clone '*) exec /usr/bin/git clone --mirror "$3" "$4" ;;
  api\ user/repos\?*)
    printf 'HTTP/2 200 OK\r\n\r\n[{"full_name":"team/changed","archived":false,"fork":false},{"full_name":"team/stable","archived":false,"fork":false}]' ;;
  *) exit 8 ;;
esac
""")
        self.cli("clone", "--mirror", "--all", "--yes", "--namespace", "team")
        args = ("sync", "--changed", "--format=json")
        self.assertEqual(json.loads(self.cli(*args).stdout), [])
        self.git(changed, "commit", "--allow-empty", "-qm", "update")
        new = self.git(changed, "rev-parse", "HEAD")
        self.git(changed, "branch", "-D", "gone")
        self.git(changed, "update-ref", "refs/notes/backup", new)
        self.git(changed, "tag", "v1")
        row, = json.loads(self.cli(*args).stdout)
        self.assertEqual({key: row[key] for key in ("slug", "forge", "path", "kind", "action", "dryRun", "status", "error", "refs")}, {
            "slug": "team/changed", "forge": "github", "kind": "mirror", "action": "fetch",
            "path": str(self.root / "comGithub/team/changed"), "dryRun": False, "status": "updated", "error": None,
            "refs": [{"ref": "refs/heads/gone", "old": old, "new": None},
                     {"ref": "refs/heads/main", "old": old, "new": new},
                     {"ref": "refs/notes/backup", "old": None, "new": new},
                     {"ref": "refs/tags/v1", "old": None, "new": new}],
        })
        self.assertEqual(json.loads(self.cli(*args).stdout), [])

    def test_sync_reports_changes_from_a_fetch_that_partly_fails(self):
        (self.root / "forgemap.config.json").write_text("{}")
        origin = self.repo("origin")
        checkout = self.repo("comGithub/team/alpha", origin.as_uri())
        self.repo("comGithub/team/stable")
        self.git(checkout, "remote", "add", "missing", (self.root / "fixture-secret").as_uri())
        self.git(origin, "branch", "new")
        out = self.cli("sync", "--format=json", code=1)
        self.assertNotIn("fixture-secret", out.stdout + out.stderr)
        failed, stable = json.loads(out.stdout)
        self.assertEqual((failed["slug"], failed["status"], stable["slug"], stable["status"]),
                         ("team/alpha", "failed", "team/stable", "unchanged"))
        self.assertEqual(failed["error"], "Failed to sync team/alpha")
        self.assertEqual(failed["refs"], [{"ref": "refs/remotes/origin/new", "old": None,
                                           "new": self.git(origin, "rev-parse", "HEAD")}])
        self.assertEqual(json.loads(self.cli("sync", "--changed", "--format=json", code=1).stdout),
                         [dict(failed, refs=[])])

    def test_sync_snapshot_failure_prevents_fetch_or_reports_unknown_changes(self):
        (self.root / "forgemap.config.json").write_text("{}")
        origin = self.repo("origin")
        before = self.repo("comGithub/team/before", origin.as_uri())
        after = self.repo("comGithub/team/after", origin.as_uri())
        self.git(origin, "branch", "new")
        self.tool("git", r"""
case "$1:$(basename "$PWD")" in
  for-each-ref:before) echo fixture-secret >&2; exit 1 ;;
  for-each-ref:after) if [ -f fetched ]; then echo fixture-secret >&2; exit 1; fi ;;
  fetch:after) touch fetched ;;
esac
exec /usr/bin/git "$@"
""")
        out = self.cli("sync", "--changed", "--format=json", code=1)
        self.assertNotIn("fixture-secret", out.stdout + out.stderr)
        rows = {row["slug"]: row for row in json.loads(out.stdout)}
        self.assertIn("before syncing", rows["team/before"]["error"])
        self.assertIn("Cannot determine ref changes", rows["team/after"]["error"])
        self.assertEqual([(row["status"], row["refs"]) for row in rows.values()], [("failed", [])] * 2)
        self.assertNotIn("origin/new", self.git(before, "branch", "-r"))
        self.assertIn("origin/new", self.git(after, "branch", "-r"))

    def test_sync_pull_reports_net_changes_and_keeps_previews_local(self):
        (self.root / "forgemap.config.json").write_text("{}")
        origin = self.repo("origin")
        old = self.git(origin, "rev-parse", "HEAD")
        checkout = self.root / "comGithub/team/app"
        checkout.parent.mkdir(parents=True)
        self.git(self.root, "clone", "-q", origin.as_uri(), str(checkout))
        self.mirror("comGithub/team/mirror", origin)
        self.git(origin, "commit", "--allow-empty", "-qm", "update")
        new = self.git(origin, "rev-parse", "HEAD")
        self.cli("sync", "--changed", "--dry-run", code=2)
        preview = json.loads(self.cli("sync", "--pull", "--dry-run", "--format=json").stdout)
        self.assertEqual([(r["action"], r["status"], r["refs"]) for r in preview],
                         [("pull", None, []), ("skip", None, [])])
        self.assertEqual(self.git(checkout, "rev-parse", "HEAD"), old)
        pulled, skipped = json.loads(self.cli("sync", "--pull", "--format=json").stdout)
        self.assertEqual(pulled["refs"], [{"ref": ref, "old": old, "new": new} for ref in
                                         ("refs/heads/main", "refs/remotes/origin/main")])
        self.assertEqual((skipped["action"], skipped["reason"], skipped["status"], skipped["refs"]),
                         ("skip", "mirror", "unchanged", []))
        self.git(origin, "commit", "--allow-empty", "-qm", "another update")
        out = self.cli("sync", "--pull", "--changed")
        self.assertEqual(out.stdout, "team/app — 0 added, 2 modified, 0 deleted\n")
        self.assertEqual(out.stderr, "")
        self.assertIn("status: updated", self.cli("sync", "--changed", "--format=yaml").stdout)

    def test_sync_config_concurrency_is_positive_in_json_and_yaml(self):
        for extension, invalid, valid in (("json", '{"sync":{"concurrency":0}}', '{"sync":{"concurrency":2}}'),
                                          ("yaml", "sync:\n  concurrency: 0\n", "sync:\n  concurrency: 2\n")):
            with self.subTest(format=extension):
                config = self.root / f"forgemap.config.{extension}"
                config.write_text(invalid)
                try:
                    self.cli("sync", code=1)
                    config.write_text(valid)
                    self.assertIn("concurrency", self.cli("config", "show").stdout)
                finally:
                    config.unlink()

    def test_sync_serializes_linked_ref_stores_within_the_worker_limit(self):
        (self.root / "forgemap.config.yaml").write_text("sync:\n  concurrency: 1\n")
        origin = self.repo("origin")
        main = self.repo("comGithub/team/main", origin.as_uri())
        linked = self.root / "comGithub/team/linked"
        self.git(main, "worktree", "add", "-qb", "linked", str(linked))
        self.repo("comGithub/team/unrelated", origin.as_uri())
        tokens = self.root / "workers"
        tokens.mkdir()
        self.tool("git", f"""
if [ "$1" = fetch ]; then
    name=$(basename "$PWD")
    dir='{tokens.as_posix()}'
    store=shared
    [ "$name" != unrelated ] || store=unrelated
    [ "$EXPECT_PARALLEL" = 1 ] || store=all
    mkdir "$dir/$store" || exit 1
    trap 'rmdir "$dir/$store"' EXIT
    if [ "$EXPECT_PARALLEL" = 1 ]; then
        touch "$dir/ready-$name"
        case "$name" in
            linked|unrelated)
                other=linked
                [ "$name" != linked ] || other=unrelated
                for i in $(seq 30); do
                    [ ! -f "$dir/ready-$other" ] || break
                    sleep 0.1
                done
                [ -f "$dir/ready-$other" ] || exit 1 ;;
        esac
    else
        sleep 0.2
    fi
    /usr/bin/git "$@"
    exit $?
fi
exec /usr/bin/git "$@"
""")
        self.git(origin, "branch", "new")
        args = ("sync", "--format=json")
        self.cli(*args)
        self.cli(*args, "--concurrency=3", "--sequential")
        self.env["EXPECT_PARALLEL"] = "1"
        self.git(origin, "branch", "another")
        rows = json.loads(self.cli(*args, "--concurrency=2").stdout)
        self.assertEqual([(r["slug"], r["status"]) for r in rows],
                         [("team/linked", "updated"), ("team/main", "unchanged"), ("team/unrelated", "updated")])

    def test_status_distinguishes_mirrors_from_checkouts_and_plain_bare_repositories(self):
        (self.root / "forgemap.config.json").write_text("{}")
        origin = self.repo("origin")
        mirror = self.mirror("comGithub/team/backup", origin)
        empty = self.root / "empty"
        empty.mkdir()
        self.git(empty, "init", "--bare", "-q")
        self.mirror("comGithub/team/empty", empty)
        self.repo("comGithub/team/checkout")

        rows = {r["repo"]: r["status"] for r in json.loads(self.cli("status", "--strict", "--format=json").stdout)}
        last_commit = rows["backup"].pop("lastCommit")
        self.assertEqual(last_commit["sha"], self.git(origin, "rev-parse", "--short", "HEAD"))
        self.assertEqual(rows["backup"], {
            "mirror": True, "branch": None, "detached": None, "dirty": None,
            "ahead": None, "behind": None, "stashes": None,
        })
        self.assertIsNone(rows["empty"]["lastCommit"])
        self.assertEqual(rows["checkout"]["branch"], "main")
        self.assertIn("mirror", self.cli("status", "--strict", "--query", "backup").stdout)
        yaml = self.cli("status", "--strict", "--query", "backup", "--format=yaml").stdout
        self.assertIn("mirror: true", yaml)
        self.assertIn("branch: null", yaml)

        self.git(mirror / ".git", "config", "--unset", "remote.origin.mirror")
        row, = json.loads(self.cli("status", "--query", "backup", "--format=json", code=1).stdout)
        self.assertIsNone(row["status"])
        self.assertTrue(row["error"])

    def test_configured_mirror_mode_rejects_checkout_options_for_the_whole_batch(self):
        (self.root / "forgemap.config.yaml").write_text(
            "defaultForge: plain\nforges:\n"
            "  plain: {type: git, host: plain.example.test, dir: plain}\n"
            "  backup: {type: git, host: git.example.test, dir: backup, mirror: true}\n"
        )
        remote = self.repo("remote/team/project.git")
        for host in ("plain.example.test", "git.example.test"):
            self.git(remote, "config", "--global", "--add", f"url.{(self.root / 'remote').as_uri()}/.insteadOf",
                     f"https://{host}/")

        rejected = self.cli("clone", "--https", "--submodules", "plain:team/project", "backup:team/project", code=1)
        self.assertIn("--submodules", rejected.stderr)
        self.assertFalse((self.root / "plain").exists())
        self.assertFalse((self.root / "backup").exists())
        self.cli("clone", "--https", "plain:team/project", "backup:team/project")
        self.assertEqual(self.git(self.root / "plain/team/project", "rev-parse", "--is-bare-repository"), "false")
        self.assertEqual(self.git(self.root / "backup/team/project/.git", "rev-parse", "--is-bare-repository"), "true")

    def test_clone_mirror_keeps_all_refs_in_the_repository_layout(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "local",
            "forges": {"local": {"type": "git", "host": "git.example.test", "dir": "local"}},
        }))
        remote = self.repo("remote/team/project.git")
        self.git(remote, "update-ref", "refs/notes/backup", "HEAD")
        self.git(remote, "tag", "v1")
        self.git(remote, "config", "--global", f"url.{(self.root / 'remote').as_uri()}/.insteadOf",
                 "https://git.example.test/")

        result = self.cli("clone", "--mirror", "--https", "local:team/project", "--format=json")
        mirror = self.root / "local/team/project"
        self.assertEqual(json.loads(result.stdout), [{"slug": "local:team/project", "path": str(mirror)}])
        self.assertEqual(sorted(p.name for p in mirror.iterdir()), [".git"])
        self.assertEqual(self.git(mirror / ".git", "rev-parse", "--is-bare-repository"), "true")
        self.assertEqual(self.git(mirror / ".git", "for-each-ref", "--format=%(refname)"),
                         "refs/heads/main\nrefs/notes/backup\nrefs/tags/v1")
        self.assertEqual(self.cli("path", "--cloned", "local:team/project").stdout.strip(), str(mirror))

    def test_mirror_staging_respects_explicit_bare_repositories_and_ownership(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "local",
            "forges": {"local": {"type": "git", "host": "git.example.test", "dir": "local"}},
        }))
        remote = self.repo("remote/team/project.git")
        self.git(remote, "config", "--global", f"url.{(self.root / 'remote').as_uri()}/.insteadOf",
                 "https://git.example.test/")
        self.git(remote, "config", "--global", "safe.bareRepository", "explicit")
        mirror = self.root / "local/team/project"
        args = ("clone", "--mirror", "--https", "local:team/project")
        self.cli(*args)
        self.assertEqual(self.git(mirror, "rev-parse", "--is-bare-repository"), "true")
        self.assertIn("Already cloned", self.cli(*args).stderr)
        self.cli("status", "--strict")
        remove_tree(mirror)

        # The clone itself succeeds, but Git refuses the staged directory.
        self.tool("git", """
if [ "$1" = clone ]; then unset GIT_TEST_ASSUME_DIFFERENT_OWNER; fi
exec /usr/bin/git "$@"
""")
        self.env["GIT_TEST_ASSUME_DIFFERENT_OWNER"] = "true"
        self.assertIn("ownership", self.cli(*args, code=1).stderr)
        self.assertFalse(mirror.exists())

    def test_agent_discovery_formats(self):
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        repo = self.repo("comGithub/team/project")
        row = {"forge": "github", "owner": "team", "repo": "project", "localPath": str(repo)}
        self.assertEqual(json.loads(self.cli("ls", "--format", "json").stdout), [row])
        self.assertEqual(json.loads(self.cli("--format", "json", "ls").stdout), [row])
        self.assertIn("localPath:", self.cli("ls", "--format", "yaml").stdout)
        self.assertEqual(self.cli("path", "--cloned", "team/project").stdout, str(repo) + "\n")
        self.assertEqual(
            json.loads(self.cli("path", "--format=json", "--cloned", "team/project").stdout),
            {"path": str(repo)},
        )

    def test_json_schema_selection_uses_canonical_commands(self):
        (self.root / "forgemap.config.json").write_text("{}")
        self.repo("comGithub/team/project")
        raw = self.cli("ls", "--format", "json").stdout
        self.assertEqual(self.cli("--output-schema", "legacy", "list", "--json").stdout, raw)
        result = self.cli("--format=json", "ls", "--output-schema=v1", "--no-input")
        self.assertEqual(json.loads(result.stdout), {
            "schemaVersion": 1, "command": "list", "ok": True, "data": {"items": json.loads(raw)}
        })
        doc = json.loads(self.cli("config", "--json", "show", "--output-schema", "v1").stdout)
        self.assertEqual(doc["command"], "config show")
        self.assertEqual(doc["data"], json.loads(self.cli("config", "show").stdout))
        failure = self.cli("path", "--cloned", "team/missing", "--json", "--output-schema=v1", code=2)
        self.assertFalse(json.loads(failure.stdout)["ok"])
        self.assertEqual(failure.stderr, "")
        for argv in [("--quiet", "list", "--verbose"), ("--json", "list", "--format=yaml"),
                     ("path", "team/project", "--format", "slug"), ("list", "--output-schema=other")]:
            self.assertEqual(self.cli(*argv, code=2).stdout, "")

    def test_agent_checkout_reports(self):
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        repo = self.repo("comGithub/team/project", "git@github.com:team/project.git")
        self.assertIn("localPath:", self.cli("status", "--format=yaml").stdout)
        self.assertEqual(
            json.loads(self.cli("clone", "team/project", "--format=json").stdout),
            [{"slug": "github:team/project", "path": str(repo)}],
        )
        linked = repo / ".worktrees" / "topic"
        self.assertEqual(
            json.loads(self.cli("wt", "add", "topic", "--format=json", cwd=repo).stdout),
            {"branch": "topic", "path": str(linked)},
        )
        self.assertEqual(
            json.loads(self.cli("cd", "team/project@topic", "--format=json").stdout),
            {"path": str(linked)},
        )
        named = repo / ".worktrees" / "named"
        # A Git hook runs with the folders of its own repository.
        self.env["GIT_DIR"] = str(self.repo("elsewhere") / ".git")
        self.assertEqual(
            json.loads(self.cli("wt", "add", "named", "--repo=team/project", "--format=json").stdout),
            {"branch": "named", "path": str(named)},
        )
        del self.env["GIT_DIR"]
        (self.root / "comGithub/team/occupied").mkdir()
        partial = self.cli("clone", "team/project", "team/occupied", "--format=json", code=1)
        batch = json.loads(partial.stdout)
        self.assertEqual(batch[0]["path"], str(repo))
        self.assertIn("error", batch[1])
        self.assertNotIn("path", batch[1])
        records = json.loads(self.cli("ls", "--worktrees", "--format=json").stdout)
        self.assertEqual({row["localPath"] for row in records}, {str(repo), str(linked), str(named)})
        self.assertIn("branch:", self.cli("status", "--worktrees", "--format=yaml").stdout)

    def test_a_slug_cannot_become_an_option_of_a_forge_client(self):
        (self.root / "forgemap.config.json").write_text("{}")
        self.tool("gh", f"touch '{self.root.as_posix()}/started'")
        for command, slug in (("clone", "-u/x"), ("create", "-s/x"), ("create", "github:-s/x"), ("fork", "-X/x")):
            self.assertIn("Invalid repository path", self.cli(command, "--", slug, code=1).stderr)
        self.assertFalse((self.root / "started").exists())

    def test_commands_work_without_their_scan_cache(self):
        (self.root / "forgemap.config.json").write_text("{}")
        repo = self.repo("comGithub/team/project", "git@github.com:team/project.git")
        (self.home / ".cache/forgemap/scan-native-v1.json/occupied").mkdir(parents=True)
        rows = json.loads(self.cli("status", "--format=json").stdout)
        self.assertEqual([row["localPath"] for row in rows], [str(repo)])

        self.tool("gh", """git init -q "$4" && git -C "$4" remote add origin https://github.com/team/wrong.git""")
        out = self.cli("clone", "team/new", code=1)
        self.assertIn("Cannot refresh the list of repositories", out.stderr)
        # The check after the download still runs.
        self.assertIn("team/wrong", out.stderr)

    def test_reserved_repository_names_are_refused(self):
        config = self.root / "forgemap.config.json"
        forges = {
            "hub": {"type": "github", "host": "github.com", "dir": "hub"},
            "own": {"type": "git", "host": "git.example", "dir": "own"},
            "azure": {"type": "azure-devops", "host": "dev.azure.com", "dir": "azure"},
        }
        config.write_text(json.dumps({"defaultForge": "hub", "forges": forges}))
        kept = [self.repo(path) for path in ("hub/team/app", "own/team/app", "azure/org/app/app")]
        for name in ("gh", "ssh"):
            self.tool(name, f"touch '{self.root.as_posix()}/started'; exit 1")
        before = sorted(self.root.rglob("*"))
        slugs = [f"{forge}:{path}" for forge in ("hub", "own") for path in (
            ".git/x", ".GIT/x", ".git./x", ".git../x", "team/.git", "team/.git.git", "team/.GIT.git", "team/.git..",
            "-s/x", "-u/x",
        )]
        slugs += ["own:a/.git/x", "own:a/.Git./x", "git@git.example:a/.git/x.git", "ssh://git@git.example/.git/x.git",
                  "https://github.com/.git/x", "https://github.com/team/.git.git"]
        slugs += ["azure:org/git~1/x", "azure:org/app/GIT~1", "azure:org/.git/x", "azure:-org/app/x", "https://dev.azure.com/org/app/_git/git~1"]
        for slug in slugs:
            for command in (["clone"], ["create"], ["create", "--no-clone"], ["fork"], ["path"]):
                with self.subTest(slug=slug, command=command):
                    self.cli(*command, "--", slug, code=1)
        self.cli("clone", "--sequential", "hub:.git/x", "hub:team/.git.git", code=1)
        self.cli("clone", "hub:.git/x", "hub:team/.git.git", code=1)
        for namespace, name in ((".git", "x"), ("team", ".git"), ("team", ".GIT."), ("-s", "x")):
            entry = {"host": "github.com", "namespace": namespace, "name": name}
            file = self.home / "backup.json"
            file.write_text(json.dumps({"version": 1, "repositories": [entry]}))
            self.cli("restore", "--yes", str(file), code=1)
            file.unlink()
        self.assertEqual(sorted(self.root.rglob("*")), before)
        rows = json.loads(self.cli("list", "--format=json").stdout)
        self.assertEqual({row["localPath"] for row in rows}, {str(path) for path in kept})

        # Neither an origin nor an answer of the forge can name such a place.
        outside = self.repo("outside", "git@git.example:team/.git.git")
        self.cli("move", str(outside), "--no-remote-check", code=1)
        self.git(outside, "remote", "set-url", "origin", "git@git.example:.git/x.git")
        self.cli("move", str(outside), "--no-remote-check", code=1)
        self.assertTrue(outside.is_dir())
        self.assertFalse((self.root / "started").exists())
        rows = [{"full_name": name, "archived": False} for name in ("team/new", ".git/x", "team/.git.git")]
        self.tool("gh", f"printf 'HTTP/2.0 200 OK\\r\\n\\r\\n%s' '{json.dumps(rows)}'")
        found = self.cli("clone", "--list", "--forge=hub", "--format=json", code=1)
        self.assertEqual(json.loads(found.stdout), ["hub:team/new"])

    def test_reserved_folders_are_refused_as_a_place_for_checkouts(self):
        config = self.root / "forgemap.config.json"
        self.tool("ssh", f"touch '{self.root.as_posix()}/started'; exit 1")
        forge = {"type": "git", "host": "git.example"}
        for folder in (".git", ".GIT", "git~1", ".g\u200cit", "a/.git/b"):
            with self.subTest(folder=folder):
                config.write_text(json.dumps({"defaultForge": "own", "forges": {"own": {**forge, "dir": folder}}}))
                error = self.cli("clone", "team/app", code=1).stderr
                self.assertIn("Git reserves the name", error)
                self.assertNotIn("\u200c", error)
                outside = self.repo("outside", "git@git.example:team/app.git")
                self.assertIn("Git reserves the name", self.cli("move", str(outside), "--no-remote-check", code=1).stderr)
                remove_tree(outside)
                self.assertFalse((self.root / folder).exists())
        self.assertFalse((self.root / "started").exists())

        other = self.repo("other")
        link_dir(self.root / "link", other / ".git")
        repo = self.repo("own/team/app", "git@git.example:team/app.git")
        for folder in (str(other / ".git/trees"), str(self.root / "link/trees")):
            with self.subTest(folder=folder):
                config.write_text(json.dumps({
                    "defaultForge": "own", "forges": {"own": {**forge, "dir": "own"}}, "worktrees": {"dir": folder},
                }))
                self.assertIn("Git reserves the name", self.cli("wt", "add", "topic", cwd=repo, code=1).stderr)
        for branch in (".git", "a/.git", "a/.git/b", "git~1"):
            self.cli("wt", "add", branch, cwd=repo, code=1)
        self.assertEqual(self.git(repo, "branch", "--format=%(refname:short)"), "main")

    def test_failed_clones_leave_no_empty_folders(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "lab", "forges": {"lab": {"type": "git", "host": "git.example", "dir": "lab"}},
        }))
        self.tool("ssh", "exit 1")
        self.cli("clone", "a/b/c", code=1)
        self.assertFalse((self.root / "lab").exists())
        self.cli("clone", "a/b/c", "a/d/e", "f/g", code=1)
        self.assertFalse((self.root / "lab").exists())
        (self.root / "lab/a").mkdir(parents=True)
        self.cli("clone", "a/b/c", "a/d/e", code=1)
        self.assertEqual(list((self.root / "lab").rglob("*")), [self.root / "lab/a"])

    def test_failed_clones_keep_folders_and_links_of_others(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "lab", "forges": {"lab": {"type": "git", "host": "git.example", "dir": "lab"}},
        }))
        lab = self.root / "lab"
        self.tool("ssh", f"mkdir -p '{lab.as_posix()}/q'; exit 1")
        for options in (["--sequential"], ["--concurrency=1"]):
            with self.subTest(options=options):
                self.cli("clone", *options, "p/x", "q/y", code=1)
                self.assertEqual(list(lab.rglob("*")), [lab / "q"])
                remove_tree(lab)
        target = self.root / "away"
        for place in ("lab", "lab/q"):
            for slugs in (["q/x"], ["q/x", "q/y"]):
                with self.subTest(place=place, slugs=slugs):
                    link = self.root / place
                    link.parent.mkdir(exist_ok=True)
                    target.mkdir()
                    link_dir(link, target)
                    target.rmdir()
                    self.cli("clone", *slugs, code=1)
                    self.assertTrue(os.path.lexists(link))
                    os.rmdir(link) if WINDOWS else link.unlink()

    def test_existing_checkouts_with_refused_names_are_found(self):
        config = self.root / "forgemap.config.json"
        config.write_text(json.dumps({"defaultForge": "own", "forges": {
            "own": {"type": "github", "host": "github.com", "dir": "own"},
            "lab": {"type": "git", "host": "git.example", "dir": "lab"},
        }}))
        self.tool("gh", 'github_repo "${2#repos/}"')
        repo = self.repo("own/-team/app", "https://github.com/team/app.git")
        self.git(repo, "update-ref", "refs/remotes/origin/main", "HEAD")
        for slug in ("-team/app", "own:-team/app"):
            self.assertEqual(self.cli("path", "--", slug).stdout, f"{repo}\n")
            self.assertEqual(self.cli("path", "--cloned", "--", slug).stdout, f"{repo}\n")
            self.cli("tag", "add", "old", "--", slug)
            self.cli("delete", "--dry-run", "--", slug)
        for slug in ("lab:-team/app", "-team/other", "-team/app/x"):
            self.assertIn("starts with a dash", self.cli("path", "--", slug, code=1).stderr)
            self.cli("delete", "--yes", "--", slug, code=1)
        self.assertIn("starts with a dash", self.cli("clone", "--", "-team/app", code=1).stderr)
        self.cli("delete", "--yes", "--", "own:-team/app")
        self.assertFalse(repo.exists())
        nested = self.repo("lab/-team/sub/app", "git@git.example:team/sub/app.git")
        self.assertEqual(self.cli("path", "--cloned", "--", "lab:-team/sub/app").stdout, f"{nested}\n")

        # The forge client gets no such name from the origin either.
        repo = self.repo("own/-team/app", "https://github.com/-team/app.git")
        self.tool("gh", f"touch '{self.root.as_posix()}/started'")
        self.cli("delete", "--yes", "--", "-team/app", code=1)
        out = self.cli("backup", str(self.home / "backup.json"), code=1)
        self.assertIn("own:-team/app: Invalid repository path: the namespace -team starts with a dash", out.stderr)
        self.assertFalse((self.root / "started").exists())
        self.assertTrue(repo.is_dir())

    @unittest.skipIf(WINDOWS, "a Windows path cannot hold a colon")
    def test_a_qualified_name_wins_over_a_folder_that_looks_like_one(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({"defaultForge": "hub", "forges": {
            name: {"type": "github", "host": f"{name}.example", "dir": name} for name in ("hub", "own")}}))
        self.tool("gh", 'github_repo "${2#repos/}"')
        misleading = self.repo("hub/own:-a/app", "https://hub.example/a/app.git")
        repo = self.repo("own/-a/app", "https://own.example/a/app.git")
        for path in (misleading, repo):
            self.git(path, "update-ref", "refs/remotes/origin/main", "HEAD")
        out = self.cli("delete", "--dry-run", "--format=json", "--", "own:-a/app")
        self.assertEqual(json.loads(out.stdout)["path"], str(repo))

    def test_validate_reports_git_data_in_a_forge_folder(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({"defaultForge": "own", "forges": {
            "own": {"type": "git", "host": "git.example", "dir": "own"}}}))
        self.repo("own/team/app", "git@git.example:team/app.git")
        self.cli("validate")
        marker = self.root / "own/.git"
        marker.mkdir()
        self.assertIn(f"{marker} hides every repository", self.cli("validate", code=1).stdout)
        self.cli("validate", "--fix", "--yes", code=1)
        self.assertTrue(marker.is_dir())

    def test_agent_remote_discovery_never_clones(self):
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        self.tool("gh", """test "$1" = api || exit 10
printf 'HTTP/2.0 200 OK\\r\\n\\r\\n'
echo '[{"full_name":"team/project","archived":false}]'""")
        found = self.cli("clone", "--list", "--format=json")
        self.assertEqual(json.loads(found.stdout), ["github:team/project"])
        self.assertFalse((self.root / "comGithub").exists())
        self.cli("clone", "--list", "--all", "--yes", code=2)

    def test_agent_selected_clone_checks_the_discovered_destination_again(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "lab",
            "forges": {"lab": {"type": "gitlab", "dir": "managed", "host": "lab.example"}},
        }))
        parent = self.repo("managed/group/old", "git@lab.example:group/old.git")
        managed = self.root / "managed/group"
        (managed / "link").symlink_to(parent, target_is_directory=True)
        (managed / "occupied").mkdir()
        blocked = ["group/old/service", "group/link/service", "group/occupied"]
        offered = ["group/later/service", "group/safe"]
        entries = [{"path_with_namespace": slug, "archived": False} for slug in blocked + offered]
        self.tool("glab", f"""if [ "$1" = api ]; then
  echo '{json.dumps(entries)}'
else
  echo "$3" >> cloned
  git init -q "$4" && git -C "$4" remote add origin "git@lab.example:$3.git"
fi""")
        found = json.loads(self.cli("clone", "--list", "--format=json").stdout)
        self.assertEqual(found, ["lab:" + slug for slug in offered])
        self.assertFalse((self.root / "cloned").exists())
        later = self.repo("managed/group/later")
        selected = json.loads(self.cli("clone", found[0], "--format=json", code=1).stdout)
        self.assertIn("error", selected[0])
        batch = json.loads(self.cli("clone", *["lab:" + slug for slug in blocked],
                                    found[1], "lab:group/old", "--format=json", code=1).stdout)
        self.assertTrue(all("error" in row for row in batch[:3]))
        self.assertEqual([row["path"] for row in batch[3:]], [str(managed / "safe"), str(parent)])
        self.assertEqual((self.root / "cloned").read_text().splitlines(), ["group/safe"])
        for checkout in [parent, later]:
            self.assertFalse((checkout / "service").exists())
            self.assertEqual(self.git(checkout, "status", "--porcelain"), "")

    @unittest.skipIf(WINDOWS, "a Windows path cannot hold arbitrary bytes")
    def test_agent_reports_preserve_non_utf8_paths(self):
        root = self.root / os.fsdecode(b"layout-\xff")
        repo = self.repo(root / "comGithub/team/project", "git@github.com:team/project.git")
        (root / "forgemap.config.json").write_text("{}")
        calls = [
            (["path", "--cloned", "team/project"], ["path"]),
            (["info"], ["config", "root"]),
            (["config", "show"], ["cwd"]),
            (["clone", "team/project"], [0, "path"]),
            (["list", "--worktrees"], [0, "localPath"]),
            (["profile", "show", "team/project"], ["path"]),
            (["status"], [0, "localPath"]),
            (["import", root, "--no-remote-check", "--no-write-config"], ["derived", "root"]),
        ]
        for args, keys in calls:
            with self.subTest(args=args):
                doc = json.loads(self.cli(*args, "--format=json", cwd=root).stdout)
                for key in keys:
                    doc = doc[key]
                self.assertIsNone(doc)
                yaml = self.cli(*args, "--format=yaml", cwd=root).stdout
                self.assertRegex(yaml, rf"(?m)\b{keys[-1]}: null$")
        raw = subprocess.check_output(
            [os.environ["FORGEMAP_FIXTURE_BINARY"], "path", "--cloned", "team/project"],
            cwd=root, env=self.env,
        )
        self.assertEqual(raw, os.fsencode(repo) + b"\n")

        worktree = json.loads(self.cli("wt", "add", "topic", "--format=json", cwd=repo).stdout)
        self.assertEqual(worktree, {"branch": "topic", "path": None})
        self.assertEqual(
            json.loads(self.cli("path", "--cloned", "team/project@topic", "--format=json", cwd=root).stdout),
            {"path": None},
        )
        self.opener('printf %s "$1" > opened')
        self.assertEqual(json.loads(self.cli("open", "team/project", "--format=json", cwd=root).stdout),
                         {"opened": None})
        self.assertEqual((root / "opened").read_bytes(), os.fsencode(repo))

        misplaced = self.repo(root / "comGithub/old/misplaced", "git@github.com:team/correct.git")
        report = json.loads(self.cli("import", root, "--fix", "--no-remote-check", "--no-write-config",
                                     "--format=json", cwd=root).stdout)
        self.assertIn({"action": "move-folder", "from": None, "to": None}, report["applied"])
        self.assertFalse(misplaced.exists())
        self.assertTrue((root / "comGithub/team/correct/.git").is_dir())

    def test_agent_format_bypasses_shell_navigation(self):
        (self.root / "forgemap.config.json").write_text("{}")
        repo = self.repo("comGithub/team/project")
        self.link_forgemap()
        for shell in ("bash", "zsh", "fish", "powershell"):
            exe = find_shell("pwsh" if shell == "powershell" else shell)
            if not exe:
                continue
            with self.subTest(shell=shell):
                wrapper = self.cli("shell-init", shell, "--name", "fm").stdout
                invocation = "fm cd team/project --format=json"
                if shell == "powershell":
                    args = [exe, "-NoProfile", "-Command", MODULES + wrapper + "\n" + invocation + "\n(Get-Location).Path"]
                else:
                    args = [exe, "-c", PWD + wrapper + "\n" + invocation + "\npwd"]
                out = subprocess.run(args, cwd=self.root, env=self.env, capture_output=True,
                                     text=True, timeout=30, check=True)
                document, cwd = out.stdout.rstrip("\n").rsplit("\n", 1)
                self.assertEqual(json.loads(document), {"path": str(repo)})
                self.assertEqual(cwd, str(self.root))

    def test_slash_prefixed_repository_lookups(self):
        repo = self.repo("comGithub/team/infra")
        for command in [("profile", "show"), ("tag", "show")]:
            out = self.cli(*command, "--format=json", "/team/infra/")
            self.assertEqual(json.loads(out.stdout)["path"], str(repo))
        self.assertEqual(self.cli("open", "--print", "/github:team/infra").stdout.strip(),
                         "https://github.com/team/infra")
        self.cli("tag", "add", "new", "/team/infra/", code=1)

        self.link_forgemap()
        checkout = str(repo)
        if WINDOWS:
            checkout = subprocess.check_output(
                [str(GIT_HOME / "usr/bin/cygpath.exe"), "-u", checkout], env=self.env, text=True,
            ).strip()
        trace = (
            'printf "OSTYPE=%s MSYSTEM=%s\\n" "$OSTYPE" "${MSYSTEM-}" >&2; set -x; '
            if WINDOWS else ""
        )
        for step in (
            'forgemap cd "$1"; pwd',
            "forgemap path /infra",
            "forgemap path --cloned /infra",
            "forgemap cd /infra; pwd",
        ):
            with self.subTest(command=step):
                out = subprocess.run(
                    [BASH, "--noprofile", "--norc", "-ec",
                     PWD + 'wrapper=$(command forgemap shell-init bash); eval "$wrapper"; ' + trace + step,
                     "bash", checkout],
                    env=self.env, cwd=self.root, capture_output=True, text=True, timeout=30,
                )
                self.assertEqual(out.returncode, 0, (out.stdout, out.stderr))
                self.assertEqual(out.stdout.splitlines(), [str(repo)])

    def test_agent_management_reports(self):
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        repo = self.repo("comGithub/team/project", "git@github.com:team/project.git")
        self.tool("gh", "github_repo team/project")
        def report(*args):
            return json.loads(self.cli(*args, "--format=json").stdout)
        self.assertEqual(report("sync", "--dry-run")[0]["action"], "fetch")
        self.assertEqual(report("move", "--all", "--dry-run", "--no-remote-check")["moves"], [])
        self.assertEqual(report("delete", "team/project", "--dry-run")["deleted"], False)
        self.assertEqual(report("cleanup", "--dry-run")["candidates"], [str(repo)])
        self.assertEqual(report("profile", "show", "team/project")["path"], str(repo))
        self.assertEqual(report("open", "team/project", "--print")["url"], "https://github.com/team/project")
        self.assertEqual(report("config", "show")["configFile"], str(config))
        for sub in ("shell-init", "completion"):
            self.assertEqual(report(sub, "bash")["script"], self.cli(sub, "bash").stdout)
        self.assertTrue(repo.is_dir())

    def test_worktree_navigation(self):
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        main = self.repo("comGithub/team/project")
        external = self.root / "agent checkout"
        self.git(main, "worktree", "add", "-qb", "agents/topic", str(external))
        self.assertEqual(self.cli("wt", "agents/topic", cwd=main).stdout.strip(), str(external))
        self.assertEqual(self.cli("wt", "main", cwd=external).stdout.strip(), str(main))
        nested = external / "subdirectory"
        nested.mkdir()
        self.assertEqual(self.cli("wt", "main", cwd=nested).stdout.strip(), str(main))
        self.assertEqual(
            self.cli("path", "--cloned", "github:team/project@agents/topic").stdout.strip(),
            str(external),
        )

        self.cli("wt", "add", "new/branch", "--base", "main", cwd=external)
        added = main / ".worktrees/new/branch"
        self.assertEqual(self.git(added, "branch", "--show-current"), "new/branch")
        self.assertEqual(self.git(main, "status", "--porcelain"), "")
        self.cli("wt", "add", "new/branch", "--base", "HEAD", cwd=main, code=1)

        self.git(main, "worktree", "lock", str(external))
        rows = json.loads(self.cli("status", "--worktrees", "--format", "json").stdout)
        linked = next(row for row in rows if row["localPath"] == str(external))
        self.assertEqual(linked["status"]["branch"], "agents/topic")
        self.assertTrue(linked["locked"])
        piped = self.cli("list", "--worktrees").stdout.splitlines()
        self.assertCountEqual(piped, [str(main), str(external), str(added)])
        listing = self.cli("list", "--worktrees", "--format", "pretty").stdout
        for expected in [str(external), "agents/topic", "locked", str(added)]:
            self.assertIn(expected, listing)

        self.git(main, "remote", "add", "origin", "git@github.com:team/project.git")
        self.git(main, "update-ref", "refs/remotes/origin/main", "HEAD")
        self.tool("gh", "github_repo team/project")
        out = self.cli("wt", "remove", "agents/topic", "--yes", cwd=main, code=1)
        self.assertIn("locked", out.stderr)
        self.git(main, "worktree", "unlock", str(external))
        (external / "local-change").write_text("keep")
        strict = self.cli("status", "--worktrees", "--strict", "--format", "json", code=1)
        dirty = [r["localPath"] for r in json.loads(strict.stdout) if r["status"]["dirty"]]
        self.assertEqual(dirty, [str(external)])
        out = self.cli("wt", "remove", "agents/topic", "--yes", cwd=main, code=1)
        self.assertIn("uncommitted", out.stderr)
        self.cli("wt", "remove", "agents/topic", "--include-dirty", "--yes", cwd=main)
        self.assertFalse(external.exists())
        self.assertTrue(added.is_dir())
        self.git(main, "show-ref", "--verify", "refs/heads/agents/topic")

        self.link_forgemap()
        shell = subprocess.run(
            [BASH, "-ec", PWD + 'eval "$(forgemap shell-init bash)"; forgemap wt new/branch; pwd; forgemap cd team/project@main; pwd'],
            cwd=main, env=self.env, text=True, capture_output=True, check=True,
        )
        self.assertEqual(shell.stdout.splitlines(), [str(added), str(main)])

    def worktree_layout(self):
        """A project with worktrees beside it, in a folder of their own and inside it."""
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        team = self.root / "comGithub/team"
        main = self.repo(team / "app")
        (main / ".git/info/exclude").write_text(".worktrees/\n")
        paths = {"docs": team / "app-docs", "fix": team / "app.trees/fix",
                 "inner": main / ".worktrees/inner"}
        for branch, path in paths.items():
            self.git(main, "worktree", "add", "-qb", branch, path)
        self.git(paths["docs"], "checkout", "-q", "--detach")
        other = self.repo(team / "other")
        stray = self.repo(team / "app.trees/stray/install")
        return main, paths, other, stray

    def lines(self, *args):
        """The tree without its lines, as indent and text."""
        return self.lines_of(self.cli(*args).stdout)

    def test_worktrees_belong_to_their_project(self):
        main, trees, other, stray = self.worktree_layout()
        shown = [main, other, stray]
        for args in (["list"], ["list", "--format=path"]):
            self.assertEqual(self.cli(*args).stdout.splitlines(), [str(p) for p in shown])
        self.assertEqual(self.cli("list", "--format=slug").stdout.splitlines(),
                         ["team/app", "team/other", "team/app.trees/stray/install"])
        row = {"forge": "github", "owner": "team", "repo": "app", "localPath": str(main)}
        for command in (["list"], ["status"], ["status", "--no-cache"]):
            rows = json.loads(self.cli(*command, "--format=json").stdout)
            self.assertEqual([r["localPath"] for r in rows], [str(p) for p in shown], command)
            self.assertEqual({k: rows[0][k] for k in row}, row)
            self.assertIn(f"localPath: {other}", self.cli(*command, "--format=yaml").stdout)
        texts = [text for _, text in self.lines("list", "--format=pretty")]
        self.assertEqual(texts, ["github", "team", f"app  {main}  +3 worktrees", f"other  {other}",
                                 "team/app.trees/stray", f"install  {stray}"])
        status = self.cli("status").stdout
        self.assertRegex(status, r"─app  ↑\? ↓\?  ✓  main  .*  \+3 worktrees\n")
        self.assertNotIn("app-docs", status)

        # Only the shown checkouts count for a strict status.
        (trees["docs"] / "change").write_text("dirty")
        self.cli("status", "--strict")
        self.cli("status", "--strict", "--worktrees", code=1)
        self.git(main, "worktree", "remove", trees["fix"])
        self.git(main, "worktree", "remove", trees["inner"])
        self.assertIn(f"app  {main}  +1 worktree\n", self.cli("list", "--format=pretty").stdout)

    def test_worktrees_are_nested_below_their_project(self):
        main, trees, other, stray = self.worktree_layout()
        head = self.git(main, "rev-parse", "HEAD")
        self.git(main, "worktree", "lock", trees["fix"])
        # The worktrees keep the order of Git, which sorts the separator differently on Windows.
        listed = re.findall(r"(?m)^worktree (.*)", self.git(main, "worktree", "list", "--porcelain"))
        linked = [Path(path) for path in listed[1:]]
        self.assertCountEqual(linked, trees.values())
        texts = {trees["docs"]: f"app-docs  {trees['docs']}  detached {head[:7]}",
                 trees["fix"]: f"fix  {trees['fix']}  fix  locked",
                 trees["inner"]: f"inner  {trees['inner']}  inner"}
        rows = self.lines("list", "--worktrees", "--format=pretty")
        level = {text.split("  ")[0]: indent for indent, text in rows}
        self.assertEqual([text for _, text in rows[:7]], [
            "github", "team", f"app  {main}  main", *(texts[path] for path in linked), f"other  {other}  main"])
        for name in ("app-docs", "fix", "inner"):
            self.assertGreater(level[name], level["app"])
        self.assertEqual(level["app"], level["other"])
        self.assertEqual(len(self.lines("list", "--worktrees", "--format=pretty", "--limit=2")), 4)

        paths = [str(p) for p in [main, *linked, other, stray]]
        self.assertEqual(self.cli("list", "--worktrees").stdout.splitlines(), paths)
        rows = json.loads(self.cli("list", "--worktrees", "--format=json").stdout)
        self.assertEqual([r["localPath"] for r in rows], paths)
        docs = str(trees["docs"])
        self.assertEqual(rows[paths.index(docs)], {"forge": "github", "owner": "team", "repo": "app",
                                   "localPath": docs, "branch": None, "head": head,
                                   "locked": False, "prunable": False})
        # A selected worktree stands for its project.
        rows = json.loads(self.cli("list", "app-docs", "--worktrees", "--format=json").stdout)
        self.assertEqual([r["localPath"] for r in rows], paths[:4])
        self.assertEqual({r["repo"] for r in rows}, {"app"})

        (trees["fix"] / "change").write_text("dirty")
        rows = self.lines("status", "--worktrees")
        level = {text.split("  ")[0]: indent for indent, text in rows}
        self.assertGreater(level["fix"], level["app"])
        line, = [text for _, text in rows if text.startswith("fix  ")]
        self.assertRegex(line, rf"^fix  ↑\? ↓\?  ●  fix  .*  locked  {re.escape(str(trees['fix']))}$")

    def test_a_project_stands_for_the_repositories_in_its_worktree_folder(self):
        main = self.repo("comGithub/team/app", "https://github.com/team/app")
        folder = self.root / "comGithub/team/app.worktrees"
        self.git(main, "worktree", "add", "-qb", "topic", folder / "topic")
        stray = [folder / "direct", folder / "run/install"]
        # There is no project for this folder.
        lone = self.root / "comGithub/team/gone.worktrees/kept"
        for path in (*stray, lone):
            path.mkdir(parents=True)
            self.git(path, "init", "-q")

        def paths(*args):
            rows = json.loads(self.cli(*args, "--format=json").stdout)
            return sorted(row["localPath"] for row in rows)

        for command in ("list", "status"):
            with self.subTest(command=command):
                self.assertEqual(paths(command), sorted(map(str, (main, lone))))
                everything = sorted(map(str, (main, folder / "topic", *stray, lone)))
                self.assertEqual(paths(command, "--worktrees"), everything)
                text = [line for _, line in self.lines(command, "--worktrees", "--format=pretty")]
                self.assertEqual([line.split("  ")[0] for line in text],
                                 ["github", "team", "app", "topic", "direct", "install",
                                  "team/gone.worktrees", "kept"])
                self.assertEqual([line.split("  ")[0] for line in text if "separate repository" in line],
                                 ["direct", "install"])
        self.assertEqual(paths("list", "install"), [str(stray[1])])
        self.assertIn("+1 worktree", self.cli("list", "--format=pretty").stdout)
        # A project that Git cannot use stands only for itself.
        self.git(main, "config", "core.bare", "true")
        self.assertEqual(paths("list"), sorted(map(str, (main, folder / "topic", *stray, lone))))

    def test_a_query_still_finds_worktrees(self):
        main, trees, other, stray = self.worktree_layout()
        docs, fix = str(trees["docs"]), str(trees["fix"])
        for query, found in [("app-docs", [docs]), ("team/app-docs", [docs]), ("fix", [fix]),
                             ("other", [str(other)])]:
            self.assertEqual(self.cli("list", query).stdout.splitlines(), found)
            rows = json.loads(self.cli("status", "--query", query, "--format=json").stdout)
            self.assertEqual([r["localPath"] for r in rows], found)
        # A project that matches stands for its worktrees, even if they match as well.
        found = [str(main), str(stray)]
        for command in (["list", "app"], ["status", "--query", "app"]):
            rows = json.loads(self.cli(*command, "--format=json").stdout)
            self.assertEqual([r["localPath"] for r in rows], found)
            yaml = self.cli(*command, "--format=yaml").stdout
            self.assertEqual(re.findall(r"\brepo: (.*)", yaml), ["app", "install"])
        self.assertEqual(self.cli("list", "app").stdout.splitlines(), found)
        self.assertEqual(self.cli("list", "app", "--format=slug").stdout.splitlines(),
                         ["team/app", "team/app.trees/stray/install"])
        tree = self.cli("list", "app", "--format=pretty").stdout
        self.assertIn(f"app  {main}  +3 worktrees\n", tree)
        self.assertNotIn("app-docs", tree)
        self.assertRegex(self.cli("status", "--query=app").stdout, r"─app  .*  \+3 worktrees\n")

        # The exact name of a worktree counts, although its project and another one match fuzzily.
        exact = self.root / "comGithub/team/ap"
        self.git(main, "worktree", "add", "-qb", "exact", exact)
        another = self.repo("comGithub/team/a-p-p-docs")
        for query in ("ap", "AP", "team/ap", "github:team/ap"):
            for command in (["list", query], ["status", "--no-cache", "--query", query]):
                rows = json.loads(self.cli(*command, "--format=json").stdout)
                paths = [r["localPath"] for r in rows]
                self.assertIn(str(exact), paths, command)
                self.assertNotIn(docs, paths, command)
        self.assertIn(str(main), self.cli("list", "ap").stdout.splitlines())
        rows = self.lines("list", "ap", "--format=pretty")
        app = next(i for i, (_, text) in enumerate(rows) if text == f"app  {main}  +3 worktrees")
        self.assertEqual(rows[app + 1][1], f"ap  {exact}  exact")
        self.assertGreater(rows[app + 1][0], rows[app][0])
        self.assertCountEqual(self.cli("list", "app-docs").stdout.splitlines(), [docs, str(another)])
        self.git(main, "worktree", "remove", exact)
        remove_tree(another)

        head = self.git(main, "rev-parse", "--short=7", "HEAD")
        rows = self.lines("list", "app-docs", "--format=pretty")
        self.assertEqual([text for _, text in rows], [
            "github", "team", f"app  {main}  +2 worktrees", f"app-docs  {docs}  detached {head}"])
        self.assertGreater(rows[3][0], rows[2][0])
        self.assertIn("worktree of github:team/app", self.cli("status", "--query=app-docs").stdout)
        # The project is not part of this selection, so it cannot stand for the worktree.
        self.assertEqual(self.cli("list", "--filter=team/app.trees").stdout, fix + "\n")

        for name, path in (("app-docs", docs), ("team/app-docs", docs), ("fix", fix)):
            self.assertEqual(self.cli("path", name).stdout, path + "\n")
            self.assertEqual(self.cli("path", "--cloned", name).stdout, path + "\n")
            self.assertEqual(self.cli("pick", name).stdout, path + "\n")
            self.assertEqual(json.loads(self.cli("cd", name, "--format=json").stdout), {"path": path})
        self.opener('printf %s "$1" > opened')
        self.cli("open", "app-docs")
        self.assertEqual((self.root / "opened").read_text(), docs)

    def test_checkouts_without_a_project_in_the_layout_stay_visible(self):
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        team = self.root / "comGithub/team"
        outside = self.repo("outside/app")
        linked = team / "linked"
        self.git(outside, "worktree", "add", "-qb", "topic", linked)
        self.assertEqual(self.cli("list").stdout, f"{linked}\n")
        self.assertIn(f"linked  {linked}  worktree of {outside}\n",
                      self.cli("list", "--format=pretty").stdout)
        self.assertEqual([text for _, text in self.lines("list", "--worktrees", "--format=pretty")],
                         ["github", "team", f"app  {outside}  main", f"linked  {linked}  topic"])
        self.git(outside, "worktree", "remove", linked)

        main = self.repo(team / "main")
        relative = team / "relative"
        self.git(main, "worktree", "add", "-qb", "relative", relative)
        admin = main / ".git/worktrees/relative"
        # Git hides this file on Windows, and Python cannot overwrite a hidden one.
        (relative / ".git").unlink()
        (relative / ".git").write_text("gitdir: ../main/.git/worktrees/relative\n")
        (admin / "gitdir").write_text("../../../../relative/.git\n")
        self.assertEqual(self.cli("list").stdout, f"{main}\n")

        if WINDOWS:
            # Every spelling that Windows accepts names the same folders.
            (admin / "gitdir").write_text(f"{str(relative).upper()}\\.GIT\n")
            (relative / ".git").write_text(f"gitdir: {admin.as_posix().upper()}\n")
            self.assertEqual(self.cli("list").stdout, f"{main}\n")
            self.assertIn(f"main  {main}  +1 worktree\n", self.cli("list", "--format=pretty").stdout)

        # Git does not list a copy, and it has no folder for a pruned worktree.
        (admin / "gitdir").write_text(f"{relative.as_posix()}/.git\n")
        (relative / ".git").write_text(f"gitdir: {admin.as_posix()}\n")
        copy = team / "copy"
        shutil.copytree(relative, copy)
        for args in (["list"], ["list", "--worktrees"]):
            self.assertIn(f"{copy}\n", self.cli(*args).stdout)
            self.assertIn(f"copy  {copy}", self.cli(*args, "--format=pretty").stdout)
        rows = json.loads(self.cli("status", "--worktrees", "--format=json").stdout)
        self.assertEqual({r["localPath"] for r in rows}, {str(p) for p in (copy, main, relative)})
        self.assertRegex(self.cli("status", "--worktrees").stdout, r"─copy  .*  unregistered worktree\n")
        remove_tree(copy)
        remove_tree(admin)
        self.assertEqual(self.cli("list").stdout.splitlines(), [str(main), str(relative)])

    def check_unusable_project(self, damage, detected=True):
        main, trees, other, stray = self.worktree_layout()
        damage(main, trees)
        # With a broken config, Git cannot list the worktrees from anywhere.
        if not detected:
            del trees["inner"]
        linked = {str(path) for path in trees.values()}
        docs = str(trees["docs"])
        # The scan stops at a repository, so it never had the inner worktree.
        scanned = {str(main), docs, str(trees["fix"]), str(other), str(stray)}

        expected = scanned if detected else {str(main), str(other), str(stray)}
        self.assertEqual(set(self.cli("list").stdout.splitlines()), expected)
        rows = json.loads(self.cli("list", "--format=json").stdout)
        self.assertEqual({r["localPath"] for r in rows}, expected)
        tree = self.cli("list", "--format=pretty").stdout
        self.assertIn(f"app  {main}  +{1 if detected else 3} worktree", tree)
        self.assertEqual(f"app-docs  {docs}  worktree of github:team/app\n" in tree, detected)

        (trees["docs"] / "change").write_text("dirty")
        rows = json.loads(self.cli("status", "--no-cache", "--format=json", code=1).stdout)
        self.assertEqual(len(rows), len(scanned))
        self.assertEqual({r["localPath"] for r in rows}, scanned)
        self.assertEqual([r["localPath"] for r in rows if r["error"]], [str(main)])
        tree = self.cli("status", "--no-cache", code=1).stdout
        self.assertRegex(tree, r"─app  git .* failed in .*  \+1 worktree\n")
        self.assertRegex(tree, r"─app-docs  .*●.*  worktree of github:team/app\n")

        rows = json.loads(self.cli("status", "--worktrees", "--format=json", code=1).stdout)
        self.assertEqual(sorted(r["localPath"] for r in rows),
                         sorted([str(main), *linked, str(other), str(stray)]))
        self.assertEqual([r["localPath"] for r in rows if r["error"]], [str(main)])
        rows = self.lines_of(self.cli("status", "--worktrees", code=1).stdout)
        level = {text.split("  ")[0]: indent for indent, text in rows}
        self.assertGreater(level["app-docs"], level["app"])

        out = self.cli("list", "--worktrees", code=1)
        usable = sorted([*linked, str(other), str(stray)])
        self.assertEqual(sorted(out.stdout.splitlines()), usable)
        self.assertIn(f"failed in {main}\n", out.stderr)
        self.assert_formats_agree(usable)
        self.assertIn("  worktree of github:team/app\n",
                      self.cli("list", "--worktrees", "--format=pretty", code=1).stdout)

        # Its project has other usable worktrees as long as they exist.
        if detected:
            self.assertIn("Multiple matching worktrees",
                          self.cli("pick", "--worktrees", "app-docs", code=1).stderr)
        for name in linked - {docs}:
            remove_tree(Path(name))
        self.assertEqual(self.cli("pick", "--worktrees", "app-docs").stdout, docs + "\n")

    def test_a_bare_project_does_not_hide_its_worktrees(self):
        self.check_unusable_project(lambda main, _: self.git(main, "config", "core.bare", "true"))

    def test_a_bare_setting_for_one_worktree_does_not_hide_the_others(self):
        def damage(main, _):
            self.git(main, "config", "extensions.worktreeConfig", "true")
            self.git(main, "config", "--worktree", "core.bare", "true")

        self.check_unusable_project(damage)

    def test_a_bare_hub_does_not_hide_its_worktrees(self):
        def damage(main, trees):
            (main / ".git").rename(main / ".bare")
            (main / ".git").write_text("gitdir: ./.bare\n")
            self.git(main / ".bare", "config", "core.bare", "true")
            self.git(main / ".bare", "worktree", "repair", *trees.values())

        self.check_unusable_project(damage)

    def test_an_empty_head_does_not_hide_the_worktrees(self):
        self.check_unusable_project(lambda main, _: (main / ".git/HEAD").write_text(""))

    def test_a_broken_worktree_config_does_not_hide_the_worktrees(self):
        def damage(main, _):
            self.git(main, "config", "extensions.worktreeConfig", "true")
            (main / ".git/config.worktree").write_text("[broken\n")

        # Only Git itself notices this one.
        self.check_unusable_project(damage, detected=False)

    def test_git_ignores_the_worktree_config_without_its_extension(self):
        main, trees, other, stray = self.worktree_layout()
        (main / ".git/config.worktree").write_text("[core]\n\tbare = true\n")
        shown = [str(main), str(other), str(stray)]
        for value, hides in ((None, True), ("false", True), ("true", False)):
            if value:
                self.git(main, "config", "extensions.worktreeConfig", value)
            with self.subTest(extension=value):
                usable = self.git(main, "rev-parse", "--is-bare-repository") == "false"
                self.assertEqual(usable, hides)
                self.assertEqual(self.cli("list").stdout.splitlines() == shown, hides)
        # The value for this checkout wins over the shared one.
        self.git(main, "config", "core.bare", "true")
        (main / ".git/config.worktree").write_text("[core]\n\tbare = false\n")
        self.assertEqual(self.cli("list").stdout.splitlines(), shown)

    def lines_of(self, text):
        rows = [re.match(r"([ │├└─]*)(.*)", line).groups() for line in text.splitlines() if line]
        return [(len(indent), text) for indent, text in rows]

    def assert_formats_agree(self, paths):
        """A partial `list --worktrees` has the same entries and exit code in every format."""
        for format in ("pretty", "path", "slug", "json", "yaml"):
            out = self.cli("list", "--worktrees", "--format", format, code=1)
            self.assertIn("error: Could not inspect every checkout", out.stderr)
            if format == "pretty":
                found = re.findall(rf"  ({re.escape(str(self.root))}\S+)", out.stdout)
            elif format == "json":
                found = [r["localPath"] for r in json.loads(out.stdout)]
            elif format == "yaml":
                found = re.findall(r"localPath:", out.stdout)
                self.assertEqual(len(found), len(paths))
                continue
            else:
                found = out.stdout.splitlines()
            self.assertEqual(len(found), len(paths), format)
            if format != "slug":
                self.assertEqual(sorted(found), sorted(paths), format)

    def test_a_broken_entry_does_not_stop_the_others(self):
        main, trees, other, stray = self.worktree_layout()
        # Git forgot this worktree, and the main checkout of the next one is gone.
        remove_tree(main / ".git/worktrees/app-docs")
        orphan = self.root / "comGithub/team/orphan"
        gone = self.repo("comGithub/team/gone")
        self.git(gone, "worktree", "add", "-qb", "orphan", orphan)
        remove_tree(gone)
        usable = [str(p) for p in (main, trees["fix"], trees["inner"], other, stray)]
        self.assert_formats_agree(usable)
        broken = {str(trees["docs"]), str(orphan)}
        errors = self.cli("list", "--worktrees", code=1).stderr
        for path in broken:
            self.assertIn(f"failed in {path}\n", errors)
        rows = json.loads(self.cli("status", "--worktrees", "--format=json", code=1).stdout)
        self.assertEqual({r["localPath"] for r in rows}, {*usable, *broken})
        self.assertEqual({r["localPath"] for r in rows if r["error"]}, broken)

        # The project and all of its worktrees fail.
        (main / ".git/HEAD").write_text("")
        (main / ".git/worktrees/fix/HEAD").write_text("")
        (main / ".git/worktrees/inner/HEAD").write_text("")
        self.assert_formats_agree([str(other), str(stray)])
        rows = json.loads(self.cli("status", "--worktrees", "--format=json", code=1).stdout)
        self.assertEqual({r["localPath"] for r in rows if r["error"]},
                         {*broken, str(main), str(trees["fix"])})

    def test_a_project_stands_only_for_worktrees_in_its_count(self):
        main, trees, other, stray = self.worktree_layout()
        docs = trees["docs"]
        outside = self.repo("outside/app")
        linked = self.root / "comGithub/team/linked"
        self.git(outside, "worktree", "add", "-qb", "topic", linked)
        # Both name another repository of the layout as theirs.
        for admin in (main / ".git/worktrees/app-docs", outside / ".git/worktrees/linked"):
            (admin / "commondir").write_text(f"{other.as_posix()}/.git\n")
        # Git does not list a worktree without this file.
        (main / ".git/worktrees/fix/gitdir").unlink()
        shown = [main, docs, linked, other, trees["fix"], stray]
        self.assertEqual(self.cli("list").stdout.splitlines(), [str(p) for p in shown])
        tree = self.cli("list", "--format=pretty").stdout
        self.assertIn(f"other  {other}\n", tree)
        for path in (docs, linked, trees["fix"]):
            self.assertIn(f"{path.name}  {path}  unregistered worktree\n", tree)
        paths = sorted(str(p) for p in [*shown, trees["inner"]])
        self.assertEqual(sorted(self.cli("list", "--worktrees").stdout.splitlines()), paths)
        rows = json.loads(self.cli("status", "--worktrees", "--format=json").stdout)
        self.assertEqual(sorted(r["localPath"] for r in rows), paths)

    def test_status_names_only_the_selected_forge(self):
        config = self.root / "forgemap.config.json"
        config.write_text(json.dumps({"defaultForge": "a", "forges": {
            name: {"type": "git", "host": f"{name}.test", "dir": name} for name in "ab"}}))
        self.env["FORGEMAP_CONFIG"] = str(config)
        main = self.repo("a/team/app")
        linked = self.root / "b/team/app-docs"
        self.git(main, "worktree", "add", "-qb", "docs", linked)
        rows = self.lines("status", "--worktrees", "--forge=b")
        self.assertEqual([text.split("  ")[0] for _, text in rows], ["b", "team", "app", "app-docs"])
        rows = json.loads(self.cli("status", "--worktrees", "--forge=b", "--format=json").stdout)
        self.assertEqual([(r["forge"], r["localPath"]) for r in rows],
                         [("b", str(main)), ("b", str(linked))])
        rows = self.lines("status", "--worktrees")
        self.assertEqual([text.split("  ")[0] for _, text in rows], ["a", "team", "app", "app-docs"])

    @unittest.skipIf(WINDOWS, "a Windows path cannot hold control characters")
    def test_names_cannot_control_the_terminal(self):
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        self.tool("gh", "exit 1")
        evil = self.repo("comGithub/team/e\x1b[2Jvil", "git@github.com:team/new.git")
        self.git(evil, "worktree", "add", "-qb", "topic", self.root / "w\x1b[2Jt")
        remove_tree(self.root / "w\x1b[2Jt")
        second = self.repo("comGithub/team/e\x1b[2Jvil2")
        (self.root / "comGithub/team/emp\x1b[2Jty").mkdir()
        shown = "e\\u{1b}[2Jvil"
        for args, code, expected in [
            (["validate"], None, [shown, "emp\\u{1b}[2Jty holds no git repo"]),
            (["cleanup", "--dry-run", "--days=0"], 0, ["w\\u{1b}[2Jt", "team/emp\\u{1b}[2Jty\n"]),
            (["move", "--all", "--dry-run", "--no-remote-check"], 0, [shown]),
            (["sync", "--dry-run"], 0, [f"Would fetch team/{shown}\n"]),
            (["pick"], 1, [f"\n  github:team/{shown}\n  github:team/{shown}2\n"]),
            (["exec", "--", "sh", "-c", "echo text >&2; exit 3"], 1,
             [f"github:team/{shown}: text\n", f"github:team/{shown}: Exited with code 3\n"]),
            (["worktree", "list", "--config", "no\x1b[2Jne"], 1, ["no\\u{1b}[2Jne"]),
        ]:
            with self.subTest(args=args):
                out = subprocess.run([os.environ["FORGEMAP_FIXTURE_BINARY"], *args], env=self.env,
                                     cwd=self.root, stdin=subprocess.DEVNULL, capture_output=True, text=True)
                if code is not None:
                    self.assertEqual(out.returncode, code, out.stderr)
                text = out.stdout + out.stderr
                self.assertNotIn("\x1b", text)
                for part in expected:
                    self.assertIn(part, text)
        # Output for programs keeps the real names.
        self.assertEqual(self.cli("list").stdout.splitlines(), [str(evil), str(second)])
        rows = json.loads(self.cli("sync", "--dry-run", "--format=json").stdout)
        self.assertEqual(rows[0]["slug"], "team/e\x1b[2Jvil")

    def test_color_can_stand_before_the_command_or_the_name(self):
        main, trees, *_ = self.worktree_layout()
        docs = str(trees["docs"])
        self.link_forgemap()
        for shell in ("bash", "zsh", "fish", "powershell"):
            exe = find_shell("pwsh" if shell == "powershell" else shell)
            if not exe:
                continue
            wrapper = self.cli("shell-init", shell, "--name", "fm").stdout
            # A file needs no quotes for a Windows command line.
            script = self.root / ("check.ps1" if shell == "powershell" else "check")
            option = ["-NoProfile", "-File"] if shell == "powershell" else []
            where = "(Get-Location).Path" if shell == "powershell" else "pwd"
            setup = SETUP.get(shell, "")
            for start, line, expected in [
                (self.root, "fm cd app-docs", docs),
                (self.root, "fm cd app-docs --color never", docs),
                (self.root, "fm cd --color never app-docs", docs),
                (self.root, "fm cd --color=never app-docs", docs),
                (self.root, "fm --color never cd app-docs", docs),
                (self.root, "fm --color=always cd app-docs", docs),
                (main, "fm wt inner", str(trees["inner"])),
                (main, "fm --color always wt inner", str(trees["inner"])),
                (main, "fm --color=always worktree inner", str(trees["inner"])),
                (self.root, "fm --color never list other", str(self.root)),
                (self.root, "fm --color never cd", str(self.root)),
                (self.root, "fm cd --color=never", str(self.root)),
            ]:
                with self.subTest(shell=shell, line=line):
                    script.write_text(f"{setup}{wrapper}\n{line}\n{where}\n")
                    out = subprocess.run([exe, *option, script], cwd=start, env=self.env,
                                         stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
                    self.assertEqual(out.stdout.splitlines()[-1], expected, out.stderr)
                    if line.startswith("fm --color never list"):
                        self.assertEqual(out.stdout.splitlines()[0], str(main.parent / "other"))
                    elif "cd" in line.split()[-1:] or line == "fm cd --color=never":
                        self.assertIn("error: Multiple matching worktrees", out.stderr)
                    else:
                        self.assertEqual(out.stderr, "")

    def test_the_shell_function_works_with_set_u(self):
        main, trees, *_ = self.worktree_layout()
        self.link_forgemap()
        for shell in ("bash", "zsh"):
            exe = find_shell(shell)
            if not exe:
                continue
            wrapper = self.cli("shell-init", shell, "--name", "fm").stdout
            script = self.root / "check"
            for line, cwd, error in [
                ("fm", main, "Usage:"),
                ("fm cd", main, "Multiple matching worktrees"),
                ("fm cd --color", main, "a value is required"),
                ("fm --color", main, "a value is required"),
                ("fm --color=never", main, "Usage:"),
                ("fm --color never cd", main, "Multiple matching worktrees"),
                ("fm wt", main, "Multiple matching worktrees"),
                ("fm clone", main, ""),
                ("fm cd app-docs", trees["docs"], None),
                ("fm wt inner", trees["inner"], None),
            ]:
                with self.subTest(shell=shell, line=line):
                    script.write_text(f"{PWD}{wrapper}\nset -u\n{line}\npwd\n")
                    out = subprocess.run([exe, script], cwd=main, env=self.env,
                                         stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
                    for text in ("unbound variable", "parameter not set"):
                        self.assertNotIn(text, out.stderr)
                    self.assertEqual(out.stdout.splitlines()[-1:], [str(cwd)], out.stderr)
                    if error is None:
                        self.assertEqual(out.stderr, "")
                    else:
                        self.assertIn(error, out.stdout + out.stderr)

    def test_listing_starts_no_git_process_for_a_repository(self):
        main, trees, *_ = self.worktree_layout()
        log = self.home / "git.log"
        self.tool("git", 'echo "$*" >> "$HOME/git.log"; exec /usr/bin/git "$@"')
        for format in ("pretty", "path", "slug", "json", "yaml"):
            self.cli("list", "--format=" + format)
            self.assertNotIn("comGithub", log.read_text() if log.exists() else "")
        # This also holds if a project cannot stand for its worktrees.
        self.git(main, "config", "core.bare", "true")
        log.unlink(missing_ok=True)
        self.assertIn(f"app-docs  {trees['docs']}", self.cli("list", "--format=pretty").stdout)
        self.assertNotIn("worktree", log.read_text() if log.exists() else "")
        self.git(main, "config", "core.bare", "false")
        self.cli("list", "--worktrees", "--format=pretty")
        self.assertIn("worktree list", log.read_text())

    def test_color_only_styles_text_for_people(self):
        main, trees, *_ = self.worktree_layout()
        self.tool("gh", "exit 1")
        (trees["docs"] / "change").write_text("dirty")
        (main / "notes").write_text("first\x1b[2J Needle and needle\n")
        self.git(main, "add", "notes")
        codes = re.compile(r"\x1b\[[0-9;]*m")
        for args, code in [
            (["list", "--format=pretty"], 0), (["list", "--format=pretty", "--worktrees"], 0),
            (["status"], 0), (["status", "--worktrees"], 0), (["stats"], 0), (["validate"], 0),
            (["grep", "needle", "--ignore-case"], 0), (["exec", "--", "git", "log", "-1"], 0),
            (["list", "--help"], 0), (["unknown"], 2), (["path", "absent"], 1),
            (["import", "--no-remote-check", "--no-write-config", str(self.root)], 0),
            (["move", "--no-remote-check", "--dry-run", "team/app-docs"], 0),
        ]:
            with self.subTest(args=args):
                plain = self.cli(*args, code=code)
                painted = self.cli("--color", "always", *args, code=code)
                for before, after in ((plain.stdout, painted.stdout), (plain.stderr, painted.stderr)):
                    self.assertNotIn("\x1b", before)
                    # Nothing but styles and the symbols of messages differs.
                    after = re.sub(r"(?m)^\x1b\S*[✔ℹ⚠✖](?:\x1b\[0m)? ", "", after)
                    self.assertEqual(codes.sub("", after), before)
                    self.assertNotIn("\x1b[2J", after)
                self.assertRegex(painted.stdout + painted.stderr, codes)
        found = self.cli("grep", "needle", "--ignore-case", "--color=always").stdout
        self.assertIn("\\u{1b}[2J \x1b[1m\x1b[31mNeedle\x1b[0m and \x1b[1m\x1b[31mneedle\x1b[0m\n", found)

    def test_messages_have_a_symbol_only_with_color(self):
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        new = self.root / "comGithub/team/new"
        self.tool("gh", """
case "$1 $2 $3" in
    "repo clone team/new") git init -qb main "$4" && git -C "$4" commit -qm seed --allow-empty &&
        git -C "$4" remote add origin https://github.com/team/new.git;;
    *) exit 1;;
esac""")
        green, cyan, yellow, red = ("\x1b[32m✔\x1b[0m ", "\x1b[36mℹ\x1b[0m ", "\x1b[33m⚠\x1b[0m ",
                                    "\x1b[1m\x1b[31m✖\x1b[0m ")
        failed = "\x1b[1m\x1b[31m✖ error:\x1b[0m "

        def dirty():
            (new / "change").write_text("dirty")

        def stale():
            config.write_text(json.dumps({**json.loads(config.read_text()), "profiles": {"me": {"user.name": "Me"}}}))

        for prepare, args, code, symbol, text in [
            (lambda: remove_tree(new, ignore_errors=True), ["clone", "team/new"], 0, green, "Cloned github:team/new"),
            (None, ["clone", "team/new"], 0, cyan, f"Already cloned at {new}"),
            (None, ["clone", "team/absent"], 1, red, "Clone failed"),
            (None, ["move", "--all", "--no-remote-check"], 0, cyan, "Nothing to move."),
            (None, ["cleanup", "--dry-run"], 0, cyan, "Nothing to delete."),
            (None, ["status", "--query=absent"], 0, cyan, "No repos to report on."),
            (None, ["backup", "backup.json"], 0, green, None),
            (dirty, ["sync", "--pull"], 0, yellow, "team/new — skipped (dirty)"),
            (None, ["exec", "--", "false"], 1, red, "github:team/new: Exited with code 1"),
            (None, ["path", "--cloned", "absent"], 1, failed, None),
            (None, ["absent"], 2, red, None),
            (stale, ["list"], 0, yellow, "Git profile files are stale; run forgemap profile apply"),
        ]:
            with self.subTest(args=args):
                outputs = {}
                for color in ("never", "always"):
                    if prepare:
                        prepare()
                    outputs[color] = subprocess.run(
                        [os.environ["FORGEMAP_FIXTURE_BINARY"], *args[:1], "--color", color, *args[1:]], env=self.env,
                        cwd=self.root, stdin=subprocess.DEVNULL, capture_output=True, text=True)
                    self.assertEqual(outputs[color].returncode, code, outputs[color].stderr)
                plain, painted = outputs["never"].stderr, outputs["always"].stderr
                self.assertNotRegex(plain, "[\x1b✔ℹ⚠✖]")
                self.assertIn(symbol, painted)
                if text:
                    self.assertIn(text + "\n", plain)
                    self.assertIn(symbol + text + "\n", painted)
                if args[0] in ("clone", "list", "path"):
                    self.assertEqual(outputs["never"].stdout, outputs["always"].stdout)

    @unittest.skipIf(WINDOWS, "needs a Unix terminal")
    def test_prompts_follow_the_color_choice(self):
        import pty
        import select

        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        first = self.repo("comGithub/team/first")
        self.repo("comGithub/team/second", "https://github.com/team/renamed")

        def prompt(args, keys, color=(), **env):
            master, slave = pty.openpty()
            run = subprocess.Popen([os.environ["FORGEMAP_FIXTURE_BINARY"], *args, *color], cwd=self.root,
                                   env={"TERM": "xterm", **self.env, **env}, stdin=slave, stderr=slave,
                                   stdout=subprocess.PIPE)
            text = b""

            def read(timeout):
                """Whether the terminal had more to read."""
                nonlocal text
                ready = select.select([master], [], [], timeout)[0]
                if ready:
                    text += os.read(master, 65536)
                return bool(ready)

            try:
                while b"Select" not in text and b"Move these" not in text:
                    self.assertTrue(read(20), text)
                os.write(master, keys)
                out = run.communicate(timeout=20)[0]
                while read(0):
                    pass
            finally:
                run.kill()
                os.close(slave)
                os.close(master)
            return out.decode(), text.decode()

        styles = r"\x1b\[[0-9;]*m"
        for args, keys, expected in [
            (["pick"], b"j\r", f"{first}\n"),
            (["pick", "--worktrees"], b"j\r", f"{first}\n"),
            (["move", "--all", "--no-remote-check"], b"n", None),
        ]:
            for color, env, painted in [
                ((), {}, True), (("--color=never",), {}, False), (("--color=always",), {}, True),
                ((), {"NO_COLOR": "1"}, False), (("--color=always",), {"NO_COLOR": "1"}, True),
                (("--color=always",), {"TERM": "dumb"}, True), ((), {"TERM": "dumb"}, False),
                ((), {"TERM": "dumb", "CLICOLOR_FORCE": "1"}, False),
            ]:
                with self.subTest(args=args, color=color, env=env):
                    out, text = prompt(args, keys, color, **env)
                    (self.assertRegex if painted else self.assertNotRegex)(text, styles)
                    self.assertEqual("›" in text or "❯" in text, painted)
                    if expected:
                        self.assertEqual(out, expected)

    @unittest.skipIf(WINDOWS, "needs a Unix terminal")
    def test_the_active_row_is_visible_without_its_color(self):
        import pty
        import select

        (self.root / "forgemap.config.json").write_text("{}")
        names = ["one", "three", "two"]
        found = json.dumps([{"full_name": f"team/{name}", "archived": False} for name in names])
        self.tool("gh", f"""
if test "$1 $2" = "repo clone"; then
    git init -q "$4" && git -C "$4" remote add origin "https://github.com/$3.git"
else
    printf 'HTTP/2.0 200 OK\\r\\n\\r\\n%s' '{found}'
fi""")
        checked = "[x]"
        for color, active in (("always", "❯"), ("never", ">")):
            with self.subTest(color=color):
                remove_tree(self.root / "comGithub", ignore_errors=True)
                master, slave = pty.openpty()
                run = subprocess.Popen(
                    [os.environ["FORGEMAP_FIXTURE_BINARY"], "clone", "--forge=github", "--color", color],
                    cwd=self.root, env={**self.env, "TERM": "xterm"}, stdin=slave, stderr=slave,
                    stdout=subprocess.PIPE)

                def frame():
                    """The rows that the prompt draws next, without escape codes."""
                    data = b""
                    while data.count(b"github:team/") < 3 or not data.endswith(b"\n"):
                        self.assertTrue(select.select([master], [], [], 20)[0], data)
                        data += os.read(master, 65536)
                    text = re.sub(r"\x1b\[[0-9;?]*[a-zA-Z]", "", data.decode())
                    return [line for line in re.split(r"[\r\n]+", text) if "github:team/" in line]

                try:
                    chosen = set()
                    rows = frame()
                    for at, key in ((0, b" "), (0, b"j"), (1, b"j"), (2, b" "), (2, b"j"), (0, None)):
                        self.assertEqual([active in row for row in rows], [i == at for i in range(3)], rows)
                        self.assertEqual({i for i in range(3) if checked in rows[i]}, chosen, rows)
                        self.assertEqual([row.split("github:")[1] for row in rows], [f"team/{n}" for n in names])
                        self.assertEqual(len({row.index("github:") for row in rows}), 1, rows)
                        if key:
                            chosen ^= {at} if key == b" " else set()
                            os.write(master, key)
                            rows = frame()
                    os.write(master, b"\r")
                    run.communicate(timeout=20)
                finally:
                    run.kill()
                    os.close(slave)
                    os.close(master)
                self.assertEqual(run.returncode, 0)
                self.assertEqual(sorted(p.name for p in (self.root / "comGithub/team").iterdir()), ["one", "two"])

    def test_output_for_programs_is_never_colored(self):
        main, *_ = self.worktree_layout()
        self.env["CLICOLOR_FORCE"] = "1"
        self.tool("gh", """test -z "$CLICOLOR_FORCE" || exit 10
printf 'HTTP/2.0 200 OK\\r\\n\\r\\n[{"full_name":"team/new","archived":false}]'""")
        self.assertEqual(json.loads(self.cli("clone", "--list", "--format=json").stdout), ["github:team/new"])
        commands = [["list"], ["list", "app-docs"], ["path", "app"], ["pick", "app-docs"],
                    ["path", "--cloned", "team/app@fix"], ["open", "--print", "team/app"],
                    ["completion", "bash"], ["shell-init", "bash"], ["self-update", "--print"],
                    ["validate", "--json"], ["info", "--json"]]
        commands += [["list", *extra, "--format", format] for format in ("path", "slug", "json", "yaml")
                     for extra in ([], ["--worktrees"])]
        commands += [[command[0], "--format", format, *command[1:]] for format in ("json", "yaml") for command in (
            ["status"], ["status", "--worktrees"], ["stats"], ["grep", "x"], ["validate"],
            ["cleanup", "--dry-run"], ["exec", "--", "git", "log", "-1"], ["cd", "app"])]
        for args in commands:
            with self.subTest(args=args):
                out = subprocess.run([os.environ["FORGEMAP_FIXTURE_BINARY"], "--color=always", *args],
                                     env=self.env, cwd=main, capture_output=True)
                self.assertTrue(out.stdout or args[0] == "grep" or "--print" in args, out.stderr)
                self.assertNotIn(b"\x1b", out.stdout)

    @unittest.skipIf(WINDOWS, "needs a Unix terminal")
    def test_version_wordmark_on_a_terminal(self):
        import pty
        import tty

        plain = self.cli("--version").stdout.encode()
        version = plain.removeprefix(b"forgemap ")
        for args, env, ember in [
            (["--version"], {}, b"38;5;209"),
            (["-V"], {"COLORTERM": "truecolor", "NO_COLOR": ""}, b"38;2;251;146;60"),
            (["--version"], {"COLORTERM": "24bit"}, b"38;2;251;146;60"),
            (["--version", "--color=never"], {"CLICOLOR_FORCE": "1"}, None),
            (["--color", "always", "-V"], {"NO_COLOR": "0"}, None),
            (["--version"], {"TERM": "dumb", "CLICOLOR_FORCE": "1"}, None),
        ]:
            with self.subTest(args=args, env=env):
                master, slave = pty.openpty()
                with os.fdopen(master, "rb", buffering=0) as reader, os.fdopen(slave, "wb") as writer:
                    tty.setraw(slave)
                    os.set_blocking(master, False)
                    run = subprocess.run([os.environ["FORGEMAP_FIXTURE_BINARY"], *args], cwd=self.root,
                                         env={**self.env, "TERM": "xterm", **env}, stdin=subprocess.DEVNULL,
                                         stdout=writer, stderr=subprocess.PIPE, timeout=30)
                    self.assertEqual((run.returncode, run.stderr), (0, b""))
                    expected = plain
                    if ember:
                        slash = b"\x1b[" + ember + b"m/\x1b[39m"
                        expected = b"\x1b[1m" + slash + b"f" + slash + b"orgemap\x1b[0m " + version
                    self.assertEqual(reader.read(), expected)

    def test_color_choice_depends_on_the_stream_and_the_environment(self):
        forge = {"type": "unknown", "host": "forge.test", "dir": "forge"}
        (self.root / "forgemap.config.json").write_text(
            json.dumps({"defaultForge": "forge", "forges": {"forge": forge}}))

        def colored(args=(), terminal=None, **env):
            """Whether stdout and stderr are colored, with one of them on a terminal."""
            streams = {"stdout": subprocess.PIPE, "stderr": subprocess.PIPE}
            if terminal:
                import pty

                master, slave = pty.openpty()
                streams[terminal] = slave
            run = subprocess.run(
                [os.environ["FORGEMAP_FIXTURE_BINARY"], "validate", *args],
                env={"TERM": "xterm", **self.env, **env}, cwd=self.root, stdin=subprocess.DEVNULL, **streams,
            )
            texts = {"stdout": run.stdout, "stderr": run.stderr}
            if terminal:
                os.close(slave)
                texts[terminal] = self.screen(master)
                os.close(master)
            self.assertIn(b"Validation failed.", texts["stdout"])
            self.assertIn(b"error:", texts["stderr"])
            return tuple(b"\x1b[" in texts[name] for name in ("stdout", "stderr"))

        self.assertEqual(colored(), (False, False))
        for env in ({"NO_COLOR": "1"}, {"TERM": "dumb"}, {"NO_COLOR": "1", "CLICOLOR_FORCE": "1"},
                    {"TERM": "dumb", "CLICOLOR_FORCE": "1"}):
            self.assertEqual(colored(**env), (False, False), env)
            self.assertEqual(colored(["--color=always"], **env), (True, True), env)
            # Python has no pseudo terminal on Windows. The next test uses a console there.
            if not WINDOWS:
                self.assertEqual(colored(terminal="stdout", **env), (False, False), env)
        self.assertEqual(colored(CLICOLOR_FORCE="1"), (True, True))
        self.assertEqual(colored(CLICOLOR_FORCE="0"), (False, False))
        if not WINDOWS:
            self.assertEqual(colored(terminal="stdout"), (True, False))
            self.assertEqual(colored(terminal="stderr"), (False, True))
            self.assertEqual(colored(terminal="stdout", NO_COLOR=""), (True, False))
            self.assertEqual(colored(["--color", "never"], terminal="stdout", CLICOLOR_FORCE="1"), (False, False))
        self.cli("list", "--color=blue", code=2)
        # A usage error cannot be parsed, but it still follows the option.
        self.assertIn("\x1b[", self.cli("--color", "always", "unknown", code=2).stderr)
        self.env["CLICOLOR_FORCE"] = "1"
        self.assertNotIn("\x1b[", self.cli("unknown", "--color=never", code=2).stderr)
        self.assertNotIn("\x1b[", self.cli("--color", "never", "--help").stdout)

    @unittest.skipUnless(WINDOWS, "only a Windows console has to turn escape codes on")
    def test_color_turns_on_escape_codes_in_a_windows_console(self):
        # The parent process can be without a console, so a new process gets one of its own.
        script = self.root / "console.py"
        script.write_text("""
import ctypes, json, msvcrt, os, subprocess, sys
kernel = ctypes.WinDLL("kernel32")
results = []
for stream in ("stdout", "stderr"):
    for color in ("auto", "always", "never"):
        console = os.open("CONOUT$", os.O_RDWR)
        handle = ctypes.c_void_p(msvcrt.get_osfhandle(console))
        mode = ctypes.c_uint32()
        # 1 and 2 are the usual output modes, and 4 stands for escape codes.
        assert kernel.SetConsoleMode(handle, 3)
        other = "stderr" if stream == "stdout" else "stdout"
        run = subprocess.run([sys.argv[1], "validate", "--color", color],
                             stdin=subprocess.DEVNULL, **{stream: console, other: subprocess.PIPE})
        assert kernel.GetConsoleMode(handle, ctypes.byref(mode))
        text = (run.stderr or b"") + (run.stdout or b"")
        # Read what the console shows. A code that it does not understand stays visible.
        shown = ctypes.create_unicode_buffer(8001)
        count = ctypes.c_uint32()
        assert kernel.ReadConsoleOutputCharacterW(handle, shown, 8000, 0, ctypes.byref(count))
        results.append([stream, color, bool(mode.value & 4), b"\\x1b[" in text,
                        "\\x1b" in shown[:count.value] or "[0m" in shown[:count.value]])
        os.close(console)
with open(sys.argv[2], "w") as file:
    json.dump(results, file)
""")
        forge = {"type": "unknown", "host": "forge.test", "dir": "forge"}
        (self.root / "forgemap.config.json").write_text(
            json.dumps({"defaultForge": "forge", "forges": {"forge": forge}}))
        report = self.root / "report.json"
        out = subprocess.run([sys.executable, script, os.environ["FORGEMAP_FIXTURE_BINARY"], report],
                             cwd=self.root, env=self.env, stdin=subprocess.DEVNULL, capture_output=True,
                             text=True, timeout=60, creationflags=subprocess.CREATE_NO_WINDOW)
        self.assertEqual(out.returncode, 0, out.stderr)
        for stream, color, escapes, other_colored, raw in json.loads(report.read_text()):
            with self.subTest(stream=stream, color=color):
                self.assertTrue(escapes or color == "never")
                self.assertEqual(other_colored, color == "always")
                self.assertFalse(raw)

    def test_worktree_remove_preserves_nested_registered_checkouts(self):
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        main = self.repo("comGithub/team/project", "git@github.com:team/project.git")
        self.tool("gh", "github_repo team/project")
        outer = self.root / "outer"
        nested = outer / "child"
        self.git(main, "worktree", "add", "-qb", "outer", outer)
        self.git(main, "worktree", "add", "-qb", "child", nested)
        self.git(main, "worktree", "lock", nested)
        note = nested / "note"
        note.write_text("keep this")
        for mode in ("--dry-run", "--yes"):
            result = self.cli("wt", "remove", "outer", "--include-dirty", mode, cwd=main, code=1)
            self.assertIn(str(nested), result.stderr)
            self.assertEqual(note.read_text(), "keep this")
            self.assertEqual(self.git(outer, "branch", "--show-current"), "outer")

    def test_worktree_remove_preserves_another_repos_checkout(self):
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        main = self.repo("comGithub/team/project", "git@github.com:team/project.git")
        other = self.repo("comGithub/team/other", "git@github.com:team/other.git")
        self.tool("gh", "github_repo team/project")
        outer = self.root / "outer"
        self.git(main, "worktree", "add", "-qb", "outer", outer)
        (main / ".git/info/exclude").write_text("ignored/\n")
        nested = outer / "ignored" / "child"
        self.git(other, "worktree", "add", "-qb", "child", nested)
        self.git(other, "worktree", "lock", nested)
        note = nested / "note"
        note.write_text("keep this")
        self.assertEqual(self.git(outer, "status", "--porcelain"), "")

        for mode in ("--dry-run", "--yes"):
            result = self.cli("wt", "remove", "outer", "--include-dirty", mode, cwd=main, code=1)
            self.assertIn(str(nested), result.stderr)
            self.assertEqual(note.read_text(), "keep this")
            self.assertIn(f"worktree {nested.as_posix()}", self.git(other, "worktree", "list", "--porcelain"))

        external = self.root / "external"
        self.git(other, "worktree", "unlock", nested)
        self.git(other, "worktree", "move", nested, external)
        nested.symlink_to(external, target_is_directory=True)
        self.cli("wt", "remove", "outer", "--yes", cwd=main)
        self.assertFalse(outer.exists())
        self.assertEqual((external / "note").read_text(), "keep this")

    def test_worktree_config_tracking_and_stale_checkouts(self):
        main = self.repo("forge/group/sub/project", "ssh://example.invalid/group/sub/project")
        dest = self.root / "namespace checkouts"
        forge = {
            "type": "git", "host": "example.invalid", "dir": "forge",
            "worktrees": {"dir": str(self.root / "forge checkouts")},
            "namespaces": {"group": {"worktrees": {"dir": str(dest)}}},
        }
        config = self.root / "forgemap.config.json"
        config.write_text(json.dumps({
            "defaultForge": "lab", "worktrees": {"dir": "global"},
            "forges": {"lab": forge},
        }))
        self.env["FORGEMAP_CONFIG"] = str(config)
        self.git(main, "update-ref", "refs/remotes/origin/review", "HEAD")
        self.cli("wt", "add", "review", cwd=main)
        checkout = dest / "review"
        self.assertEqual(self.git(checkout, "rev-parse", "--abbrev-ref", "@{u}"), "origin/review")
        self.git(main, "branch", "free")
        self.cli("wt", "add", "free", cwd=main)
        self.cli("wt", "add", "free", cwd=main, code=1)
        detached = self.root / "agent@detached"
        self.git(main, "worktree", "add", "--detach", str(detached), "HEAD")
        self.assertEqual(self.cli("path", "--cloned", str(detached)).stdout.strip(), str(detached))
        self.assertIn(str(detached), self.cli("list", "--worktrees", "--format", "slug").stdout)
        checkout.rename(self.root / "offline")
        out = self.cli("status", "--worktrees", "--format", "json", code=1)
        stale = next(row for row in json.loads(out.stdout) if row["localPath"] == str(checkout))
        self.assertTrue(stale["prunable"])
        self.assertTrue(stale["error"])
        self.cli("path", "--cloned", "lab:group/sub/project@review", code=1)
        out = self.cli("wt", "remove", str(checkout), "--yes", cwd=main, code=1)
        self.assertIn("prunable", out.stderr)
    def test_profile_rules_and_repository_exception(self):
        cfg = self.root / "forgemap.config.json"
        cfg.write_text(json.dumps({
            "root": "repos", "defaultForge": "work",
            "profiles": {p: {"user.name": p} for p in ["Default", "Acme", "Team"]},
            "forges": {"work": {"type": "git", "host": "forge.test", "dir": "work",
                                "profile": "Default", "namespaces": {
                                    "acme": {"profile": "Acme"}, "acme/team": {"profile": "Team"}}}},
        }))
        repo = self.repo("repos/work/acme/team/project", "https://forge.test/other/project.git")
        sibling = self.repo("repos/work/acme-tools/project")
        external = self.repo("outside", "git@forge.test:acme/project.git")
        self.cli("profile", "apply")
        self.assertFalse((self.home / ".gitconfig").exists())
        self.cli("profile", "apply", "--yes")
        self.assertEqual(self.git(repo, "config", "user.name"), "Team")
        self.assertEqual(self.git(sibling, "config", "user.name"), "Default")
        self.assertEqual(self.git(external, "config", "user.name"), "Acme")
        linked = self.root / "linked"
        self.git(repo, "worktree", "add", "--detach", str(linked))
        self.assertEqual(self.git(linked, "config", "user.name"), "Team")
        self.cli("profile", "set", "Default", "acme/team/project")
        self.assertEqual(self.git(repo, "config", "user.name"), "Default")
        self.assertIn("Default", self.cli("profile", "show", "acme/team/project").stdout)
        self.cli("profile", "unset", cwd=repo)
        self.assertEqual(self.git(repo, "config", "user.name"), "Team")

    def test_profile_safety_drift_and_conflicting_remotes(self):
        cfg = self.root / "forgemap.config.json"
        data = {"root": "repos", "defaultForge": "work",
                "forges": {"work": {"type": "git", "host": "forge.test", "dir": "work",
                                    "profile": "Base", "namespaces": {"team": {"profile": "Team"}}}},
                "profiles": {"Base": {"user.email": "base@example.test"},
                             "Team": {"user.email": "team@example.test"}}}
        cfg.write_text(json.dumps(data))
        repo = self.repo("repos/work/owner/project")
        external = self.repo("outside", "https://forge.test/owner/project")
        self.git(external, "remote", "add", "second", "ssh://git@forge.test/team/project.git")
        self.cli("profile", "apply", "--yes")
        self.assertIn("conflict", self.cli("profile", "show", cwd=external).stdout.lower())
        with (self.home / ".gitconfig").open("a") as f:
            f.write('[user]\n  email = shadow@example.test\n')
        report = self.cli("validate", "--json").stdout
        self.assertIn("shadow", report)
        self.assertIn("shadow@example.test", self.cli("profile", "show", cwd=repo).stdout)
        data["profiles"]["Base"]["user.email"] = "new@example.test"
        cfg.write_text(json.dumps(data))
        self.assertIn("stale", self.cli("list").stderr)
        self.assertIn("stale", self.cli("validate", "--json").stdout)
        data["profiles"]["Base"]["gpg.ssh.defaultKeyCommand"] = "managed-helper"
        data["allowUnsafeKeys"] = {"gpg.ssh.defaultKeyCommand": "managed-helper"}
        cfg.write_text(json.dumps(data))
        self.assertIn("allowUnsafeKeys", self.cli("profile", "apply", "--yes", code=1).stderr)
        global_cfg = self.home / ".config/forgemap/forgemap.config.json"
        global_cfg.write_text(json.dumps({"allowUnsafeKeys": {"gpg.ssh.defaultKeyCommand": "different"}}))
        self.cli("profile", "apply", "--yes", code=1)
        global_cfg.write_text(json.dumps({"allowUnsafeKeys": data["allowUnsafeKeys"]}))
        self.cli("profile", "apply", "--yes")
        self.assertEqual(self.git(repo, "config", "gpg.ssh.defaultKeyCommand"), "managed-helper")
        current = global_cfg.parent / "git/current"
        previous = current.resolve()
        self.tool("git", 'if [ "$1" = "--version" ]; then echo "git version 2.35.9"; else exec /usr/bin/git "$@"; fi')
        self.assertIn("2.36", self.cli("profile", "apply", "--yes", code=1).stderr)
        self.assertIn("2.36", self.cli("validate", "--json").stdout)
        self.assertEqual(current.resolve(), previous)

    def test_profile_binds_explicit_slug_and_discovers_current_checkout(self):
        parent = self.repo("collection")
        cfg = self.root / "forgemap.config.json"
        cfg.write_text(json.dumps({
            "root": "collection", "defaultForge": "f",
            "forges": {"f": {"type": "git", "host": "forge.test", "dir": "f"}},
            "profiles": {"p": {"user.name": "Override"}},
        }))
        self.env["FORGEMAP_CONFIG"] = str(cfg)
        broken = parent / "f/org/broken/.git"
        broken.mkdir(parents=True)
        self.cli("profile", "apply", "--yes")
        local = parent / ".git/config"
        original = local.read_bytes()
        self.cli("profile", "set", "p", "org/broken", code=1)
        self.assertEqual(local.read_bytes(), original)
        inside_broken = broken.parent / "src"
        inside_broken.mkdir()
        self.cli("profile", "set", "p", cwd=inside_broken, code=1)
        self.assertEqual(local.read_bytes(), original)
        linked = self.root / "linked"
        self.git(parent, "worktree", "add", "--detach", str(linked))
        nested = linked / "subdirectory"
        nested.mkdir()
        self.cli("profile", "set", "p", cwd=nested)
        self.assertIn("Override", self.cli("profile", "show", cwd=nested).stdout)
        with_exception = local.read_bytes()
        self.cli("profile", "unset", "org/broken", code=1)
        self.assertEqual(local.read_bytes(), with_exception)
        self.cli("profile", "unset", cwd=inside_broken, code=1)
        self.assertEqual(local.read_bytes(), with_exception)
        self.cli("profile", "show", "org/broken", code=1)
        self.cli("profile", "unset", cwd=nested)
        self.assertNotIn("profiles/p.inc", local.read_text())
        self.assertNotIn("Override", self.cli("profile", "show", cwd=nested).stdout)

    @unittest.skipUnless(os.name == "posix", "Unix path-list separator in a filename")
    def test_profile_operations_in_colon_collection(self):
        parent = self.repo("work:repos")
        config = self.root / "forgemap.config.json"
        config.write_text(json.dumps({
            "root": "work:repos", "profiles": {"p": {"user.name": "Override"}},
        }))
        self.env["FORGEMAP_CONFIG"] = str(config)
        project = self.repo("work:repos/comGithub/acme/tool")
        slug = "acme/tool"
        self.cli("profile", "apply", "--yes")
        self.cli("profile", "set", "p", slug)
        self.assertIn("Override", self.cli("profile", "show", slug).stdout)
        scratch = parent / "tmp"
        scratch.mkdir()
        self.env["TMPDIR"] = str(scratch)
        self.assertIn("Override", self.cli("profile", "show", cwd=project).stdout)
        self.cli("profile", "unset", slug)
        self.assertNotIn("Override", self.cli("profile", "show", slug).stdout)

        original = (parent / ".git/config").read_bytes()
        (project.parent / "broken/.git").mkdir(parents=True)
        self.cli("profile", "set", "p", "acme/broken", code=1)
        self.assertEqual((parent / ".git/config").read_bytes(), original)
        self.env["GIT_TEST_ASSUME_DIFFERENT_OWNER"] = "true"
        self.cli("profile", "set", "p", slug, code=1)
        self.git(self.home, "config", "--global", "--add", "safe.directory", str(project))
        self.cli("profile", "set", "p", slug)
        self.assertEqual(self.git(project, "config", "user.name"), "Override")

    def test_profile_respects_checkout_ownership(self):
        config = self.root / "forgemap.config.json"
        config.write_text(json.dumps({"profiles": {"p": {"user.name": "Override"}}}))
        project = self.repo("comGithub/team/project")
        self.cli("profile", "apply", "--yes")
        local = project / ".git/config"
        original = local.read_bytes()
        self.env["GIT_TEST_ASSUME_DIFFERENT_OWNER"] = "true"
        self.cli("profile", "set", "p", "team/project", code=1)
        self.assertEqual(local.read_bytes(), original)
        self.cli("profile", "unset", "team/project", code=1)
        self.assertEqual(local.read_bytes(), original)
        self.git(self.home, "config", "--global", "--add", "safe.directory", str(project))
        self.cli("profile", "set", "p", "team/project")
        self.assertEqual(self.git(project, "config", "user.name"), "Override")
        self.cli("profile", "unset", "team/project")
        self.assertNotIn("profiles/p.inc", local.read_text())

    def test_profile_validates_settings_before_activating_generation(self):
        cfg = self.root / "forgemap.config.json"
        values = {"user.name": "Stable", "commit.gpgsign": "off",
                  "gpg.format": "openpgp", "gpg.minTrustLevel": "FuLlY"}
        data = {"profiles": {"p": values}, "defaultForge": "f",
                "forges": {"f": {"type": "git", "host": "forge.test", "dir": "f", "profile": "p"}}}
        cfg.write_text(json.dumps(data))
        repo = self.repo("f/owner/project")
        self.cli("profile", "apply", "--yes")
        current = self.home / ".config/forgemap/git/current"
        old = current.resolve()
        global_config = (self.home / ".gitconfig").read_bytes()
        invalid = {
            "commit.gpgsign": "sometimes", "tag.gpgsign": "sometimes",
            "user.useConfigOnly": "sometimes", "gpg.format": "unknown", "gpg.minTrustLevel": "unknown",
            "gpg.ssh.allowedSignersFile": "~forgemap-missing-fixture-user/allowed",
            "gpg.ssh.revocationFile": "~forgemap-missing-fixture-user/revoked",
        }
        for key, value in invalid.items():
            with self.subTest(key=key):
                data["profiles"]["p"] = {**values, "user.name": "Changed", key: value}
                cfg.write_text(json.dumps(data))
                self.assertIn(key.lower(), self.cli("profile", "apply", "--yes", code=1).stderr.lower())
                self.assertEqual(current.resolve(), old)
                self.assertEqual((self.home / ".gitconfig").read_bytes(), global_config)
                self.assertEqual(self.git(repo, "config", "user.name"), "Stable")
                self.git(repo, "commit", "-qm", "ordinary commit", "--allow-empty")

    def test_profile_generation_repair_and_global_update_failure(self):
        cfg = self.root / "forgemap.config.json"
        data = {"profiles": {"p": {"user.name": "One"}}, "defaultForge": "f",
                "forges": {"f": {"type": "git", "host": "forge.test", "dir": "f", "profile": "p"}}}
        cfg.write_text(json.dumps(data))
        repo = self.repo("f/owner/project")
        self.cli("profile", "apply", "--yes")
        current = self.home / ".config/forgemap/git/current"
        old = current.resolve()
        self.cli("profile", "apply", "--yes")
        self.assertEqual(current.resolve(), old)
        (old / "profiles").rename(old / "missing")
        self.cli("profile", "apply", "--yes")
        self.assertEqual(self.git(repo, "config", "user.name"), "One")
        old = current.resolve()
        self.git(repo, "config", "--global", "--unset-all", "include.path")
        data["profiles"]["p"]["user.name"] = "Two"
        cfg.write_text(json.dumps(data))
        (self.home / ".gitconfig.lock").touch()
        self.cli("profile", "apply", "--yes", code=1)
        self.assertEqual(current.resolve(), old)
        self.assertEqual(self.git(repo, "config", "--file", str(current / "profiles/p.inc"), "user.name"), "One")
        (self.home / ".gitconfig.lock").unlink()
        self.cli("profile", "apply", "--yes")
        self.assertEqual(self.git(repo, "config", "user.name"), "Two")

    @unittest.skipIf(WINDOWS, "Unix file modes; tests/windows.rs covers access lists")
    def test_profile_apply_keeps_generated_files_private(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "profiles": {"p": {"user.name": "One"}}, "defaultForge": "f",
            "forges": {"f": {"type": "git", "host": "forge.test", "dir": "f", "profile": "p"}}}))
        base = self.home / ".config/forgemap"
        self.addCleanup(os.umask, os.umask(0))
        self.cli("profile", "apply", "--yes")
        for path in (base, base / "git"):
            self.assertEqual(path.stat().st_mode & 0o777, 0o700)
        active = (base / "git/current").resolve()
        for path in (base / "git", base):
            path.chmod(0o775)
            out = self.cli("profile", "apply", "--yes", code=1)
            self.assertIn(f"{path} is writable by other users", out.stderr)
            self.assertEqual((base / "git/current").resolve(), active)
            path.chmod(0o755)
        self.cli("profile", "apply", "--yes")
        self.assertEqual((base / "git").stat().st_mode & 0o777, 0o700)
        remove_tree(base / "git")
        base.chmod(0o775)
        self.cli("profile", "apply", "--yes", code=1)
        self.assertFalse((base / "git").exists())

    def test_tags_select_repositories_in_every_collection_command(self):
        a = self.repo("comGithub/team/a")
        b = self.repo("comGithub/team/b")
        c = self.repo("comGithub/other/c")
        self.cli("tag", "add", "v1.x", "team/a")
        self.cli("tag", "add", "v1.x", "other/c")
        self.cli("tag", "add", "Work", "team/a")
        self.cli("tag", "add", "work", "team/b")
        self.assertEqual(
            json.loads(self.cli("tag", "add", "Work", "--format=json", cwd=a).stdout),
            {"path": str(a), "tags": ["Work", "v1.x"], "frozen": False},
        )
        self.assertEqual(self.git(a, "config", "--local", "--get-all", "forgemap.tag"), "v1.x\nWork")

        def listed(*args):
            return self.cli("list", "--format=slug", *args).stdout.split()

        self.assertEqual(listed("--tag", "v1.x"), ["other/c", "team/a"])
        self.assertEqual(listed("--tag", "Work"), ["team/a"])
        self.assertEqual(listed("--tag", "Work", "--tag", "work"), ["team/a", "team/b"])
        self.assertEqual(listed("--tag", "v1.x", "--filter", "team"), ["team/a"])
        self.assertEqual(listed("c", "--tag", "v1.x"), ["other/c"])
        self.assertEqual(listed("--tag", "v1"), [])
        for command in (["status"], ["status", "--worktrees"], ["list", "--worktrees"]):
            rows = json.loads(self.cli(*command, "--tag=work", "--format=json").stdout)
            self.assertEqual([row["localPath"] for row in rows], [str(b)])
        self.assertEqual(self.cli("sync", "--dry-run", "--tag=work").stdout, "Would fetch team/b\n")
        self.assertEqual(self.cli("exec", "--tag=work", "--", "true").stdout, "==> github:team/b <==\n")
        for repo in (a, b):
            (repo / "file").write_text("needle\n")
            self.git(repo, "add", "file")
        rows = json.loads(self.cli("grep", "--tag=work", "--format=json", "needle").stdout)
        self.assertEqual([row["slug"] for row in rows], ["github:team/b"])
        stats = json.loads(self.cli("stats", "--tag=work", "--format=json").stdout)
        self.assertEqual(stats["repositories"], 1)

        # The dot is no wildcard, and removing an absent tag changes nothing.
        self.git(c, "config", "--add", "forgemap.tag", "v1-x")
        for _ in range(2):
            self.cli("tag", "remove", "v1.x", "other/c")
        self.assertIn("tags    v1-x\n", self.cli("tag", "show", "other/c").stdout)

    def test_tags_are_shared_by_worktrees_and_follow_a_move(self):
        repo = self.repo("comGithub/team/old", "git@github.com:team/new.git")
        linked = self.root / "linked"
        self.git(repo, "worktree", "add", "-qb", "topic", linked)
        self.cli("tag", "add", "api", cwd=linked)
        self.cli("freeze", cwd=linked)
        self.assertIn("tags    api\n  frozen  yes\n", self.cli("tag", "show", "team/old").stdout)
        # Naming one repository moves it even if it is frozen.
        self.cli("move", "team/old", "--no-remote-check")
        self.assertIn("tags    api\n  frozen  yes\n", self.cli("tag", "show", "team/new").stdout)
        self.cli("unfreeze", "team/new")
        self.assertIn("tags    api\n  frozen  no\n", self.cli("unfreeze", "team/new").stdout)

    def test_tags_reject_unsafe_names_and_unreadable_repositories(self):
        repo = self.repo("comGithub/team/a")
        broken = self.repo("comGithub/team/broken")
        for tag in ("", " ", "a b", "a\nb", "\x1b[31m", ".a", "a*", "ä", "a/b"):
            self.cli("tag", "add", tag, cwd=repo, code=2)
            self.cli("list", "--tag", tag, code=2)
        # A value written by hand never reaches the terminal.
        self.git(repo, "config", "--add", "forgemap.tag", "\x1b[31m")
        self.assertIn("tags    none", self.cli("tag", "show", cwd=repo).stdout)
        self.cli("tag", "add", "api", "team/a")
        (broken / ".git/config").write_text("[")
        failed = self.cli("exec", "--tag=api", "--", "touch", "ran", code=1)
        self.assertIn("Cannot read the tags of github:team/broken", failed.stderr)
        self.assertFalse((repo / "ran").exists())
        # Without --tag nothing reads them.
        self.assertIn("team/broken", self.cli("list", "--format=slug").stdout)

    def test_tags_are_read_only_when_needed(self):
        self.repo("comGithub/team/a")
        self.tool("git", """
test "$1" != config || echo read >> "$HOME/config-reads"
exec /usr/bin/git "$@"
""")
        self.cli("list")
        self.cli("status")
        self.cli("sync")
        self.cli("exec", "--", "true")
        self.assertFalse((self.home / "config-reads").exists())
        self.cli("list", "--tag=api")
        self.assertTrue((self.home / "config-reads").exists())

    def test_frozen_repositories_are_fetched_but_not_pulled(self):
        seed = self.repo("upstream")
        team = self.root / "comGithub/team"
        team.mkdir(parents=True)
        for name in ("frozen", "invalid", "free"):
            self.git(self.root, "clone", "-q", seed, team / name)
        old = self.git(seed, "rev-parse", "HEAD")
        self.git(seed, "commit", "-qm", "next", "--allow-empty")
        self.cli("freeze", "team/frozen")
        (team / "frozen/local").touch()
        self.assertIn(
            "Would skip team/frozen (frozen)", self.cli("sync", "--pull", "--dry-run").stdout
        )
        self.git(team / "invalid", "config", "forgemap.frozen", "maybe")
        out = self.cli("sync", "--pull", code=1)
        self.assertIn("team/frozen — skipped (frozen)", out.stderr)
        self.assertIn("Invalid value for forgemap.frozen", out.stderr)
        heads = {n: self.git(team / n, "rev-parse", "HEAD") for n in ("frozen", "invalid", "free")}
        new = self.git(seed, "rev-parse", "HEAD")
        self.assertEqual(heads, {"frozen": old, "invalid": old, "free": new})
        rows = json.loads(self.cli("sync", "--pull", "--query=frozen", "--format=json").stdout)
        self.assertEqual(
            rows, [{"slug": "team/frozen", "forge": "github", "path": str(team / "frozen"),
                    "kind": "checkout", "action": "skip", "reason": "frozen", "dryRun": False,
                    "status": "unchanged", "refs": [], "error": None}]
        )
        self.cli("sync")
        self.assertEqual(self.git(team / "frozen", "rev-parse", "origin/main"), new)

    def test_cleanup_keeps_frozen_repositories_and_delete_does_not(self):
        frozen, invalid, late, idle = (
            self.repo(f"comGithub/team/{n}", f"https://github.com/team/{n}")
            for n in ("frozen", "invalid", "late", "idle")
        )
        self.cli("freeze", "team/frozen")
        self.git(invalid, "config", "forgemap.frozen", "maybe")
        # The second remote check is the one after the confirmation.
        self.tool("gh", f"""
if test "$2" = repos/team/late; then
    test ! -e "$HOME/checked" || git -C "{late}" config forgemap.frozen true
    touch "$HOME/checked"
fi
github_repo "${{2#repos/}}" """)
        report = json.loads(self.cli("cleanup", "--yes", "--format=json").stdout)
        self.assertEqual(report["deleted"], [str(idle)])
        self.assertEqual(
            report["kept"],
            [{"path": str(frozen), "reason": "frozen"}, {"path": str(late), "reason": "frozen"}],
        )
        self.assertEqual([row["path"] for row in report["errors"]], [str(invalid)])
        self.assertFalse(idle.exists())
        self.assertTrue(frozen.exists() and invalid.exists() and late.exists())
        self.assertIn("— frozen", self.cli("cleanup", "--dry-run").stdout)
        self.cli("delete", "team/frozen", "--yes")
        self.assertFalse(frozen.exists())

    def test_cleanup_deletes_a_repository_from_the_start_of_unix_time(self):
        self.env["GIT_COMMITTER_DATE"] = "@0 +0000"
        repos = [self.repo("comGithub/team/zero", "https://github.com/team/zero")]
        self.env["GIT_COMMITTER_DATE"] = "2018-01-02T03:04:05Z"
        repos.append(self.repo("comGithub/team/old", "https://github.com/team/old"))
        self.tool("gh", 'github_repo "${2#repos/}"')
        report = json.loads(self.cli("cleanup", "--yes", "--format=json").stdout)
        self.assertEqual(report["deleted"], [str(repo) for repo in repos])

    def test_a_cleanup_that_stops_reports_what_it_deleted(self):
        for format in ("json", "yaml", None):
            with self.subTest(format=format):
                (self.home / "checked").unlink(missing_ok=True)
                self.tool("gh", 'github_repo "${2#repos/}"')
                repos = []
                for year, name in enumerate(("first", "second", "third"), 2016):
                    self.env["GIT_COMMITTER_DATE"] = f"{year}-01-02T03:04:05Z"
                    name = f"{name}-{format}"
                    repos.append(self.repo(f"comGithub/team/{name}", f"https://github.com/team/{name}"))
                first, second, third = repos
                # Each repository is checked once for the report. The second one changes after that.
                self.tool("gh", f"""
if test "${{2##*/}}" = "{second.name}"; then
    test ! -e "$HOME/checked" || touch "{second}/work"
    touch "$HOME/checked"
fi
github_repo "${{2#repos/}}" """)
                options = [f"--format={format}"] if format else []
                out = self.cli("cleanup", "--yes", "--no-cache", *options, code=1)
                reason = f"Kept {second}: uncommitted changes in {second}"
                self.assertIn(reason, out.stderr)
                self.assertEqual([repo.exists() for repo in repos], [False, True, True])
                if format == "json":
                    report = json.loads(out.stdout)
                    self.assertEqual(report["deleted"], [str(first)])
                    self.assertEqual(report["errors"], [{"path": str(second), "error": reason}])
                    self.assertNotIn("removedWorktrees", report)
                elif format == "yaml":
                    errors, deleted = out.stdout.split("\ndeleted:")
                    self.assertIn("uncommitted changes in", errors)
                    self.assertIn(first.name, deleted)
                    self.assertNotIn(second.name, deleted)
                for repo in (second, third):
                    repo.rename(self.home / repo.name)

    def test_a_broken_scan_cache_does_not_stop_a_cleanup(self):
        repos = [self.repo(f"comGithub/team/{n}", f"https://github.com/team/{n}") for n in "ab"]
        (self.home / ".cache/forgemap/scan-native-v1.json").mkdir(parents=True)
        self.tool("gh", 'github_repo "${2#repos/}"')
        out = self.cli("cleanup", "--yes", "--no-cache", "--format=json")
        self.assertEqual(sorted(json.loads(out.stdout)["deleted"]), [str(repo) for repo in repos])
        self.assertIn("Cannot refresh the list of repositories", out.stderr)

    def test_cleanup_keeps_a_repository_that_is_no_longer_idle(self):
        repo = self.repo("comGithub/team/idle", "https://github.com/team/idle")
        # The first remote check comes after the one for the last commit.
        self.tool("gh", f"""
if test ! -e "$HOME/checked"; then
    unset GIT_COMMITTER_DATE
    git -C "{repo}" commit -qm new --allow-empty
    git -C "{repo}" update-ref refs/remotes/origin/main HEAD
fi
touch "$HOME/checked"
github_repo team/idle""")
        self.assertIn("no longer idle", self.cli("cleanup", "--yes", code=1).stderr)
        self.assertTrue(repo.exists())

    @unittest.skipIf(WINDOWS, "a Windows path cannot hold control characters")
    def test_cleanup_reports_the_real_path_of_a_late_freeze(self):
        late = self.repo("comGithub/team/la\x1b[2Jte", "https://github.com/team/late")
        self.tool("gh", f"""
test ! -e "$HOME/checked" || git -C "{late}" config forgemap.frozen true
touch "$HOME/checked"
github_repo "${{2#repos/}}" """)
        for format in ("json", "yaml", None):
            with self.subTest(format=format):
                (self.home / "checked").unlink(missing_ok=True)
                self.git(late, "config", "forgemap.frozen", "false")
                out = self.cli("cleanup", "--yes", *(["--format", format] if format else []))
                people = out.stderr if format else out.stdout
                self.assertIn("la\\u{1b}[2Jte: frozen\n", people)
                self.assertNotIn("\x1b", people)
                if format == "json":
                    self.assertEqual(json.loads(out.stdout)["kept"], [{"path": str(late), "reason": "frozen"}])
                elif format == "yaml":
                    self.assertNotIn("u{1b}", out.stdout)
                self.assertTrue(late.exists())

    def test_cleanup_deletes_only_tagged_repositories(self):
        self.tool("gh", 'github_repo "${2#repos/}"')
        kept = self.repo("comGithub/team/kept", "https://github.com/team/kept")
        old = self.repo("comGithub/team/old", "https://github.com/team/old")
        self.cli("tag", "add", "old", "team/old")
        self.cli("cleanup", "--yes", "--tag=old")
        self.assertTrue(kept.exists())
        self.assertFalse(old.exists())

    def test_layout_repairs_leave_frozen_repositories_in_place(self):
        names = ("frozen", "invalid", "late", "free")

        # Freezes "late" after planning, when Git lists its worktrees for the second time.
        self.tool("git", """
if test "$1 $2" = "worktree list" && test "${PWD##*/}" = late; then
    test ! -e "$HOME/planned" || /usr/bin/git config forgemap.frozen true
    touch "$HOME/planned"
fi
exec /usr/bin/git "$@"
""")
        for owner, command, code in (
            ("one", ("move", "--all", "--yes", "--no-remote-check"), 0),
            ("two", ("validate", "--fix", "--yes"), 1),
        ):
            repos = [self.repo(f"comGithub/{owner}/{n}", f"git@github.com:{owner}/new-{n}") for n in names]
            (self.home / "planned").unlink(missing_ok=True)
            self.cli("freeze", f"{owner}/frozen")
            self.git(repos[1], "config", "forgemap.frozen", "maybe")
            if owner == "one":
                report = json.loads(self.cli(*command, "--format=json", code=code).stdout)
                self.assertEqual([row["from"] for row in report["moves"]], [str(repos[3])])
                self.assertEqual(
                    [row["path"] for row in report["skipped"] if row.get("reason") == "frozen"],
                    [str(repos[0]), str(repos[2])],
                )
            else:
                self.tool("gh", "exit 0")
                out = self.cli(*command, code=code).stdout
                self.assertIn(f"{repos[0]}: frozen, not moved", out)
                self.assertIn(f"{repos[2]}: frozen, not moved", out)
                self.assertIn("Invalid value for forgemap.frozen", out)
            self.assertEqual([repo.exists() for repo in repos], [True, True, True, False])
            remove_tree(self.root / "comGithub" / owner)

    def test_named_wrapper_completes_nested_commands_and_flags(self):
        self.link_forgemap()
        script = """
            eval "$(forgemap shell-init bash --name fm)"
            handler=$(complete -p fm) || exit 1
            handler=${handler##* -F }; handler=${handler%% *}
            COMP_WORDS=(fm config migrate --fo)
            COMP_CWORD=3 COMP_TYPE=9
            "$handler" fm --fo migrate
            printf '%s\n' "${COMPREPLY[@]}"
        """
        out = subprocess.run([BASH, "-ec", script], cwd=self.root, env=self.env,
                             capture_output=True, text=True, check=True)
        self.assertIn("--format", out.stdout.splitlines())

    @unittest.skipUnless(os.name == "posix", "interactive Bash requires a terminal")
    def test_bash_tab_completes_across_readline_word_breaks(self):
        import pty

        self.link_forgemap()
        (self.root / "forgemap.config.json").write_text("{}")
        (self.root / "comGithub/team/tool/.git").mkdir(parents=True)
        (self.root / "team settings [draft].json").write_text("{}")
        (self.root / "work area" / "new project").mkdir(parents=True)
        rc = self.home / "completion.bash"
        rc.write_text("""eval "$(forgemap shell-init bash --name fm)"
fm() { printf '%s\\n' "$@" >> completed; }
""")
        master, slave = pty.openpty()
        try:
            with subprocess.Popen(["bash", "--noprofile", "--rcfile", str(rc), "-i"],
                                  stdin=slave, stdout=slave, stderr=slave, cwd=self.root,
                                  env=dict(self.env, TERM="dumb")) as bash:
                os.write(master, b"fm status --format=j\t\nfm path github:team/t\t\n"
                                 b"fm status --config team\t\nfm status --config=team\t\n"
                                 b"fm config init --out work\tne\t\nexit\n")
                try:
                    bash.wait(timeout=12)
                finally:
                    bash.kill()
        finally:
            os.close(master)
            os.close(slave)
        self.assertEqual((self.root / "completed").read_text().splitlines(),
                         ["status", "--format=json", "path", "github:team/tool",
                          "status", "--config", "team settings [draft].json",
                          "status", "--config=team settings [draft].json",
                          "config", "init", "--out", "work area/new project/"])

    def aliased(self, shell, lines, *options, before=""):
        """Runs lines in a shell that loads the integration as an rc file does."""
        exe = find_shell("pwsh" if shell == "powershell" else shell)
        if not exe:
            return None
        command = " ".join(["forgemap shell-init", shell, "--aliases", *options])
        script = self.root / ("check.ps1" if shell == "powershell" else "check")
        if shell == "powershell":
            load, option = f"& (Get-Command forgemap -CommandType Application) {command[9:]} | Out-String | Invoke-Expression", ["-NoProfile", "-File"]
        elif shell == "fish":
            load, option = f"{command} | source", ["--no-config"]
        else:
            load, option = f'eval "$({command})"', ["-f"] if shell == "zsh" else []
        setup = SETUP.get(shell, "")
        script.write_text(f"{setup}{before}\n{load}\n{lines}\n")
        return subprocess.run([exe, *option, script], cwd=self.root, env=self.env, stdin=subprocess.DEVNULL,
                              capture_output=True, text=True, timeout=60)

    def test_short_forms_act_like_the_wrapper(self):
        main, trees, *_ = self.worktree_layout()
        docs = str(trees["docs"])
        self.link_forgemap()
        for shell in ("bash", "zsh", "fish", "powershell"):
            where, code = "pwd", 'echo "code $status"' if shell == "fish" else 'echo "code $?"'
            if shell == "powershell":
                where, code = "(Get-Location).Path", '"code $LASTEXITCODE"'
            for line, cwd, status in [
                ("fcd app-docs", docs, 0),
                ("fcd --color never app-docs", docs, 0),
                ("fm cd app-docs", docs, 0),
                ("forgemap cd app-docs", docs, 0),
                ("fcd no/such", self.root, 1),
                ("fcd 'no such'", self.root, 1),
                ("fcd", self.root, 1),
                ("fm path 'a b'", self.root, 1),
                ("fm no-such-command", self.root, 2),
            ]:
                with self.subTest(shell=shell, line=line):
                    out = self.aliased(shell, f"{line}\n{code}\n{where}")
                    if not out:
                        continue
                    self.assertEqual(out.stdout.splitlines()[-2:], [f"code {status}", str(cwd)], out.stderr)
                    if line == "fcd":
                        self.assertIn("Multiple matching worktrees", out.stderr)
                    self.assertEqual(out.stderr == "", status == 0, out.stderr)

    def test_short_forms_replace_what_has_their_name(self):
        repo = self.repo("comGithub/team/project")
        (self.root / "forgemap.config.json").write_text("{}")
        self.link_forgemap()
        for name in ("fm", "fcd"):
            self.tool(name, "echo old")
        old = {
            "bash": ["shopt -s expand_aliases\nalias fm='echo old' fcd='echo old'",
                     "fm() { echo old; }\nfcd() { echo old; }"],
            "zsh": ["alias fm='echo old' fcd='echo old'", "fm() { echo old; }\nfcd() { echo old; }"],
            "fish": ["alias fm 'echo old'\nalias fcd 'echo old'"],
            "powershell": ["Set-Alias fm Get-Date\nSet-Alias fcd Get-Date",
                           "function fm { 'old' }\nfunction fcd { 'old' }"],
        }
        for shell, definitions in old.items():
            where = "(Get-Location).Path" if shell == "powershell" else "pwd"
            for before in ["", *definitions]:
                for options in [(), ("--name", "fm"), ("--name", "f-map")]:
                    with self.subTest(shell=shell, before=before, options=options):
                        lines = f"fm path --cloned team/project\nfcd team/project\n{where}"
                        out = self.aliased(shell, lines, *options, before=before)
                        if out:
                            self.assertEqual((out.stdout.splitlines(), out.stderr), ([str(repo)] * 2, ""))

    def test_short_forms_are_opt_in_and_leave_the_name_fcd(self):
        for shell in ("bash", "zsh", "fish", "powershell"):
            with self.subTest(shell=shell):
                plain = self.cli("shell-init", shell).stdout
                self.assertNotIn("fcd", plain)
                self.assertNotIn("alias", plain)
                script = self.cli("shell-init", shell, "--aliases").stdout
                report = json.loads(self.cli("shell-init", shell, "--aliases", "--format=json").stdout)
                self.assertEqual(report["script"], script)
                names = ["fcd", "FCD"] if shell == "powershell" else ["fcd"]
                for name in names:
                    for install in ((), ("--install",)):
                        out = self.cli("shell-init", shell, "--name", name, "--aliases", *install, code=1)
                        self.assertIn("--aliases already uses fcd", out.stderr)
                self.cli("shell-init", shell, "--name", "fcd")
        self.assertEqual(list(self.home.iterdir()), [])

    def test_installed_profiles_navigate_without_overwriting_user_settings(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({"root": "work area"}))
        repo = self.repo("work area/comGithub/team/project")
        self.link_forgemap()
        # The real shell executes the saved profile. Only the path probe is a double.
        self.tool("pwsh", 'printf %s "$TEST_PROFILE"')
        for shell, name in [("bash", ".bashrc"), ("zsh", ".zshrc"), ("fish", ".config/fish/config.fish"),
                            ("powershell", "user profile.ps1")]:
            exe = find_shell("pwsh" if shell == "powershell" else shell)
            if not exe:
                continue
            with self.subTest(shell=shell):
                rc = self.home / name
                rc.parent.mkdir(parents=True, exist_ok=True)
                self.env["TEST_PROFILE"] = str(rc)
                original = b"# user settings\n"
                rc.write_bytes(original)
                self.cli("completion", shell, "--install")
                first = rc.read_bytes()
                self.assertTrue(first.startswith(original))
                self.assertNotIn(b"shell-init", first)
                self.assertIn(f"forgemap completion {shell}".encode(), first)
                self.cli("completion", shell, "--install")
                self.assertEqual(rc.read_bytes(), first)
                opts = ("shell-init", shell, "--name", "jump", "--aliases", "--install")
                self.cli(*opts)
                first = rc.read_bytes()
                self.cli(*opts)
                self.assertEqual(rc.read_bytes(), first)
                self.assertTrue(first.startswith(original))
                self.assertEqual(first.count(b"# >>> forgemap shell >>>"), 1)
                # Refusing to edit a broken marker must keep the usable definitions.
                broken = first + b"# >>> forgemap shell >>>\n# personal settings\n"
                rc.write_bytes(broken)
                failure = self.cli(*opts, code=1)
                self.assertIn("Incomplete shell integration block", failure.stderr)
                self.assertEqual(rc.read_bytes(), broken)
                if shell == "powershell":
                    command = [exe, "-NoProfile", "-Command", MODULES +
                               '. $env:TEST_PROFILE\njump cd team/project --json\nfcd team/project\n(Get-Location).Path']
                else:
                    flags = {"zsh": ["-f"], "fish": ["--no-config"]}.get(shell, [])
                    command = [exe, *flags, "-c", SETUP.get(shell, "") +
                               f'source "$HOME/{name}"\njump cd team/project --json\nfcd team/project\npwd']
                out = subprocess.run(command, cwd=self.root, env=self.env, stdin=subprocess.DEVNULL,
                                     capture_output=True, text=True, timeout=60, check=True)
                self.assertEqual(out.stderr, "")
                data, current = out.stdout.rstrip("\n").rsplit("\n", 1)
                self.assertEqual(json.loads(data), {"path": str(repo)})
                self.assertEqual(current, str(repo))

    def test_install_adds_and_removes_the_short_forms(self):
        self.tool("pwsh", 'printf %s "$TEST_PROFILE"')
        profile = self.home / "profile.ps1"
        self.env["TEST_PROFILE"] = str(profile)
        for shell, file in [("bash", ".bashrc"), ("zsh", ".zshrc"), ("fish", ".config/fish/config.fish"),
                            ("powershell", profile.name)]:
            with self.subTest(shell=shell):
                rc = self.home / file
                self.cli("shell-init", shell, "--install")
                plain = rc.read_text()
                self.cli("shell-init", shell, "--aliases", "--install")
                aliased = rc.read_text()
                self.assertEqual(aliased, plain.replace(f"shell-init {shell}", f"shell-init {shell} --aliases"))
                self.cli("shell-init", shell, "--aliases", "--install")
                self.assertEqual(rc.read_text(), aliased)
                self.cli("shell-init", shell, "--name", "x", "--aliases", "--install")
                self.assertIn(f"shell-init {shell} --name x --aliases", rc.read_text())
                self.cli("shell-init", shell, "--install")
                self.assertEqual(rc.read_text(), plain)

    @unittest.skipUnless(os.name == "posix", "interactive shells require a terminal")
    def test_short_forms_complete_in_an_interactive_bash_and_zsh(self):
        import pty

        self.link_forgemap()
        (self.root / "forgemap.config.json").write_text("{}")
        (self.root / "comGithub/team/tool/.git").mkdir(parents=True)
        for shell, options in [("bash", ["--noprofile", "-i"]), ("zsh", ["-i"])]:
            if not find_shell(shell):
                continue
            for name in ((), ("--name", "fm")):
                with self.subTest(shell=shell, name=name):
                    rc = self.home / f".{shell}rc"
                    rc.unlink(missing_ok=True)
                    (self.root / "completed").unlink(missing_ok=True)
                    self.cli("shell-init", shell, "--aliases", *name, "--install")
                    # Show the completed words instead of running them.
                    rc.write_text(rc.read_text() + """
fm() { printf 'fm:%s\\n' "$@" >> completed; }
fcd() { printf 'fcd:%s\\n' "$@" >> completed; }
""")
                    master, slave = pty.openpty()
                    try:
                        with subprocess.Popen([shell, *options], stdin=slave, stdout=slave, stderr=slave,
                                              cwd=self.root, env=dict(self.env, TERM="dumb")) as process:
                            os.write(master, b"fm valid\t\nfm path github:team/t\t\nfcd team/t\t\n"
                                             b":; fcd github:team/t\t\nfcd --col\t never\nexit\n")
                            try:
                                process.wait(timeout=30)
                            finally:
                                process.kill()
                    finally:
                        os.close(master)
                        os.close(slave)
                    self.assertEqual((self.root / "completed").read_text().split(),
                                     ["fm:validate", "fm:path", "fm:github:team/tool", "fcd:team/tool",
                                      "fcd:github:team/tool", "fcd:--color", "fcd:never"])

    def test_short_forms_complete_in_fish_and_powershell(self):
        self.link_forgemap()
        (self.root / "forgemap.config.json").write_text("{}")
        (self.root / "comGithub/team/tool/.git").mkdir(parents=True)
        for shell, complete in [
            ("fish", "complete -C '{}'"),
            ("powershell", "(TabExpansion2 '{0}' '{0}'.Length).CompletionMatches.CompletionText"),
        ]:
            for name in ((), ("--name", "fm")):
                for line, expected in [("fm valid", "validate"), ("fcd team/t", "team/tool"), ("fcd ", "team/tool"),
                                       ("fm cd team/t", "team/tool"), ("fcd --col", "--color")]:
                    with self.subTest(shell=shell, name=name, line=line):
                        out = self.aliased(shell, complete.format(line), *name)
                        if out:
                            found = [row.split("\t")[0] for row in out.stdout.splitlines()]
                            self.assertIn(expected, found, out.stderr)
                            if line.startswith("fcd"):
                                self.assertNotIn("validate", found)

    def test_completion_values_follow_command_and_config(self):
        cfg = self.root / "other.json"
        cfg.write_text(json.dumps({"forges": {"lab": {"type": "gitlab", "dir": "lab", "host": "git.example"}}}))
        (self.root / "lab/group/sub/project/.git").mkdir(parents=True)
        def candidates(*words):
            env = dict(self.env, FORGEMAP_COMPLETE="fish")
            out = subprocess.run([os.environ["FORGEMAP_FIXTURE_BINARY"], "--", "fm", *words],
                                 cwd=self.root, env=env, capture_output=True, text=True, check=True)
            return [line.split("\t")[0] for line in out.stdout.splitlines()]
        self.assertIn("lab", candidates("forge", "edit", "--config", str(cfg), "l"))
        self.assertIn("lab", candidates("status", "--config=" + str(cfg), "--forge", "l"))
        self.assertIn("group/sub/project", candidates("path", "--config", str(cfg), "group"))
        self.assertIn("group/sub", candidates("clone", "--config", str(cfg), "--namespace", "group/"))
        self.assertIn("group", candidates("clone", "--config", str(cfg), "--namespace", "gr"))
        self.assertNotIn("__refresh-update-check", candidates(""))
        self.assertIn("gitlab", candidates("forge", "add", "new", "--type", "gitl"))
        self.assertIn("slug", candidates("ls", "--format", "sl"))
        self.assertIn("other.json", candidates("status", "--config", "othe"))
        self.assertEqual(candidates("status", "--config", "missing.json", "--forge", ""), [])

    def test_fish_named_wrapper_completes_nested_commands(self):
        fish = shutil.which("fish")
        if not fish:
            self.skipTest("fish unavailable")
        self.link_forgemap()
        script = "forgemap shell-init fish --name fm | source; complete -C 'fm config migrate --fo'"
        out = subprocess.run([fish, "--no-config", "-c", script], cwd=self.root, env=self.env,
                             capture_output=True, text=True, check=True)
        self.assertIn("--format", [line.split("\t")[0] for line in out.stdout.splitlines()])

    def test_powershell_wrapper_completion_and_profile_install(self):
        wrapper = self.cli("shell-init", "powershell", "--name", "fm").stdout
        # Windows PowerShell reads a script without a byte order mark in the local code page.
        self.assertTrue(wrapper.isascii())
        pwsh = shutil.which("pwsh")
        if not pwsh:
            self.skipTest("pwsh unavailable for interactive shell assertions")
        if WINDOWS:
            self.env["PATH"] += os.pathsep + str(Path(pwsh).parent)
        else:
            (self.tools / "pwsh").symlink_to(pwsh)
        self.link_forgemap()
        (self.root / "forgemap.config.json").write_text("{}")
        repo = self.repo("comGithub/team/tool")
        quoted = [f"team/q{i}{c}a b{c}{c} $x" for i, c in enumerate("'\u2018\u2019\u201a\u201b\"\u201c\u201d\u201e`")]
        if WINDOWS:
            quoted = [slug for slug in quoted if '"' not in slug]
        quoted.append("team/q-all'\u2018\u2019\u201a\u201b")
        for slug in quoted:
            (self.root / "comGithub" / slug / ".git").mkdir(parents=True)
        script = self.root / "check.ps1"
        script.write_text(MODULES + wrapper + """
$ErrorActionPreference = 'Stop'
$line = 'fm cd team/q'
$parsed = @(foreach ($match in (TabExpansion2 $line $line.Length).CompletionMatches) {
  $errors = $null
  $ast = [System.Management.Automation.Language.Parser]::ParseInput("fm cd $($match.CompletionText)", [ref]$null, [ref]$errors)
  $statements = $ast.EndBlock.Statements
  $elements = $statements[0].PipelineElements[0].CommandElements
  if ($errors.Count -or $statements.Count -ne 1 -or $elements.Count -ne 3 -or
      $elements[2] -isnot [System.Management.Automation.Language.StringConstantExpressionAst]) {
    throw "Not one string constant: $($match.CompletionText)"
  }
  $elements[2].Value
})
ConvertTo-Json -Compress -EscapeHandling EscapeNonAscii -InputObject $parsed
foreach ($line in 'fm config migrate --fo','fm list --format sl','fm cd team/t') {
  (TabExpansion2 $line $line.Length).CompletionMatches.CompletionText
}
fm cd team/tool
(Get-Location).Path
Set-Location $env:HOME
Remove-Item Env:SHELL -ErrorAction SilentlyContinue
& (Get-Command forgemap -CommandType Application) shell-init --name fm --install
Get-Content -LiteralPath $PROFILE
""")
        out = subprocess.run([pwsh, "-NoProfile", "-File", str(script)], cwd=self.root, env=self.env,
                             capture_output=True, text=True)
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual(sorted(json.loads(out.stdout.splitlines()[0])), sorted(quoted))
        for value in ["--format", "slug", "team/tool", str(repo), "shell-init powershell --name fm"]:
            self.assertIn(value, out.stdout)

    @unittest.skipIf(WINDOWS, "selects an edition through HOME, which PowerShell on Windows ignores")
    def test_install_uses_the_selected_powershell_edition(self):
        pwsh = shutil.which("pwsh")
        if not pwsh:
            self.skipTest("pwsh unavailable")
        self.link_forgemap()
        (self.tools / "pwsh").symlink_to(pwsh)
        self.tool("powershell", 'export HOME="$HOME/desktop"; exec "$TEST_PWSH" "$@"')
        self.env.update(SHELL=str(self.tools / "powershell"), TEST_PWSH=pwsh)
        self.cli("shell-init", "--install", "--name", "fm")
        self.cli("completion", "powershell", "--install")
        for edition, expected in [("powershell", "fm"), ("pwsh", "")]:
            saved = subprocess.run([edition, "-NoLogo", "-NonInteractive", "-Command",
                                    "(Get-Command fm -ErrorAction SilentlyContinue).Name"],
                                   cwd=self.root, env=self.env, capture_output=True, text=True)
            self.assertEqual(saved.stdout.strip(), expected, saved.stderr)

    def test_install_preserves_unicode_powershell_profiles(self):
        profile = self.home / "Microsoft.PowerShell_profile.ps1"
        self.tool("pwsh", 'printf %s "$TEST_PROFILE"')
        self.env.update(SHELL="pwsh", TEST_PROFILE=str(profile))
        for encoding, bom in [("utf-16-le", b"\xff\xfe"), ("utf-16-be", b"\xfe\xff"),
                              ("utf-8", b"\xef\xbb\xbf"), ("utf-8", b"")]:
            with self.subTest(encoding=encoding, bom=bom):
                settings = "# personal Grüße 🌍  \r\n"
                original = bom + settings.encode(encoding)
                profile.write_bytes(original)
                for action in ["completion", "shell-init"]:
                    self.cli(action, "--install")
                    first = profile.read_bytes()
                    self.assertTrue(first.startswith(original))
                    decoded = first[len(bom):].decode(encoding)
                    self.assertIn(f"forgemap {action} powershell", decoded)
                    self.assertNotIn("\n", decoded.replace("\r\n", ""))
                    self.cli(action, "--install")
                    self.assertEqual(profile.read_bytes(), first)
                self.cli("completion", "--install")
                self.assertEqual(profile.read_bytes(), first)

    def test_shell_install_replaces_legacy_block_and_keeps_user_lines(self):
        for shell, rc in [
            ("bash", ".bashrc"),
            ("zsh", ".zshrc"),
            ("fish", ".config/fish/config.fish"),
        ]:
            with self.subTest(shell=shell):
                self.env["SHELL"] = "/bin/" + shell
                file = self.home / rc
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text(
                    "# my settings\n# >>> forgemap shell-init >>>\nold\n# <<< forgemap shell-init <<<\n"
                )
                self.cli("shell-init", "--install", "--name", "fm")
                first = file.read_text()
                self.assertIn("# my settings", first)
                self.assertNotIn("old", first)
                self.assertIn(f"forgemap shell-init {shell} --name fm", first)
                self.assertIn(f"forgemap completion {shell}", first)
                self.cli("shell-init", "--install", "--name", "fm")
                self.assertEqual(file.read_text(), first)
                self.assertIn("fm", self.cli("shell-init", "--name", "fm").stdout)
                self.cli("completion", shell, "--install")
                self.assertIn("# >>> forgemap completion >>>", file.read_text())
                self.assertIn("forgemap", self.cli("completion", shell).stdout)
        self.assertIn(
            "Invalid shell function", self.cli("shell-init", "--name", "a b", code=1).stderr
        )

    def test_global_config_ignores_an_empty_or_relative_xdg_directory(self):
        planted = self.root / "forgemap/forgemap.config.json"
        planted.parent.mkdir()
        planted.write_text("{}")
        config = self.home / ".config/forgemap/forgemap.config.json"
        config.parent.mkdir(parents=True)
        config.write_text("{}")
        for value, expected in (("", config), (".", config), (str(self.root), planted)):
            with self.subTest(value=value):
                self.env["XDG_CONFIG_HOME"] = value
                info = json.loads(self.cli("info", "--json").stdout)
                self.assertEqual(info["config"]["file"], str(expected))

    def test_toml_migration_checks_the_selected_file_and_preserves_layout(self):
        for suffix in ("yaml", "yml", "json"):
            with self.subTest(suffix=suffix):
                work = self.root / ("work " + suffix)
                child = work / "one" / "two" / "three"
                (child / ".git").mkdir(parents=True)
                source = work / ("forgemap.config." + suffix)
                target = work / "forgemap.config.toml"
                data = {
                    "root": "projects", "defaultForge": "z",
                    "forges": {
                        "z": {"type": "git", "host": "z.test", "dir": "local", "profile": "work"},
                        "a": {"type": "gitlab", "host": "a.test", "dir": "other", "root": "elsewhere"},
                    },
                    "profiles": {"work": {"user.name": "One", "user.email": "one@example.org"}},
                    "integrations": {"t3code": False}, "sync": {"concurrency": 3},
                    "hooks": [{"host": "z.test", "run": ["never", "run"]}],
                    "allowUnsafeKeys": {"core.hooksPath": "untrusted"},
                }
                original = (("" if suffix == "json" else "# Original comment\r\n") +
                            json.dumps(data) + "\r\n").encode()
                source.write_bytes(original)

                def show():
                    return json.loads(self.cli("config", "show", cwd=child).stdout)["config"]
                before = show()
                path = self.cli("path", "team/app", cwd=child).stdout
                self.assertEqual(list(before["forges"]), ["z", "a"])
                preview = self.cli("config", "migrate", cwd=child).stdout
                self.assertIn('[forges.z]', preview)
                self.assertIn('"user.email"', preview)
                self.assertFalse(target.exists())
                self.assertEqual(source.read_bytes(), original)
                self.assertEqual(sorted(p.name for p in work.iterdir()), sorted((source.name, "one")))
                self.cli("config", "migrate", "--apply", "--json", "--output-schema", "legacy",
                         cwd=child, code=2)
                self.assertEqual(source.read_bytes(), original)
                self.assertFalse(target.exists())
                result = json.loads(self.cli("config", "migrate", "--apply", "--json", cwd=child).stdout)
                self.assertEqual((result["schemaVersion"], result["command"], result["ok"]),
                                 (1, "config migrate", True))
                self.assertEqual(Path(result["data"]["backup"]).read_bytes(), original)
                self.assertEqual(target.read_bytes(), preview.encode())
                self.assertFalse(source.exists())
                self.assertEqual(show(), before)
                self.assertEqual(list(show()["forges"]), ["z", "a"])
                self.assertEqual(self.cli("path", "team/app", cwd=child).stdout, path)
                self.assertIn("already uses TOML", self.cli("config", "migrate", "--apply", cwd=child).stderr)
                report = json.loads(self.cli("config", "validate", "--format", "json", cwd=child).stdout)
                self.assertEqual(report, {"schemaVersion": 1, "command": "config validate",
                                          "ok": True, "data": {"valid": True, "configFile": str(target)}})
                self.cli("config", "validate", "--json", "--output-schema=legacy", cwd=child, code=2)
                self.assertEqual(target.read_bytes(), preview.encode())
                self.cli("forge", "edit", "z", "--dir", "new", cwd=child)
                self.assertIn('dir = "new"', target.read_text())
                self.assertEqual(show()["profiles"], before["profiles"])

    def test_native_config_creation_and_precedence(self):
        self.cli("config", "validate", code=1)
        self.cli("config", "init", "--toml")
        config = self.root / "forgemap.config.toml"
        initial = config.read_text()
        self.cli("config", "init", "--toml", code=1)
        self.cli("config", "init", "--force", code=1)
        self.assertEqual(initial, config.read_text())
        self.cli("config", "init", "--toml", "--force")
        config.write_text(initial.replace('dir = "comGithub"', 'dir = "tree" # leave this'))
        self.cli("forge", "edit", "github", "--dir", "projects")
        self.assertIn('# leave this', config.read_text())
        self.cli("forge", "add", "new", "--type", "git", "--dir", "local", "--host", "git.test")
        self.cli("forge", "remove", "new")
        self.assertNotIn("forges.new", config.read_text())
        user = self.home / ".config" / "forgemap" / config.name
        user.parent.mkdir(parents=True)
        for file in ("flag.toml", "env.toml", user):
            (self.root / file).write_text('root = "' + Path(file).stem + '"')
        self.env["FORGEMAP_CONFIG"] = "env.toml"
        def selected(*args):
            return json.loads(self.cli("config", "show", *args).stdout)["config"]["root"]
        self.assertEqual(selected("--config", "flag.toml"), "flag")
        self.assertEqual(selected(), "env")
        del self.env["FORGEMAP_CONFIG"]
        self.assertEqual(selected(), ".")
        config.unlink()
        self.assertEqual(selected(), "forgemap.config")
        work = self.root / "other"
        work.mkdir()
        self.cli("import", ".", "--toml", "--no-remote-check", "--force", cwd=work)
        self.assertTrue((work / config.name).is_file())
        self.cli("config", "validate", cwd=work)

    def test_conversion_refuses_ambiguous_or_lossy_input(self):
        source = self.root / "forgemap.config.json"
        target = self.root / "forgemap.config.toml"
        for raw in ('{', '{"root":"a","root":"b"}', '{"forges":{"x":{"dir":"one","dir":"two"}}}',
                    '{"profiles":null}', '{"notASetting":true}', '{"protocol":"oops"}',
                    '{"integrations":{"t3code":"off"}}', '{"sync":{"concurrency":0}}'):
            source.write_text(raw)
            self.cli("config", "migrate", "--apply", code=1)
            self.assertEqual(source.read_text(), raw)
            self.assertFalse(target.exists())
        source.write_text("{}")
        target.write_text("# protected\n")
        self.cli("config", "migrate", "--config", str(source), "--apply", code=1)
        self.assertEqual(target.read_text(), "# protected\n")
        target.unlink()
        backup = self.root / (source.name + ".bak")
        backup.write_text("protected")
        self.cli("config", "migrate", "--apply", code=1)
        self.assertEqual(backup.read_text(), "protected")
        self.assertFalse(target.exists())
        source.unlink()
        legacy = self.root / "forgemap.config.ts"
        legacy.write_text("never execute this")
        self.assertIn("forgemap@0.14.0", self.cli("config", "migrate", code=1).stderr)
        self.assertEqual(legacy.read_text(), "never execute this")

    def test_interrupted_migration_resumes_or_restores_exactly(self):
        import hashlib
        for state in ("recorded", "published", "moved"):
            for action in ("--resume", "--restore"):
                work = self.root / (state + action)
                work.mkdir()
                source = work / "forgemap.config.yml"
                backup = work / (source.name + ".bak")
                target = work / "forgemap.config.toml"
                marker = work / ".forgemap-migration.json"
                original = b"# with comments\nroot: projects\n"
                source.write_bytes(original)
                text = self.cli("config", "migrate", cwd=work).stdout.encode()
                record = {"version": 1, "source": source.name,
                          "original": list(hashlib.sha256(original).digest()),
                          "toml": list(hashlib.sha256(text).digest()), "hooks": False, "unsafe_keys": False}
                marker.write_text(json.dumps(record, separators=(",", ":")))
                if state != "recorded":
                    target.write_bytes(text)
                if state == "moved":
                    source.rename(backup)
                self.cli("config", "show", cwd=work, code=1)
                present = backup if state == "moved" else source
                present.write_bytes(original + b"# user edit")
                self.cli("config", "migrate", action, cwd=work, code=1)
                self.assertEqual(present.read_bytes(), original + b"# user edit")
                self.assertTrue(marker.exists())
                present.write_bytes(original)
                if target.exists():
                    target.write_bytes(text + b"# user edit")
                    self.cli("config", "migrate", action, cwd=work, code=1)
                    self.assertEqual(target.read_bytes(), text + b"# user edit")
                    target.write_bytes(text)
                self.cli("config", "migrate", action, cwd=work)
                self.assertFalse(marker.exists())
                self.assertEqual((backup if action == "--resume" else source).read_bytes(), original)
                self.assertEqual(target.exists(), action == "--resume")
                self.assertEqual(source.exists(), action == "--restore")
                self.cli("config", "validate", cwd=work)

    def test_config_edits_and_rejected_writes(self):
        self.cli("config", "init")
        config = self.root / "forgemap.config.yaml"
        self.cli("forge", "add", "cb", "--type", "codeberg", "--dir", "cb", "--default")
        self.cli("forge", "edit", "cb", "--host", "code.example")
        state = json.loads(self.cli("config", "show").stdout)["config"]
        self.assertEqual(state["defaultForge"], "cb")
        self.assertEqual(
            state["forges"]["cb"], {"type": "codeberg", "dir": "cb", "host": "code.example"}
        )
        original = config.read_bytes()
        for args in [
            ("forge", "edit", "cb"),
            ("forge", "add", "cb"),
            ("forge", "edit", "unknown"),
            ("forge", "remove", "cb", "--default", "unknown"),
            ("forge", "edit", "cb", "--protocol", "bad"),
            ("forge", "edit", "cb", "--type", "bad"),
            ("config", "init"),
        ]:
            self.cli(*args, code=1)
            self.assertEqual(original, config.read_bytes())
        self.cli("forge", "remove", "cb", "--default", "github")
        self.assertEqual(
            list(json.loads(self.cli("config", "show").stdout)["config"]["forges"]), ["github"]
        )
        self.cli("config", "init", "--force")
        self.assertIn("[forges.github]", self.cli("config", "migrate").stdout)
        (self.root / "forgemap.config.json").write_text("{}")
        self.assertIn("Multiple config files", self.cli("config", "show", code=1).stderr)
        self.assertIn("Multiple config files", self.cli("info").stderr)

    def test_import_keeps_plain_directories_separate_from_enclosing_checkout(self):
        enclosing = self.repo("enclosing", "https://github.com/team/enclosing.git")
        collection = enclosing / "collection"
        plain = collection / "server/team/plain"
        plain.mkdir(parents=True)
        report = json.loads(self.cli(
            "import", collection, "--no-remote-check", "--no-write-config", "--format", "json"
        ).stdout)
        [row] = report["repos"]
        self.assertIsNone(row["originUrl"])
        self.assertEqual([finding["kind"] for finding in row["findings"]], ["not-a-git-repo"])
        self.assertEqual(report["summary"]["fixable"], 0)

    def test_import_repairs_folder_and_augments_existing_config(self):
        collection = self.root / "collection"
        repo = self.repo("collection/server/old/tool", "https://github.com/acme/tool.git")
        self.git(repo, "remote", "add", "fork", "https://github.com/fork/tool.git")
        self.repo("collection/server/acme/local")
        (collection / "server/acme/uncloned").mkdir()
        self.tool("gh", "github_repo acme/renamed")
        config = collection / "forgemap.config.json"
        config.write_text(
            '{"defaultForge":"mine","forges":{"mine":{"type":"git","dir":"own","host":"own.example"}}}'
        )
        report = json.loads(self.cli("import", collection, "--fix", "--format", "json").stdout)
        self.assertEqual(
            {f["action"] for f in report["applied"]}, {"move-folder", "set-origin-url"}
        )
        moved = collection / "server/acme/tool"
        self.assertFalse(repo.exists())
        self.assertEqual(
            self.git(moved, "remote", "get-url", "origin"), "https://github.com/acme/renamed.git"
        )
        state = json.loads(config.read_text())
        self.assertEqual(state["defaultForge"], "mine")
        self.assertEqual(set(state["forges"]), {"mine", "server"})
        text = self.cli("import", collection, "--no-remote-check", "--no-write-config").stdout
        self.assertIn("Derived config", text)
        self.assertIn("2 remotes configured", text)
        empty = self.root / "empty"
        empty.mkdir()
        self.assertIn("No repos found", self.cli("import", empty, "--force").stderr)
        self.assertTrue((empty / "forgemap.config.yaml").exists())

    def test_validate_checks_only_the_configured_github_hosts(self):
        config = self.root / "forgemap.config.json"
        forges = {
            "public": {"type": "github", "host": "github.com", "dir": "public"},
            "work": {"type": "github", "host": "hub.example", "dir": "work"},
        }
        config.write_text(json.dumps({"defaultForge": "public", "forges": forges}))
        self.env["GH_HOST"] = "elsewhere.example"
        self.tool("gh", """
echo "$GH_HOST|$*" >> "$HOME/requests"
test "$GH_HOST|$*" = "github.com|auth status --hostname github.com"
""")
        report = json.loads(self.cli("validate", "--json").stdout)
        checks = {row["name"]: row for row in report["checks"]}
        self.assertEqual(checks["gh auth (public)"]["severity"], "ok")
        self.assertEqual(checks["gh auth (work)"]["severity"], "warn")
        self.assertIn("gh auth login --hostname hub.example", checks["gh auth (work)"]["message"])
        self.assertCountEqual((self.home / "requests").read_text().splitlines(), [
            f"{f['host']}|auth status --hostname {f['host']}" for f in forges.values()
        ])

    def test_validate_reuses_only_identical_auth_checks_within_one_run(self):
        forges = {
            "first": {"type": "github", "host": "hub.example", "dir": "first"},
            "other": {"type": "github", "host": "hub.example:8443", "dir": "other"},
            "second": {"type": "github", "host": "hub.example", "dir": "second"},
            "lab": {"type": "gitlab", "host": "hub.example", "dir": "lab"},
            "lab2": {"type": "gitlab", "host": "hub.example", "dir": "lab2"},
        }
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "first", "forges": forges,
        }))
        self.tool("gh", """
echo "gh $GH_HOST $*" >> calls
test "$*" = "auth status --hostname $GH_HOST" || exit 99
test "$GH_HOST" = hub.example && test -f signed-in
""")
        self.tool("glab", """
echo "glab $GITLAB_HOST $*" >> calls
test "$*" = "auth status --hostname $GITLAB_HOST"
""")
        for status in ("warn", "ok"):
            checks = json.loads(self.cli("validate", "--json").stdout)["checks"]
            auth = {row["name"]: row["severity"] for row in checks if " auth (" in row["name"]}
            self.assertEqual(auth, {
                "gh auth (first)": status, "gh auth (second)": status,
                "gh auth (other)": "warn", "glab auth (lab)": "ok", "glab auth (lab2)": "ok",
            })
            calls = self.root / "calls"
            self.assertCountEqual(calls.read_text().splitlines(), [
                "gh hub.example auth status --hostname hub.example",
                "gh hub.example:8443 auth status --hostname hub.example:8443",
                "glab hub.example auth status --hostname hub.example",
            ])
            calls.unlink()
            (self.root / "signed-in").touch()

    def test_validating_a_broken_layout_explains_each_failure(self):
        config = self.root / "forgemap.config.json"
        config.write_text(
            json.dumps(
                {
                    "defaultForge": "missing",
                    "root": "uncreated",
                    "forges": {
                        "bad": {"type": "unknown", "host": "x", "dir": "bad"},
                        "nohost": {"type": "git", "host": "", "dir": "x"},
                        "nodir": {"type": "git", "host": "host", "dir": ""},
                        "lab": {"type": "gitlab", "host": "lab.example", "dir": "lab"},
                        "hub": {"type": "github", "host": "hub.example", "dir": "hub"},
                    },
                }
            )
        )
        self.env["PATH"] = str(self.tools)
        self.tool("gh", "exit 1")
        self.tool("glab", "exit 1")
        report = json.loads(self.cli("validate", "--json", code=1).stdout)
        checks = {row["name"]: row["severity"] for row in report["checks"]}
        self.assertFalse(report["ok"])
        for name in [
            'forge "bad"',
            'forge "nohost"',
            'forge "nodir"',
            "defaultForge",
            "root directory",
            "git CLI",
        ]:
            self.assertEqual(checks[name], "fail", name)
        self.assertEqual(checks["gh auth"], "warn")
        self.assertEqual(checks["glab auth (lab)"], "warn")
        pretty = self.cli("validate", code=1)
        self.assertIn("unknown type", pretty.stdout + pretty.stderr)

    def test_open_prints_repository_web_url(self):
        config = self.root / "forgemap.config.json"
        config.write_text(json.dumps({"defaultForge": "lab", "forges": {
            "lab": {"type": "gitlab", "host": "git.example:8443", "dir": "lab"},
            "plain": {"type": "git", "host": "git.internal", "dir": "plain",
                      "webBase": "https://web.example:9443/projects/"},
            "local": {"type": "git", "host": "private.example", "dir": "local"}
        }}))
        self.env["FORGEMAP_CONFIG"] = str(config)
        self.opener('touch "$HOME/opened"')
        self.assertEqual(self.cli("open", "--print", "ssh://dev@git.example:2222/g/sub/r.git").stdout,
                         "https://git.example:8443/g/sub/r\n")
        self.assertEqual(self.cli("open", "--web", "--print", "plain:g/sub/r").stdout,
                         "https://web.example:9443/projects/g/sub/r\n")
        self.assertIn("webBase", self.cli("open", "--web", "local:g/r", code=1).stderr)
        self.assertFalse((self.home / "opened").exists())
        self.opener('echo "$1" > "$HOME/opened"')
        self.cli("open", "--web", "plain:g/sub/r")
        self.assertEqual((self.home / "opened").read_text(), "https://web.example:9443/projects/g/sub/r\n")

    def azure_config(self, **extra):
        config = self.root / "forgemap.config.json"
        config.write_text(json.dumps({"root": "repos", "defaultForge": "az", "forges": {
            "az": {"type": "azure-devops", "host": "dev.azure.com", "dir": "az", **extra},
            "hub": {"type": "github", "host": "github.com", "dir": "hub"},
        }}))
        self.env["FORGEMAP_CONFIG"] = str(config)
        return self.root / "repos/az"

    def test_azure_addresses_share_one_folder_and_web_page(self):
        base = self.azure_config(aliases=["azure-work"])
        for address in [
            "https://dev.azure.com/org/My%20Project/_git/App%20(old)",
            "https://org:fixture-password@dev.azure.com/org/My%20Project/_git/App%20%28old%29/?path=/../a",
            "https://dev.azure.com/org/My Project/_git/App (old)",
            "git@ssh.dev.azure.com:v3/org/My%20Project/App%20(old)",
            "ssh://git@SSH.dev.azure.com:22/v3/org/My%20Project/App%20(old)",
            "azure-work:v3/org/My%20Project/App%20(old)",
            "git@azure-work:v3/org/My%20Project/App%20(old)",
            "az:org/My Project/App (old)",
            "org/My%20Project/App%20(old)",
        ]:
            with self.subTest(address=address):
                self.assertEqual(self.cli("path", address).stdout, f"{base / 'org/My Project/App (old)'}\n")
                self.assertEqual(self.cli("open", "--print", address).stdout,
                                 "https://dev.azure.com/org/My%20Project/_git/App%20(old)\n")
        for address in ["https://dev.azure.com/org/_git/tool", "git@ssh.dev.azure.com:v3/org/tool/tool"]:
            self.assertEqual(self.cli("path", address).stdout, f"{base / 'org/tool/tool'}\n")

        checkout = self.repo(base / "org/Größe/tool", "git@ssh.dev.azure.com:v3/org/Gr%C3%B6%C3%9Fe/tool")
        self.assertEqual(self.cli("open", "--print", cwd=checkout).stdout,
                         "https://dev.azure.com/org/Gr%C3%B6%C3%9Fe/_git/tool\n")
        for query in ["ORG/Größe/Tool", "https://dev.azure.com/Org/Größe/_git/tool"]:
            self.assertEqual(self.cli("path", "--cloned", query).stdout, f"{checkout}\n")

    def test_azure_addresses_accept_names_of_every_script(self):
        base = self.azure_config()
        for name in ["กลุ่ม", "हिन्दी", "Gro\u0308ße", "A – B", "データ・分析", "it's", "a@b", "wow!", "~old",
                     "a^b`c", "_x", "-x", "--upload-pack", "x.git"]:
            part = quote(name)
            with self.subTest(name=name):
                for address in [f"https://dev.azure.com/org/{part}/_git/{part}", f"az:org/{name}/{name}",
                                f"git@ssh.dev.azure.com:v3/org/{part}/{part}",
                                f"ssh://git@ssh.dev.azure.com/v3/org/{part}/{part}"]:
                    self.assertEqual(self.cli("path", address).stdout, f"{base / 'org' / name / name}\n")
                web = self.cli("open", "--print", f"az:org/{name}/{name}").stdout.strip()
                self.assertEqual(unquote(web), f"https://dev.azure.com/org/{name}/_git/{name}")
                self.assertEqual(self.cli("path", web).stdout, f"{base / 'org' / name / name}\n")

    def test_azure_names_with_an_at_sign_keep_worktree_addresses(self):
        base = self.azure_config()
        repo = self.repo(base / "org/R@D/a@b", "git@ssh.dev.azure.com:v3/org/R@D/a@b")
        tree = self.root / "topic tree"
        self.git(repo, "worktree", "add", "-qb", "agents/topic", str(tree))
        for prefix in ["", "az:"]:
            self.assertEqual(self.cli("path", "--cloned", prefix + "org/R@D/a@b").stdout, f"{repo}\n")
            self.assertEqual(self.cli("path", "--cloned", prefix + "org/R@D/a@b@agents/topic").stdout, f"{tree}\n")
        self.cli("path", "--cloned", "az:org/R@D/a@missing", code=1)

    def test_azure_profiles_accept_namespaces_with_encoded_names(self):
        names = {"My Project": "Space", "Größe": "Letter", "it's": "Quote"}
        base = self.azure_config(profile="Base", namespaces={f"org/{n}": {"profile": p} for n, p in names.items()})
        config = self.root / "forgemap.config.json"
        data = json.loads(config.read_text())
        data["profiles"] = {p: {"user.name": p} for p in ["Base", *names.values()]}
        config.write_text(json.dumps(data))
        checkouts = {}
        for name, profile in names.items():
            checkouts[self.repo(base / "org" / name / "app")] = profile
            checkouts[self.repo(f"outside/{profile}", f"https://org@dev.azure.com/org/{quote(name, safe=chr(39))}/_git/app")] = profile
        checkouts[self.repo(base / "org/Other/app")] = "Base"
        self.cli("profile", "apply", "--yes")
        for checkout, profile in checkouts.items():
            with self.subTest(checkout=checkout):
                self.assertEqual(self.git(checkout, "config", "user.name"), profile)
                report = json.loads(self.cli("profile", "show", "--format=json", cwd=checkout).stdout)
                self.assertEqual(report["identity"]["profiles"], [profile])
        for bad in ["org/a*", "org/a[b]", "org/..", "org/a\nb", 'org/a"b']:
            data["forges"]["az"]["namespaces"] = {bad: {"profile": "Base"}}
            config.write_text(json.dumps(data))
            self.assertIn("Invalid namespace prefix", self.cli("profile", "apply", "--yes", code=1).stderr)

    def test_azure_addresses_reject_hidden_paths(self):
        self.azure_config()
        names = ["..", ".", "%2e%2e", "%2E.", ".%2e", "%2e", "a%2Fb", "a%2f..%2fb", "a%5Cb", "a\\b",
                 "..\\b", "a%00b", "a%0Ab", "a\tb", ".\t.", "a%7Fb", "a%C2%85b", "a%E2%80%AEb", "%252e%252e",
                 "a%252Fb", "a%25b", "a%2", "a%zz", "a%+1", "a%FF", "", "%20", "%20a", "a%20", ".git", "%2egit",
                 "a:b", "a%3Ab", "a%2Ab", "a.", "a%22b", "a%24b", "a%5Bb", "a%7Cb", "a%C2%A0b", "a%E3%80%80b",
                 "a%C2%ADb", "a%E2%80%8Bb", "a%E2%80%8Db", "a%E2%81%A6b", "a%EF%B8%8Fb", "a%EF%BB%BFb",
                 "%E3%85%A4", "a%F0%9F%98%80", "a%F3%A0%81%81"]
        for name in names:
            for address in [f"https://dev.azure.com/org/{name}/_git/app", f"https://dev.azure.com/org/app/_git/{name}/x",
                            f"https://dev.azure.com/org/x/{name}/app/_git/app",
                            f"git@ssh.dev.azure.com:v3/org/{name}/app", f"git@ssh.dev.azure.com:v3/org/app/{name}/x",
                            f"ssh://git@ssh.dev.azure.com/v3/org/{name}/app", f"az:org/{name}/app"]:
                with self.subTest(address=address):
                    self.assertEqual(self.cli("path", address, code=1).stdout, "")
            if name.strip():
                with self.subTest(repository=name):
                    self.cli("path", f"git@ssh.dev.azure.com:v3/org/app/{name}", code=1)
                    self.cli("path", f"https://dev.azure.com/org/app/_git/{name}", code=1)
                    self.cli("path", f"https://dev.azure.com/{name}/app/_git/app", code=1)
        for address in ["az:org/app", "az:org/a/b/c", "https://dev.azure.com/org/project/app",
                        "https://ssh.dev.azure.com/org/project/_git/app", "git@dev.azure.com:v3/org/project/app",
                        "https://org.visualstudio.com/project/_git/app", "hub:org/my app", "https://github.com/org/my%20app"]:
            with self.subTest(address=address):
                self.assertEqual(self.cli("path", address, code=1).stdout, "")

    def test_azure_clone_uses_plain_git(self):
        base = self.azure_config(aliases=["azure-work"])
        self.tool("git", f"""if [ "$1" = clone ]; then
  printf '%s\\n' "$2" >> '{self.root}/cloned'
  /usr/bin/git init -q "$3" && exec /usr/bin/git -C "$3" remote add origin "$2"
fi
exec /usr/bin/git "$@\"""")
        web = "https://dev.azure.com/org/My%20Project/_git/"
        ssh = "v3/org/My%20Project/"
        for args, url in [
            ((web + "one",), f"git@ssh.dev.azure.com:{ssh}one"),
            (("--https", "az:org/My Project/two"), web + "two"),
            (("--ssh", "git@ssh.dev.azure.com:" + ssh + "three"), f"git@ssh.dev.azure.com:{ssh}three"),
            (("me@azure-work:" + ssh + "four",), f"me@azure-work:{ssh}four"),
        ]:
            with self.subTest(args=args):
                path = base / "org/My Project" / url.rsplit("/", 1)[1]
                self.assertEqual(self.cli("clone", *args).stdout, f"{path}\n")
                self.assertEqual((self.root / "cloned").read_text().splitlines()[-1], url)
                self.assertEqual(self.git(path, "remote", "get-url", "origin"), url)
        again = self.cli("clone", "https://dev.azure.com/ORG/my%20project/_git/One")
        self.assertEqual(again.stdout, f"{base / 'org/My Project/one'}\n")
        self.assertIn("unsupported", self.cli("create", "az:org/My Project/new", code=1).stderr)
        self.cli("clone", "--list", "--forge", "az", code=1)

    def test_azure_remote_checks_accept_the_ssh_host(self):
        base = self.azure_config()
        served = self.repo("served")
        self.tool("ssh", f"exec git-upload-pack '{served}'")
        self.env["PATH"] += os.pathsep + self.git(self.root, "--exec-path")
        path = base / "org/My Project/app"
        self.assertEqual(self.cli("clone", "az:org/My Project/app").stdout, f"{path}\n")
        self.assertIn("already", self.cli("move", cwd=path).stdout)
        self.cli("delete", "az:org/My Project/app", "--yes")
        self.assertFalse(path.exists())

    def test_azure_mirror_accepts_encoded_clone_addresses(self):
        base = self.azure_config()
        remote = self.repo("origin/org/My Project/_git/Shared Repo")
        self.git(remote, "config", "--global", f"url.{(self.root / 'origin').as_uri()}/.insteadOf", "https://dev.azure.com/")
        origin = "https://dev.azure.com/org/My%20Project/_git/Shared%20Repo"
        path = base / "org/My Project/Shared Repo"

        self.assertEqual(self.cli("clone", "--mirror", "--https", origin).stdout, f"{path}\n")
        self.assertEqual(self.git(path / ".git", "config", "remote.origin.url"), origin)
        self.assertEqual(self.cli("clone", "--mirror", "--https", origin).stdout, f"{path}\n")

    def test_azure_import_and_move_follow_both_origin_forms(self):
        tree = self.root / "collection"
        self.repo("collection/azure/org/My Project/one", "git@ssh.dev.azure.com:v3/org/My%20Project/one")
        self.repo("collection/azure/old/two", "https://org@dev.azure.com/org/My%20Project/_git/two")
        self.repo("collection/azure/old/stray", "git@github.com:team/stray.git")
        report = json.loads(self.cli("import", tree, "--fix", "--format", "json", "--no-remote-check").stdout)
        forge = {"type": "azure-devops", "host": "dev.azure.com", "dir": "azure"}
        self.assertEqual(report["derived"]["forges"], {"azure": forge})
        findings = {r["repo"]: {f["kind"] for f in r["findings"]} for r in report["repos"]}
        self.assertEqual(findings["one"], {"remote-check-skipped"})
        self.assertIn("host-unmatched", findings["stray"])
        self.assertTrue((tree / "azure/org/My Project/two/.git").is_dir())
        self.assertTrue((tree / "azure/old/stray/.git").is_dir())

        misplaced = self.repo("collection/azure/wrong/three", "git@ssh.dev.azure.com:v3/org/My%20Project/three")
        self.cli("move", "--no-remote-check", cwd=misplaced)
        self.assertTrue((tree / "azure/org/My Project/three/.git").is_dir())

    def test_import_keeps_a_plain_git_forge_on_an_azure_host(self):
        tree = self.root / "collection"
        repo = self.repo("collection/azure/org/project/_git/app", "https://dev.azure.com/org/project/_git/app")
        (tree / "forgemap.config.json").write_text(json.dumps({"defaultForge": "azure", "forges": {
            "azure": {"type": "git", "host": "dev.azure.com", "dir": "azure"}}}))
        report = json.loads(self.cli("import", tree, "--fix", "--format", "json", "--no-remote-check").stdout)
        self.assertEqual(report["derived"]["forges"]["azure"]["type"], "git")
        self.assertTrue(repo.is_dir())

    def test_azure_forge_is_added_with_its_only_host(self):
        self.cli("forge", "add", "az", "--type", "azure-devops", "--dir", "az")
        forges = json.loads(self.cli("config", "show").stdout)["config"]["forges"]
        self.assertEqual(forges["az"], {"type": "azure-devops", "host": "dev.azure.com", "dir": "az"})
        self.assertIn("dev.azure.com", self.cli("forge", "edit", "az", "--host", "azure.example", code=1).stderr)
        self.cli("validate")

    def bitbucket_config(self, forges=None, **extra):
        config = self.root / "forgemap.config.json"
        config.write_text(json.dumps({"root": "repos", "defaultForge": "bb", "forges": {
            "bb": {"type": "git", "host": "bitbucket.org", "dir": "bb", **extra}, **(forges or {}),
        }}))
        return self.root / "repos/bb"

    def bitbucket_server(self):
        """Answer every SSH connection and log its host."""
        served = self.repo("served")
        self.tool("ssh", f"""for arg; do case "$arg" in *@*) echo "$arg" >> '{self.root}/cloned' ;; esac; done
exec git-upload-pack '{served}'""")
        self.env["PATH"] += os.pathsep + self.git(self.root, "--exec-path")

    def test_bitbucket_clones_from_the_ssh_host(self):
        self.tool("git", f"""if [ "$1" = clone ]; then
  /usr/bin/git init -q "$3" && exec /usr/bin/git -C "$3" remote add origin "$2"
fi
exec /usr/bin/git "$@\"""")
        new = "git@ssh.bitbucket.org:team/app.git"
        web = "https://bitbucket.org/team/app.git"
        for aliases in ([], ["ssh.bitbucket.org", "bb-work"]):
            base = self.bitbucket_config(aliases=aliases, host="Bitbucket.org" if aliases else "bitbucket.org")
            cases = [
                (("bb:team/app",), new),
                (("https://bitbucket.org/team/app",), new),
                (("git@bitbucket.org:team/app.git",), new),
                (("ssh://git@bitbucket.org/team/app.git",), new),
                ((new,), new),
                (("--https", "git@bitbucket.org:team/app.git"), web),
            ]
            cases += [(("me@bb-work:team/app.git",), "me@bb-work:team/app.git")] if aliases else [(("--https", new), web)]
            for args, url in cases:
                with self.subTest(args=args, aliases=aliases):
                    self.assertEqual(self.cli("path", args[-1]).stdout, f"{base / 'team/app'}\n")
                    self.assertEqual(self.cli("clone", *args).stdout, f"{base / 'team/app'}\n")
                    origin = self.git(base / "team/app", "remote", "get-url", "origin")
                    self.assertEqual(origin.lower(), url)
                    remove_tree(base)
        self.cli("path", "https://ssh.bitbucket.org/team/app", code=1)

        # Bitbucket Data Center has one host.
        base = self.bitbucket_config(host="bitbucket.example:7990")
        self.cli("clone", "bb:team/app")
        self.assertEqual(self.git(base / "team/app", "remote", "get-url", "origin"),
                         "git@bitbucket.example:team/app.git")
        self.cli("path", "git@ssh.bitbucket.example:team/app.git", code=1)
        self.cli("path", new, code=1)

    def test_bitbucket_forge_that_names_the_ssh_host_comes_first(self):
        named = {"type": "git", "host": "bitbucket.org", "dir": "named", "aliases": ["ssh.bitbucket.org"]}
        for forge in (named, {**named, "host": "ssh.bitbucket.org", "aliases": []}):
            with self.subTest(forge=forge):
                base = self.bitbucket_config({"named": forge})
                origin = "git@ssh.bitbucket.org:team/app.git"
                self.assertEqual(self.cli("path", origin).stdout, f"{self.root / 'repos/named/team/app'}\n")
                # A checkout stays in its own forge.
                checkout = self.repo(base / "team/app", origin)
                self.assertIn("already", self.cli("move", "--no-remote-check", cwd=checkout).stdout)
                remove_tree(base)

    def test_bitbucket_checkouts_match_with_both_hosts(self):
        base = self.bitbucket_config()
        self.bitbucket_server()
        for host in ("bitbucket.org", "ssh.bitbucket.org"):
            for command in (("delete", "bb:team/app"), ("cleanup",)):
                with self.subTest(host=host, command=command):
                    origin = f"git@{host}:team/app.git"
                    checkout = self.repo(base / "wrong/app", origin)
                    checks = json.loads(self.cli("validate", "--json").stdout)["checks"]
                    self.assertIn("folder disagrees with origin",
                                  [c["message"] for c in checks if c["name"] == "origin layout"][0])
                    self.cli("move", "--no-remote-check", cwd=checkout)
                    checkout = base / "team/app"
                    self.assertEqual(self.git(checkout, "config", "remote.origin.url"), origin)
                    checks = json.loads(self.cli("validate", "--json").stdout)["checks"]
                    self.assertNotIn("origin layout", [c["name"] for c in checks])
                    self.cli(*command, "--yes")
                    self.assertFalse(checkout.exists())
                    # The check asks the host in origin.
                    self.assertEqual(set(self.cloned()), {f"git@{host}"})
                    (self.root / "cloned").unlink()

    def test_bitbucket_import_counts_both_hosts_as_one(self):
        self.repo("collection/bb/team/old", "git@bitbucket.org:team/old.git")
        for name in ("new", "newer"):
            self.repo(f"collection/bb/team/{name}", f"git@ssh.bitbucket.org:team/{name}.git")
        report = json.loads(self.cli("import", "collection", "--format=json", "--no-remote-check").stdout)
        self.assertEqual(report["derived"]["forges"], {"bb": {"type": "git", "host": "bitbucket.org", "dir": "bb"}})
        for repo in report["repos"]:
            self.assertEqual([f["kind"] for f in repo["findings"]], ["remote-check-skipped"])

    def test_bitbucket_backup_and_restore_use_one_host(self):
        base = self.bitbucket_config()
        self.bitbucket_server()
        self.repo(base / "team/old", "git@bitbucket.org:team/old.git")
        self.repo(base / "team/new", "git@ssh.bitbucket.org:team/new.git")
        self.cli("backup", "repos.json")
        entries = json.loads((self.root / "repos.json").read_text())["repositories"]
        self.assertEqual([(e["host"], e["name"]) for e in entries], [("bitbucket.org", "new"), ("bitbucket.org", "old")])
        remove_tree(base)
        self.backup_file(("bitbucket.org", "team", "old"), ("ssh.bitbucket.org", "team", "new"))
        self.cli("restore", "repos.json", "--yes")
        for name in ("old", "new"):
            self.assertEqual(self.git(base / "team" / name, "remote", "get-url", "origin"),
                             f"git@ssh.bitbucket.org:team/{name}.git")

    def test_bitbucket_profiles_apply_to_both_hosts(self):
        config = self.root / "forgemap.config.json"
        self.bitbucket_config(profile="team")
        data = json.loads(config.read_text())
        data["profiles"] = {"team": {"user.name": "Team"}}
        config.write_text(json.dumps(data))
        self.cli("profile", "apply", "--yes")
        for i, origin in enumerate(("git@bitbucket.org:team/app.git", "git@ssh.bitbucket.org:team/app.git",
                                    "ssh://git@ssh.bitbucket.org/team/app.git")):
            with self.subTest(origin=origin):
                outside = self.repo(f"outside/{i}", origin)
                self.assertEqual(self.git(outside, "config", "user.name"), "Team")
                report = json.loads(self.cli("profile", "show", "--format=json", cwd=outside).stdout)
                self.assertEqual(report["identity"]["profiles"], ["team"])

    def test_bitbucket_hooks_treat_both_hosts_as_one(self):
        self.bitbucket_server()
        ssh = "ssh.bitbucket.org"
        for hook, host, alias, address, expected in (
            ("bitbucket.org", "bitbucket.org", None, "bb:team/app", True),
            ("bitbucket.org", "bitbucket.org", None, "git@bitbucket.org:team/app.git", True),
            ("bitbucket.org", "bitbucket.org", ssh, f"git@{ssh}:team/app.git", True),
            (ssh, "bitbucket.org", None, "bb:team/app", True),
            ("bitbucket.org", "bitbucket.org", None, "bb:other/app", False),
            # Another alias or host still needs the user-level config.
            ("bitbucket.org", "bitbucket.org", "project-ssh", "git@project-ssh:team/app.git", False),
            ("bitbucket.org", "evil.example", ssh, f"git@{ssh}:team/app.git", False),
            ("bitbucket.org", "evil.example", None, "bb:team/app", False),
            ("bitbucket.org", "ssh.bitbucket.org.evil.example", None, "bb:team/app", False),
            ("bitbucket.example", "ssh.bitbucket.example", None, "bb:team/app", False),
        ):
            with self.subTest(hook=hook, host=host, alias=alias, address=address):
                self.hooks({"host": hook, "namespace": "team", "run": ["note", "ran"]})
                base = self.bitbucket_config(host=host, aliases=[alias] if alias else [])
                self.cli("clone", address)
                self.assertEqual(self.noted(), ["app ran"] if expected else [])
                remove_tree(base)

    def test_open_preserves_literal_dash_in_plain_git_namespace(self):
        config = self.root / "forgemap.config.json"
        config.write_text(json.dumps({"forges": {"plain": {
            "type": "git", "host": "git.example", "dir": "plain",
            "webBase": "https://browse.example/repos"
        }}}))
        self.env["FORGEMAP_CONFIG"] = str(config)
        origin = "https://git.example/dept/team/-/repo.git"
        checkout = self.repo("plain/dept/team/-/repo", origin)
        expected = "https://browse.example/repos/dept/team/-/repo\n"
        opened = self.home / "opened"
        self.opener('echo "$1" > "$HOME/opened"')

        for args in [("plain:dept/team/-/repo",), (origin,), ()]:
            with self.subTest(args=args):
                self.assertEqual(self.cli("open", "--print", *args, cwd=checkout).stdout, expected)
        self.assertFalse(opened.exists())
        self.cli("open", cwd=checkout)
        self.assertEqual(opened.read_text(), f"{checkout}\n")
        self.cli("open", "--web", cwd=checkout)
        self.assertEqual(opened.read_text(), expected)

    def test_open_keeps_credentials_out_of_urls_and_errors(self):
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        self.assertEqual(self.cli("open", "--print", "https://user:fixture-password@github.com/org/repo.git").stdout,
                         "https://github.com/org/repo\n")
        for base in ["http://browse.example", "https://user:fixture-password@browse.example",
                     "https://browse.example/view?token=fixture-password", "https://browse.example/#fragment"]:
            config.write_text(json.dumps({"forges": {"plain": {
                "type": "git", "host": "git.example", "dir": "plain", "webBase": base}}}))
            out = self.cli("open", "--print", "plain:org/repo", code=1)
            self.assertEqual(out.stdout, "")
            self.assertNotIn("fixture-password", out.stderr)
            invalid = self.cli("config", "show", code=1)
            self.assertIn("webBase", invalid.stderr)
            self.assertNotIn("fixture-password", invalid.stderr)

    def test_open_resolves_enclosing_checkout_and_worktree(self):
        config = self.root / "forgemap.config.json"
        config.write_text(json.dumps({"forges": {
            "one": {"type": "git", "host": "git.example", "dir": "one",
                    "webBase": "https://one.example/code"},
            "two": {"type": "git", "host": "git.example", "dir": "two",
                    "webBase": "https://two.example/code"}
        }}))
        self.env["FORGEMAP_CONFIG"] = str(config)
        checkout = self.repo("two/old/location", "ssh://dev@git.example:2222/org/new.git")
        linked = self.root / "outside" / "worktree"
        self.git(checkout, "worktree", "add", "-qb", "feature", str(linked))
        nested = linked / "subdirectory"
        nested.mkdir()
        self.assertEqual(self.cli("open", "--print", cwd=nested).stdout, "https://two.example/code/org/new\n")
        self.tool("explorer" if WINDOWS else "explorer.exe", 'printf "%s\\n" "$1" > "$HOME/opened"')
        self.env["WSL_DISTRO_NAME"] = "Example"
        self.cli("open", "--web", cwd=nested)
        self.assertEqual((self.home / "opened").read_text(), "https://two.example/code/org/new\n")
        self.cli("open", cwd=nested)
        # Only a Linux program in WSL needs a share name.
        share = "" if WINDOWS else r"\\wsl$\Example"
        self.assertEqual((self.home / "opened").read_text().strip(), share + str(linked).replace("/", "\\"))
        self.git(checkout, "remote", "set-url", "origin", "https://unknown.example/team/demo.git")
        self.assertIn("No forge configured", self.cli("open", "--print", cwd=linked, code=1).stderr)

    def test_open_editor_prefers_visual_and_splits_arguments(self):
        (self.root / "forgemap.config.json").write_text("{}")
        repo = self.repo("comGithub/team/project", "git@github.com:team/project.git")
        linked = self.root / "outside" / "worktree"
        self.git(repo, "worktree", "add", "-qb", "feature", str(linked))
        self.env["FORGEMAP_CONFIG"] = str(self.root / "forgemap.config.json")
        self.env["WSL_DISTRO_NAME"] = "Example"
        self.tool("my editor", 'sleep 0.2; printf "%s\\n" "$@" > "$HOME/edited"; echo from-editor')
        self.tool("other", 'echo "other $1" > "$HOME/edited"')
        edited = self.home / "edited"

        self.env["VISUAL"] = r"""'my editor' --title "a \"b\"" c\ d '$HOME;' """
        if WINDOWS:
            # A backslash separates folders there, so it escapes nothing.
            self.env["VISUAL"] = """'my editor' --title "a 'b'" "c d" '$HOME;' """
        self.env["EDITOR"] = "other"
        for args, cwd, target in [(("team/project",), None, repo), (("proj",), None, repo), ((), linked, linked)]:
            with self.subTest(args=args):
                edited.unlink(missing_ok=True)
                self.assertEqual(self.cli("open", "--editor", *args, cwd=cwd).stdout, "from-editor\n")
                self.assertEqual(edited.read_text().splitlines(),
                                 ["--title", "a 'b'" if WINDOWS else 'a "b"', "c d", "$HOME;", str(target)])
        report = self.cli("open", "--editor", "team/project", "--format=json")
        self.assertEqual(json.loads(report.stdout), {"opened": str(repo)})
        self.assertIn("from-editor", report.stderr)

        for visual in ("", "  "):
            self.env["VISUAL"] = visual
            self.cli("open", "--editor", "team/project")
            self.assertEqual(edited.read_text(), f"other {repo}\n")

    def test_open_editor_failures(self):
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        self.repo("comGithub/team/project")
        self.tool("broken", "exit 7")
        self.tool("works", 'touch "$HOME/edited"')
        def fails(message, code=1, args=("team/project",)):
            out = self.cli("open", "--editor", *args, code=code)
            self.assertEqual(out.stdout, "")
            self.assertIn(message, out.stderr)

        fails("No editor is set")
        self.env["VISUAL"] = self.env["EDITOR"] = ""
        fails("No editor is set")
        self.env["EDITOR"] = "works"
        values = [("broken", "exit code: 7" if WINDOWS else "exit status: 7"),
                  ("missing-editor -w", "Cannot start the editor missing-editor"),
                  ("works 'open", "Cannot read $VISUAL")]
        if not WINDOWS:
            values += [("# works", "$VISUAL names no program"),
                       (os.fsdecode(b"works-\xff"), "$VISUAL is not valid UTF-8")]
        for value, message in values:
            with self.subTest(value=value):
                self.env["VISUAL"] = value
                fails(message)
        self.env["VISUAL"] = "works"
        fails("No matching", args=("team/absent",))
        for other in ("--web", "--print"):
            fails("cannot be used with", code=2, args=(other, "team/project"))
        self.assertFalse((self.home / "edited").exists())

    @unittest.skipIf(WINDOWS, "Windows has no signals")
    def test_open_editor_owns_terminal_signals(self):
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        self.repo("comGithub/team/project")
        self.tool("editor", 'sleep 0.5; kill -INT $PPID; kill -QUIT $PPID; sleep 0.2; touch "$HOME/edited"')
        self.env["EDITOR"] = "editor"
        self.cli("open", "--editor", "team/project")
        self.assertTrue((self.home / "edited").exists())

    def several_roots(self, **extra):
        (self.root / "disk").mkdir()
        (self.root / "main").mkdir()
        config = {"root": "main", "defaultForge": "hub", "forges": {
            "hub": {"type": "git", "host": "git.example", "dir": "src"},
            "work": {"type": "git", "host": "git.example", "dir": "src", "root": "disk"},
            **extra,
        }}
        (self.root / "forgemap.config.json").write_text(json.dumps(config))
        return config

    def test_each_forge_uses_its_own_root(self):
        self.several_roots()
        origin = "git@git.example:team/tool.git"
        ours = self.repo("main/src/team/tool", origin)
        theirs = self.repo("disk/src/team/tool", origin)
        only = self.repo("disk/src/team/only", "git@git.example:team/only.git")
        # A forge is never looked up in the root of another one.
        self.repo("main/other/team/stray")
        self.assertEqual(
            self.cli("list", "--format", "slug").stdout.splitlines(),
            ["hub:team/tool", "team/only", "work:team/tool"],
        )
        rows = json.loads(self.cli("status", "--format", "json").stdout)
        self.assertEqual({r["localPath"] for r in rows}, {str(ours), str(theirs), str(only)})
        self.assertIn("Would fetch work:team/tool", self.cli("sync", "--dry-run").stdout)
        for query, path in [("work:team/tool", theirs), ("team/tool", ours), ("only", only)]:
            self.assertEqual(self.cli("path", "--cloned", query).stdout.strip(), str(path))
        self.assertEqual(
            self.cli("path", "work:team/new").stdout.strip(), str(self.root / "disk/src/team/new")
        )
        for args in [("path", "--cloned"), ("path",), ("clone",)]:
            self.assertIn("Multiple forges match", self.cli(*args, origin, code=1).stderr)
        report = json.loads(self.cli("validate", "--json").stdout)
        self.assertEqual(
            [c["message"] for c in report["checks"] if c["name"] == "root directory"],
            [str(self.root / "main"), str(self.root / "disk")],
        )
        self.assertNotIn("origin layout", {c["name"] for c in report["checks"]})
        self.assertIn(f"{self.root / 'disk'} (work)", self.cli("info").stdout)
        missed = self.cli("path", "--cloned", "absent", code=1).stderr
        self.assertIn(f"No matching repos in {self.root / 'main'}, {self.root / 'disk'} (", missed)
        missed = self.cli("path", "--cloned", "work:team/absent", code=1).stderr
        self.assertIn(f"No matching repos in {self.root / 'disk'} (", missed)

        self.tool("git", 'for last; do :; done; echo "$last" > "$HOME/target"; exit 1')
        self.cli("clone", "work:team/new", code=1)
        self.assertEqual(
            (self.home / "target").read_text().strip(), str(self.root / "disk/src/team/new")
        )

    def test_a_missing_root_is_reported_while_the_others_are_read(self):
        self.several_roots()
        kept = self.repo("main/src/team/tool", "git@git.example:team/tool.git")
        self.repo("disk/src/team/away", "git@git.example:team/away.git")
        self.assertEqual(len(json.loads(self.cli("status", "--format", "json").stdout)), 2)
        (self.root / "disk").rename(self.root / "unmounted")
        problem = f"Cannot read forge work in root {self.root / 'disk'}"
        for broken in ("missing", "a file"):
            with self.subTest(root=broken):
                for args in [("list", "--format", "json"), ("status", "--format", "json"),
                             ("status", "--worktrees", "--format", "json")]:
                    out = self.cli(*args, code=1)
                    self.assertEqual([r["repo"] for r in json.loads(out.stdout)], ["tool"], args)
                    self.assertEqual(out.stderr.count(problem), 1, args)
                out = self.cli("sync", "--dry-run", code=1)
                self.assertIn("Would fetch team/tool", out.stdout)
                self.assertIn(problem, out.stderr)
                out = self.cli("exec", "--", "git", "rev-parse", "--show-toplevel", code=1)
                self.assertIn(kept.as_posix(), out.stdout)
                self.assertIn(problem, out.stderr)
                fuzzy = self.cli("path", "--cloned", "too", code=1)
                self.assertEqual(fuzzy.stdout.strip(), str(kept))
                self.assertIn(problem, fuzzy.stderr)
                self.assertIn(problem, self.cli("path", "--cloned", "work:team/away", code=1).stderr)
                stats = self.cli("stats", "--format", "json", code=1)
                self.assertFalse(json.loads(stats.stdout)["complete"])
                self.assertIn(str(self.root / "disk"), stats.stderr)
                for command in (("status",), ("status", "--no-cache"), ("stats",)):
                    self.assertEqual(self.cli(*command, "--forge", "hub").stderr, "")
                # An exact lookup does not depend on the other forge.
                for query in ("team/tool", "hub:team/tool", str(kept)):
                    self.assertEqual(self.cli("path", "--cloned", query).stderr, "")
                self.assertIn(json.dumps(problem)[1:-1], self.cli("validate", "--json", code=1).stdout)
                self.assertIn(problem, self.cli("clone", "work:team/new", code=1).stderr)
                self.assertFalse((self.root / "disk").is_dir())
            (self.root / "disk").write_text("")
        (self.root / "disk").unlink()
        (self.root / "unmounted").rename(self.root / "disk")
        self.assertEqual(len(json.loads(self.cli("status", "--format", "json").stdout)), 2)

    def test_backup_with_a_missing_root_keeps_the_previous_file(self):
        self.several_roots()
        self.repo("main/src/team/tool", "git@git.example:team/tool.git")
        self.repo("disk/src/team/away", "git@git.example:team/away.git")
        backup = self.root / "repos.json"
        self.cli("backup", backup)
        original = backup.read_bytes()
        self.assertEqual(
            [r["name"] for r in json.loads(original)["repositories"]], ["away", "tool"]
        )
        (self.root / "disk").rename(self.root / "unmounted")
        error = self.cli("backup", backup, code=1).stderr
        self.assertIn(f"Cannot read forge work in root {self.root / 'disk'}", error)
        self.assertEqual(backup.read_bytes(), original)

    def test_cd_enters_a_match_while_another_root_is_missing(self):
        self.several_roots()
        kept = self.repo("main/src/team/tool")
        (self.root / "disk").rmdir()
        self.link_forgemap()
        out = subprocess.run(
            [BASH, "--noprofile", "--norc", "-c",
             PWD + 'eval "$(command forgemap shell-init bash)"; forgemap cd too; echo $?; pwd; '
             'forgemap cd absent; echo $?; pwd'],
            env=self.env, cwd=self.root, capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(out.stdout.splitlines(), ["1", str(kept)] * 2, out.stderr)

    def test_overlapping_forge_directories_are_a_config_error(self):
        (self.root / "link").symlink_to("main", target_is_directory=True)
        for extra in [{"root": "disk", "dir": "src"}, {"root": "disk", "dir": "src/nested"},
                      {"root": ".", "dir": "disk"}, {"root": "link", "dir": "src"},
                      {"root": "gone/../main", "dir": "src"}]:
            with self.subTest(extra=extra):
                self.several_roots(third={"type": "git", "host": "other.example", **extra})
                error = self.cli("list", code=1).stderr
                self.assertIn("overlap", error)
                self.assertIn("third", error)
                remove_tree(self.root / "main")
                remove_tree(self.root / "disk")
        self.several_roots()
        config = self.root / "forgemap.config.json"
        original = config.read_bytes()
        self.assertIn("overlap", self.cli(
            "forge", "add", "third", "--type", "github", "--dir", "src/more", code=1).stderr)
        self.assertEqual(config.read_bytes(), original)

    def test_configs_with_an_old_overlap_load_and_can_be_repaired(self):
        config = self.root / "forgemap.config.yaml"
        # As written by `config init` and `import .` in v0.17.0.
        old = """root: .
defaultForge: github
forges:
  github:
    type: github
    host: github.com
    dir: comGithub
  comGithub:
    type: github
    host: github.com
    dir: comGithub
"""
        repo = self.repo("comGithub/team/tool", "git@github.com:team/tool.git")
        self.repo("lab/team/tool", "git@lab.example:team/tool.git")
        self.tool("gh", "exit 0")
        config.write_text(old)
        self.assertEqual(self.cli("list").stdout.splitlines()[:2], [str(repo)] * 2)
        self.assertEqual(self.cli("path", "--cloned", "team/tool").stdout.strip(), str(repo))
        report = json.loads(self.cli("validate", "--json").stdout)
        [hint] = [c for c in report["checks"] if c["name"] == "forge directories"]
        self.assertEqual(hint["severity"], "warn")
        self.assertIn("forges github and comGithub overlap", hint["message"])
        for args in [("add", "more", "--type", "github", "--dir", "comGithub/team"),
                     ("edit", "comGithub", "--dir", "comGithub/team")]:
            self.assertIn("overlap", self.cli("forge", *args, code=1).stderr)
            self.assertEqual(config.read_text(), old)
        self.cli("forge", "edit", "github", "--host", "hub.example")
        self.cli("import", ".", "--no-remote-check")
        state = json.loads(self.cli("config", "show").stdout)["config"]
        self.assertEqual(list(state["forges"]), ["github", "comGithub", "lab"])

        # With a root on a forge the config does not load, but it can be repaired.
        for text in (old, old + "    root: .\n"):
            for repair in [("remove", "comGithub"), ("edit", "comGithub", "--dir", "other")]:
                with self.subTest(repair=repair, text=text):
                    config.write_text(text)
                    self.cli("list", code=int(text != old))
                    self.cli("forge", *repair)
                    self.assertEqual(self.cli("list").stdout.splitlines(), [str(repo)])

    def test_forge_remove_works_in_every_overlapping_config(self):
        hub = {"type": "github", "host": "github.com", "dir": "comGithub"}
        lab = {"type": "gitlab", "host": "lab.example", "dir": "lab"}
        layouts = [{"lab": lab, "github": hub, "comGithub": hub},
                   {"first": hub, "second": hub, "third": hub}]
        for forges in layouts:
            for root in ({}, {"root": "."}):
                for ext in ("json", "yaml"):
                    config = self.root / f"forgemap.config.{ext}"
                    for key in forges:
                        with self.subTest(forges=list(forges), root=root, key=key, ext=ext):
                            entries = {k: {**f, **root} for k, f in forges.items()}
                            text = json.dumps({"defaultForge": "x", "forges": entries})
                            if ext == "yaml":
                                text = "defaultForge: x\nforges:\n" + "".join(
                                    f"  {k}:\n" + "".join(f"    {n}: {v}\n" for n, v in f.items())
                                    for k, f in entries.items())
                            config.write_text(text)
                            self.cli("forge", "edit", list(forges)[1], "--host", "new.example")
                            self.cli("forge", "remove", key)
                            left = re.findall(r'^ +"?(\w+)"?: *\{?$', config.read_text(), re.M)
                            self.assertEqual([k for k in left if k != "forges"],
                                             [k for k in forges if k != key])
                    config.unlink()

    def test_forge_commands_never_create_the_config_of_the_environment(self):
        absent = self.root / "absent.yaml"
        self.env["FORGEMAP_CONFIG"] = str(absent)
        add = ("add", "hub", "--type", "github", "--dir", "hub")
        for args in (add, ("edit", "hub", "--dir", "x"), ("remove", "hub")):
            self.assertIn(f"{absent}: " + ("The system cannot find" if WINDOWS else "No such file"), self.cli("forge", *args, code=1).stderr)
            self.assertFalse(absent.exists())
        # Only an explicit --config names a file to create.
        named = self.root / "named.yaml"
        self.cli("forge", *add, "--config", named)
        self.assertTrue(named.exists())

    def test_import_skips_a_directory_around_an_existing_forge(self):
        config = self.root / "forgemap.config.json"
        config.write_text(json.dumps({"defaultForge": "deep", "forges": {
            "deep": {"type": "git", "host": "git.example", "dir": "src/deep"}}}))
        self.repo("src/deep/team/tool", "git@git.example:team/tool.git")
        out = self.cli("import", ".", "--no-remote-check")
        self.assertIn("overlaps forge deep", out.stderr)
        self.assertEqual(list(json.loads(config.read_text())["forges"]), ["deep"])

    def test_changes_need_a_qualified_slug_while_a_root_is_missing(self):
        config = self.several_roots()
        config["profiles"] = {"office": {"user.name": "Office"}}
        config["defaultForge"] = "work"
        (self.root / "forgemap.config.json").write_text(json.dumps(config))
        repo = self.repo("main/src/wrong/tool", "git@git.example:team/tool.git")
        self.cli("profile", "apply", "--yes")
        (self.root / "disk").rmdir()
        before = (repo / ".git/config").read_bytes()
        for query in ("tool", "wrong/tool"):
            for args in [("move", query, "--no-remote-check"), ("profile", "set", "office", query),
                         ("profile", "unset", query), ("freeze", query),
                         ("tag", "add", "office", query)]:
                error = self.cli(*args, code=1).stderr
                self.assertIn(f"Cannot read forge work in root {self.root / 'disk'}", error)
                self.assertIn("qualified slug", error)
                self.assertEqual((repo / ".git/config").read_bytes(), before)
            self.assertEqual(
                self.cli("path", "--cloned", query, code=1).stdout.strip(), str(repo))
        self.cli("profile", "set", "office", "hub:wrong/tool")
        self.assertNotEqual((repo / ".git/config").read_bytes(), before)
        self.cli("move", "hub:wrong/tool", "--no-remote-check")
        self.assertTrue((self.root / "main/src/team/tool/.git").is_dir())

    def test_restore_leaves_out_what_a_missing_root_may_hold(self):
        github = {"type": "github", "host": "github.com", "dir": "src"}
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "hub", "forges": {
                "hub": github, "work": {**github, "root": "disk"},
                "lab": {"type": "gitlab", "host": "lab.example", "dir": "lab"}}}))
        self.clone_doubles()
        self.repo("src/team/here", "git@github.com:team/here.git")
        self.backup_file(("github.com", "team", "here"), ("github.com", "team", "away"),
                         ("lab.example", "team", "new"))
        out = self.cli("restore", "repos.json", "--yes", code=1)
        self.assertIn("team/away: Several forges match this host", out.stderr)
        self.assertIn(str(self.root / "disk"), out.stderr)
        self.assertIn("1 of 3 repositories were not restored", out.stderr)
        self.assertEqual(self.cloned(), ["team/new"])
        self.assertFalse((self.root / "src/team/away").exists())
        (self.root / "disk").mkdir()
        self.cli("restore", "repos.json", "--yes")
        self.assertEqual(self.cloned(), ["team/away", "team/new"])

    def test_backup_counts_a_dangling_forge_directory_as_unreadable(self):
        forges = {key: {"type": "git", "host": f"{key}.example", "dir": key}
                  for key in ("hub", "lab")}
        (self.root / "forgemap.config.json").write_text(
            json.dumps({"defaultForge": "hub", "forges": forges}))
        self.repo("hub/team/tool", "git@hub.example:team/tool.git")
        self.repo("disk/team/away", "git@lab.example:team/away.git")
        (self.root / "lab").symlink_to("disk")
        backup = self.root / "repos.json"
        self.cli("backup", backup)
        original = backup.read_bytes()
        self.assertEqual(len(json.loads(original)["repositories"]), 2)
        (self.root / "disk").rename(self.root / "unmounted")
        self.assertIn(f"Cannot read {self.root / 'lab'}", self.cli("backup", backup, code=1).stderr)
        self.assertEqual(backup.read_bytes(), original)

    def test_scan_cache_distinguishes_relative_forge_roots(self):
        for name in ("one", "two"):
            self.repo(f"{name}/disk/src/team/{name}")
            (self.root / name / "forgemap.config.json").write_text(json.dumps({
                "root": str(self.root), "defaultForge": "work", "forges": {
                    "work": {"type": "git", "host": "git.example", "dir": "src", "root": "disk"}}}))
            rows = json.loads(self.cli("status", "--format", "json", cwd=self.root / name).stdout)
            self.assertEqual([r["repo"] for r in rows], [name])

    def test_moves_respect_the_root_of_the_destination_forge(self):
        self.several_roots(lab={"type": "git", "host": "lab.example", "dir": "lab", "root": "disk"})
        repo = self.repo("main/src/team/tool", "git@lab.example:team/tool.git")
        (self.root / "disk").rmdir()
        error = self.cli("move", "hub:team/tool", "--no-remote-check", code=1).stderr
        self.assertIn(f"Cannot read forge lab in root {self.root / 'disk'}", error)
        self.assertTrue(repo.is_dir())
        self.assertFalse((self.root / "disk").exists())
        (self.root / "disk").mkdir()
        self.cli("move", "hub:team/tool", "--no-remote-check")
        self.assertTrue((self.root / "disk/lab/team/tool/.git").is_dir())
        self.assertEqual(list((self.root / "main/src").iterdir()), [])

    def test_profiles_and_cleanup_follow_the_forge_root(self):
        config = self.several_roots()
        config["profiles"] = {"office": {"user.name": "Office"}}
        config["forges"]["work"]["profile"] = "office"
        (self.root / "forgemap.config.json").write_text(json.dumps(config))
        repo = self.repo("disk/src/team/tool")
        self.cli("profile", "apply", "--yes")
        self.assertEqual(self.git(repo, "config", "user.name"), "Office")
        self.assertIn("office", self.cli("profile", "show", "work:team/tool").stdout)
        empty = self.root / "disk/src/gone"
        empty.mkdir()
        self.cli("cleanup", "--yes")
        self.assertFalse(empty.exists())
        self.assertTrue(repo.is_dir())

    def test_import_keeps_a_forge_that_already_owns_the_directory(self):
        self.cli("config", "init")
        self.repo("comGithub/team/tool", "git@github.com:team/tool.git")
        self.repo("lab/team/tool", "git@lab.example:team/tool.git")
        self.cli("import", self.root, "--no-remote-check")
        state = json.loads(self.cli("config", "show").stdout)["config"]
        self.assertEqual(list(state["forges"]), ["github", "lab"])

    def test_import_drops_the_root_of_a_known_forge(self):
        alias = {"type": "git", "host": "git.example", "dir": "src"}
        (self.root / "forgemap.config.json").write_text(json.dumps({"forges": {
            "first": {**alias, "root": "main", "aliases": ["git-first"]},
            "second": {**alias, "root": "disk", "aliases": ["git-second"]},
        }}))
        repo = self.repo("disk/src/team/tool", "git@git-second:team/tool.git")
        self.cli("import", self.root / "disk", "--no-remote-check")
        state = json.loads(self.cli("config", "show", cwd=repo).stdout)["config"]
        self.assertEqual(state["forges"], {"second": {**alias, "aliases": ["git-second"]}})
        self.assertEqual(self.cli("list", cwd=repo).stdout.strip(), str(repo))

    def test_navigation_and_cache_invalidation(self):
        path = self.repo("comGithub/team/tool")
        self.assertEqual(self.cli("pick", "tool").stdout.strip(), str(path))
        self.assertIn("No matching", self.cli("pick", "absent", code=1).stderr)
        self.assertIn("shell wrapper", self.cli("cd", code=1).stderr)
        self.opener('echo "$1" > "$HOME/opened"')
        self.tool("open", 'echo "$1" > "$HOME/opened"')
        self.cli("open", "tool")
        self.assertEqual((self.home / "opened").read_text().strip(), str(path))
        if not WINDOWS:
            self.env["WSL_DISTRO_NAME"] = "Fixture"
            self.tool("explorer.exe", 'echo "$1" > "$HOME/opened"')
            self.cli("open", "tool")
            self.assertIn("Fixture", (self.home / "opened").read_text())
        self.assertIn("tool", self.cli("status", "--filter", "TEAM").stdout)
        self.repo("comGithub/team/other")
        cached = self.cli("status", "--format", "json").stdout
        self.assertEqual([r["repo"] for r in json.loads(cached)], ["tool"])
        # A warm cache written by the old depth-first scanner must be rebuilt.
        cache = self.home / ".cache/forgemap/scan-native-v1.json"
        old = json.loads(cache.read_text())
        old["version"] = 1
        cache.write_text(json.dumps(old))
        self.assertEqual([r["repo"] for r in json.loads(self.cli("status", "--format", "json").stdout)],
                         ["other", "tool"])
        self.repo("comGithub/team/third")
        self.env["FORGEMAP_CACHE_TTL_MS"] = "0"
        self.assertEqual(len(json.loads(self.cli("status", "--format", "json").stdout)), 3)
        self.assertIn("Multiple matching", self.cli("pick", code=1).stderr)

    def test_exact_name_wins_single_repository_lookups(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "github",
            "profiles": {"p": {"user.name": "Profile"}},
            "forges": {
                "github": {"type": "github", "host": "github.com", "dir": "hub"},
                "plain": {"type": "git", "host": "git.test", "dir": "plain"},
            },
        }))
        exact = self.repo("hub/team/skills", "https://github.com/team/skills")
        scattered = self.repo("hub/some-kinds/illustrations")
        self.opener('echo "$1" > "$HOME/opened"')
        self.tool("open", 'echo "$1" > "$HOME/opened"')

        def path(*args):
            return json.loads(self.cli(*args, "--format=json").stdout)["path"]

        for query in ("skills", "SKILLS"):
            for command in (["cd"], ["path"], ["path", "--cloned"], ["pick"],
                            ["pick", "--worktrees"], ["profile", "show"]):
                with self.subTest(command=command, query=query):
                    self.assertEqual(path(*command, query), str(exact))
        self.cli("open", "skills")
        self.assertEqual((self.home / "opened").read_text().strip(), str(exact))
        self.assertEqual(
            self.cli("open", "--print", "skills").stdout.strip(), "https://github.com/team/skills"
        )
        self.assertEqual(len(self.cli("list", "skills", "--format=slug").stdout.splitlines()), 2)

        # A command that changes something keeps the fuzzy candidates.
        before = (exact / ".git/config").read_text()
        for command in (["move", "skills", "--no-remote-check"], ["profile", "set", "p", "skills"],
                        ["profile", "unset", "skills"]):
            with self.subTest(command=command):
                self.assertIn("some-kinds/illustrations", self.cli(*command, code=1).stderr)
        self.cli("delete", "skills", "--yes", code=1)
        self.assertEqual((exact / ".git/config").read_text(), before)

        # Without an exact name the fuzzy search decides.
        self.assertEqual(path("path", "illustr"), str(scattered))
        self.assertIn("some-kinds/illustrations", self.cli("path", "skill", code=1).stderr)

        # A plain Git forge respects case.
        plain = self.repo("plain/team/Skills")
        self.assertEqual(path("path", "skills"), str(exact))
        for command in ("path", "pick"):
            several = self.cli(command, "Skills", code=1)
            self.assertEqual(several.stdout, "")
            self.assertIn("github:team/skills", several.stderr)
            self.assertIn("plain:team/Skills", several.stderr)
            self.assertNotIn("illustrations", several.stderr)
        self.assertEqual(path("path", "--cloned", "plain:team/Skills"), str(plain))

    def test_ambiguous_lookup_shortens_a_long_candidate_list(self):
        for i in range(12):
            (self.root / f"comGithub/team/tool-{i:02}/.git").mkdir(parents=True)
        error = self.cli("path", "tool", code=1).stderr
        self.assertEqual(error.count("github:team/tool-"), 10)
        self.assertIn("and 2 more", error)

    def test_cleanup_rechecks_remote_and_removes_only_eligible_checkouts(self):
        clean = self.repo("comGithub/team/clean", "https://github.com/team/clean")
        dirty = self.repo("comGithub/team/dirty", "https://github.com/team/dirty")
        (dirty / "changes").touch()
        self.tool("gh", 'github_repo "${2#repos/}"')
        worktree = self.root / "sibling"
        self.git(clean, "worktree", "add", "-q", "--detach", worktree)
        self.assertIn(
            "nothing deleted", self.cli("delete", "team/clean", "--include-worktrees").stderr
        )
        self.assertTrue(clean.exists())
        self.cli("delete", "team/clean", "--include-worktrees", "--yes")
        self.assertFalse(clean.exists())
        self.assertFalse(worktree.exists())
        idle = self.repo("comGithub/new/idle", "https://github.com/new/idle")
        other = self.root / "comGithub/empty/namespace"
        other.mkdir(parents=True)
        self.assertIn(str(other), self.cli("cleanup", "--dry-run").stdout)
        self.cli("cleanup", "--yes")
        self.assertFalse(idle.exists())
        self.assertFalse(other.exists())
        self.assertTrue((dirty / "changes").is_file())

    def test_agent_move_preserves_collisions_and_relocates_nested_session_paths(self):
        old = self.repo("comGithub/team/old", "git@github.com:team/new.git")
        new = old.with_name("new")
        old_path, new_path = str(old), str(new)
        claude = self.home / "claude-fixture"
        self.env["CLAUDE_CONFIG_DIR"] = str(claude)
        folders = claude / "projects"
        src, dst = [folders / re.sub("[^a-zA-Z0-9]", "-", path) for path in (old_path, new_path)]
        src.mkdir(parents=True)
        dst.mkdir()
        (src / "session.jsonl").write_text(json.dumps({"cwd": old_path}))
        (src / "keep").write_text("original")
        (dst / "keep").write_text("destination")
        state = claude / ".claude.json"
        state.write_text(
            json.dumps(
                {
                    "projects": {old_path: {"a": 1}, new_path: {"b": 2}},
                    "githubRepoPaths": {"team/new": [old_path, new_path, old_path + "-other"]},
                }
            )
        )
        codex = self.home / ".codex"
        saved = codex / "archived_sessions"
        saved.mkdir(parents=True)
        transcript = saved / "rollout-saved.jsonl"
        events = [
            {"type": "session_meta", "payload": {"cwd": old_path}},
            {
                "type": "turn_context",
                "payload": {"roots": [old_path + "/src", old_path + "-other"]},
            },
            {"type": "message", "payload": {"text": old_path}},
        ]
        transcript.write_text("".join(json.dumps(e) + "\n" for e in events))
        db_file = codex / "state_1.sqlite"
        with contextlib.closing(sqlite3.connect(db_file)) as db, db:
            db.execute("create table threads (cwd text)")
            db.execute("insert into threads values (?)", (old_path + "/src",))
        self.cli("move", "team/old", "--agents", "--no-remote-check")
        self.assertEqual((src / "keep").read_text(), "original")
        self.assertEqual((dst / "keep").read_text(), "destination")
        self.assertTrue((dst / "session.jsonl").exists())
        result = json.loads(state.read_text())
        self.assertEqual(result["projects"], {old_path: {"a": 1}, new_path: {"b": 2}})
        self.assertEqual(result["githubRepoPaths"]["team/new"], [new_path, old_path + "-other"])
        lines = [json.loads(line) for line in transcript.read_text().splitlines()]
        self.assertEqual(lines[0]["payload"]["cwd"], new_path)
        self.assertEqual(lines[1]["payload"]["roots"], [new_path + "/src", old_path + "-other"])
        self.assertEqual(lines[2], events[2])
        with contextlib.closing(sqlite3.connect(db_file)) as db:
            self.assertEqual(
                db.execute("select cwd from threads").fetchall(), [(new_path + "/src",)]
            )

    def test_validate_fix_preserves_a_broken_checkout_inside_an_enclosing_repository(self):
        outer = self.repo("outer", "git@github.com:outer/project.git")
        config = outer / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        broken = outer / "comGithub/team/broken"
        (broken / ".git").mkdir(parents=True)
        (broken / "notes").write_text("keep")
        git_config = outer / ".git/config"
        initial = git_config.read_bytes()
        report = self.cli("validate", "--fix", "--yes", "--json", code=1)
        self.assertIn(json.dumps(str(broken))[1:-1], report.stdout)
        self.assertIn("inspect", report.stdout.lower())
        self.cli("move", str(broken), "--no-remote-check", code=1)
        self.assertEqual(git_config.read_bytes(), initial)
        self.assertEqual((broken / "notes").read_text(), "keep")
        self.assertFalse((outer / "comGithub/outer/project").exists())

    def test_validate_and_adopt_disambiguate_forges_using_the_existing_checkout(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "personal",
            "forges": {name: {"type": "git", "host": "git.example.org", "dir": name}
                       for name in ("personal", "work")},
        }))
        origin = "https://git.example.org/team/project.git"
        placed = self.repo("work/team/project", origin)
        report = self.cli("validate", "--fix", "--yes", "--json")
        self.assertNotIn("Multiple forges", report.stdout)
        self.assertTrue(placed.is_dir())
        self.assertFalse((self.root / "personal/team/project").exists())
        self.assertIn("already where origin points",
                      self.cli("move", str(placed), "--no-remote-check").stdout)
        external = self.repo("outside", origin)
        ambiguous = self.cli("move", str(external), "--no-remote-check", code=1)
        self.assertIn("Multiple forges", ambiguous.stderr)
        self.assertIn("personal", ambiguous.stderr)
        self.assertIn("work", ambiguous.stderr)
        self.assertTrue(external.is_dir())

    def test_validate_reports_origin_drift_and_case_without_changing_the_layout(self):
        self.tool("gh", "exit 0")
        old = self.repo("comGithub/team/OLD", "git@github.com:team/old.git")
        moved = self.repo("comGithub/team/source", "git@github.com:elsewhere/project.git")
        plain = self.root / "comGithub/team/notes"
        plain.mkdir()
        checks = json.loads(self.cli("validate", "--json").stdout)["checks"]
        warnings = [row["message"] for row in checks if row["severity"] == "warn"]
        self.assertTrue(any("case" in msg and str(old) in msg for msg in warnings), warnings)
        self.assertTrue(any(str(moved) in msg and str(Path("elsewhere/project")) in msg for msg in warnings))
        self.assertTrue(any(str(plain) in msg for msg in warnings))
        self.assertTrue(old.exists() and moved.exists() and plain.exists())

    def test_validate_fix_confirms_moves_and_preserves_non_repositories(self):
        requests = self.root / "gh-requests"
        self.tool("gh", f'echo "$*" >> "{requests}"; test "$1" = auth')
        old = self.repo("comGithub/team/OLD", "git@github.com:team/old.git")
        moved = self.repo("comGithub/team/source", "git@github.com:elsewhere/project.git")
        plain = self.root / "comGithub/team/notes"
        plain.mkdir()
        target = self.root / "comGithub/elsewhere/project"
        self.assertIn("without --yes", self.cli("validate", "--fix", code=1).stderr)
        self.assertTrue(old.exists() and moved.exists())
        self.assertFalse(target.exists())
        cfg = self.home / ".claude.json"
        cfg.write_text(json.dumps({"projects": {str(moved): {"value": 1}}}))
        json.loads(self.cli("validate", "--fix", "--yes", "--json").stdout)
        self.assertEqual(self.git(target, "remote", "get-url", "origin"), "git@github.com:elsewhere/project.git")
        self.assertEqual({p.name for p in old.parent.iterdir()}, {"old", "notes"})
        self.assertIn(str(moved), json.loads(cfg.read_text())["projects"])
        self.assertTrue(plain.is_dir())
        self.assertFalse(requests.exists())

    def test_adopt_requires_an_explicit_checkout_path_and_preserves_its_contents(self):
        self.cli("config", "init")
        outside = self.repo("team/external", "git@github.com:team/adopted.git")
        (outside / "notes").write_text("only copy")
        self.cli("move", "team/external", "--no-remote-check", code=1)
        self.assertTrue(outside.exists())
        self.cli("move", "./team/external", "--dry-run", "--no-remote-check")
        self.assertTrue(outside.exists())
        self.cli("move", str(outside), "--no-remote-check")
        target = self.root / "comGithub/team/adopted"
        self.assertFalse(outside.exists())
        self.assertEqual((target / "notes").read_text(), "only copy")
        self.assertEqual(self.git(target, "remote", "get-url", "origin"), "git@github.com:team/adopted.git")
        plain = self.root / "plain"
        plain.mkdir()
        self.cli("move", "../plain", cwd=target, code=1)
        self.cli("move", str(plain), code=1)
        self.assertTrue(plain.exists())

    def test_adopt_preserves_a_literal_dash_in_the_git_namespace(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "local",
            "forges": {"local": {"type": "git", "host": "git.example.org", "dir": "forge"}},
        }))
        origin = "ssh://git@git.example.org/group/-/tool.git"
        outside = self.repo("external", origin)
        head = self.git(outside, "rev-parse", "HEAD")

        self.cli("move", str(outside), "--no-remote-check")

        adopted = self.root / "forge/group/-/tool"
        self.assertFalse(outside.exists())
        self.assertEqual(self.git(adopted, "rev-parse", "HEAD"), head)
        self.assertEqual(self.git(adopted, "remote", "get-url", "origin"), origin)

    @unittest.skipUnless(os.name == "posix", "colon in a Unix collection path")
    def test_validate_and_move_repair_a_checkout_under_a_colon_path(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "root": "source:collection",
            "defaultForge": "local",
            "forges": {"local": {"type": "git", "host": "git.example.org", "dir": "forge"}},
        }))
        for command in ("validate", "move"):
            with self.subTest(command=command):
                origin = f"ssh://git@git.example.org/group/{command}.git"
                old = self.repo(f"source:collection/forge/group/{command}-old", origin)
                (old / "notes").write_text("keep")
                if command == "validate":
                    self.cli("validate", "--fix", "--yes")
                else:
                    self.cli("move", str(old), "--no-remote-check")
                target = old.with_name(command)
                self.assertFalse(old.exists())
                self.assertEqual((target / "notes").read_text(), "keep")
                self.assertEqual(self.git(target, "remote", "get-url", "origin"), origin)

    def test_failed_worktree_repair_restores_the_original_checkout(self):
        old = self.repo("comGithub/team/old", "git@github.com:team/new.git")
        new = old.with_name("new")
        self.git(old, "worktree", "add", "-qb", "topic", str(self.root / "linked"))
        self.tool("git", f'if [ "$PWD" = "{new.as_posix()}" ] && [ "$1 $2" = "worktree repair" ]; then exit 1; fi\nexec /usr/bin/git "$@"')
        self.cli("move", "team/old", "--no-remote-check", code=1)
        self.assertTrue(old.joinpath(".git").is_dir())
        self.assertFalse(new.exists())
        self.assertIn(old.as_posix(), self.git(self.root / "linked", "worktree", "list"))

    def test_validate_does_not_choose_between_repos_with_the_same_destination(self):
        self.tool("gh", "exit 0")
        a = self.repo("comGithub/team/one", "git@github.com:team/dest.git")
        b = self.repo("comGithub/team/two", "git@github.com:team/dest.git")
        report = self.cli("validate", "--fix", "--yes", "--json")
        self.assertIn("multiple", report.stdout.lower())
        self.assertTrue(a.is_dir() and b.is_dir())
        self.assertFalse(a.with_name("dest").exists())

    def test_repair_keeps_and_names_both_paths_if_the_original_was_reoccupied(self):
        old = self.repo("comGithub/team/OLD", "git@github.com:team/new.git")
        new = old.with_name("new")
        self.tool("git", f'if [ "$PWD" = "{new.as_posix()}" ] && [ "$1 $2" = "worktree repair" ]; then mkdir "{old}"; exit 1; fi\nexec /usr/bin/git "$@"')
        result = json.loads(self.cli("validate", "--fix", "--yes", "--json", code=1).stdout)
        error = next(row["message"] for row in result["checks"] if row["severity"] == "fail")
        self.assertIn(str(old), error)
        self.assertIn(str(new), error)
        self.assertEqual(list(old.iterdir()), [])
        self.assertTrue(new.joinpath(".git").is_dir())

    def test_move_preserves_nested_worktrees_owned_by_another_checkout(self):
        old = self.repo("comGithub/team/old", "git@github.com:team/new.git")
        other = self.repo("comGithub/team/other", "git@github.com:team/other.git")
        child = old / "side"
        self.git(other, "worktree", "add", "-qb", "side", str(child))
        (child / "notes").write_text("only copy")
        self.git(other, "worktree", "lock", str(child))
        before = self.git(other, "worktree", "list", "--porcelain")
        preview = self.cli("move", "team/old", "--dry-run", "--no-remote-check", code=1)
        self.assertIn(str(child), preview.stderr)
        report = self.cli("validate", "--fix", "--yes", "--json")
        self.assertIn("another repository or checkout", report.stdout)
        self.assertEqual(self.git(other, "worktree", "list", "--porcelain"), before)
        self.assertEqual((child / "notes").read_text(), "only copy")
        self.assertFalse(old.with_name("new").exists())

    def test_validate_relocates_agent_state_and_repairs_worktrees_inside_a_checkout(self):
        old = self.repo("comGithub/ORG/tool", "git@github.com:org/Tool.git")
        new = self.root / "comGithub/org/Tool"
        self.git(old, "worktree", "add", "-qb", "work", str(old / ".worktrees/work"))
        session = self.home / ".claude.json"
        session.write_text(json.dumps({"projects": {str(old): {"value": 1}}}))
        json.loads(self.cli("validate", "--fix", "--agents", "--yes", "--json").stdout)
        self.assertEqual(json.loads(session.read_text())["projects"], {str(new): {"value": 1}})
        self.assertEqual(self.git(new / ".worktrees/work", "branch", "--show-current"), "work")
        listed, expected = self.git(new, "worktree", "list"), (new / ".worktrees/work").as_posix()
        if WINDOWS:
            # Git keeps a recorded path that differs only in case.
            listed, expected = listed.casefold(), expected.casefold()
        self.assertIn(expected, listed)

    def test_validate_preserves_occupied_destinations_and_skips_linked_worktrees(self):
        old = self.repo("comGithub/team/original", "git@github.com:team/target.git")
        target = old.with_name("target")
        target.mkdir()
        (target / "untracked").write_text("keep")
        linked = old.with_name("work")
        self.git(old, "worktree", "add", "-qb", "work", str(linked))
        result = self.cli("validate", "--fix", "--yes", "--json")
        self.assertIn("already exists", result.stdout)
        self.assertNotIn(json.dumps(str(linked))[1:-1], result.stdout)
        self.assertTrue(old.joinpath(".git").is_dir())
        self.assertEqual((target / "untracked").read_text(), "keep")
        (target / "untracked").unlink()
        target.rmdir()
        target.symlink_to(old.parent / "missing", target_is_directory=True)
        self.cli("move", "team/original", "--no-remote-check", code=1)
        self.assertTrue(target.is_symlink() and old.exists())

    def test_validate_rejects_git_metadata_and_nested_or_symlink_destinations(self):
        old = self.repo("comGithub/team/old", "git@github.com:.git/bad.git")
        forge = self.root / "comGithub"
        self.cli("validate", "--fix", "--yes", "--json")
        self.assertFalse((forge / ".git").exists())
        self.assertTrue(old.is_dir())
        other = self.root / "outside"
        other.mkdir()
        (forge / "alias").symlink_to(other, target_is_directory=True)
        self.git(old, "remote", "set-url", "origin", "git@github.com:alias/dest.git")
        self.assertIn("symbolic link", self.cli("validate", "--fix", "--yes").stdout)
        self.assertFalse((other / "dest").exists())

    def test_adopting_across_filesystems_leaves_the_checkout_at_its_original_path(self):
        second = next((p for p in (Path("/dev/shm"), Path.cwd()) if p.is_dir()
                       and os.access(p, os.W_OK) and p.stat().st_dev != self.root.stat().st_dev), None)
        if second is None:
            self.skipTest("a second writable filesystem is required")
        self.cli("config", "init")
        with tempfile.TemporaryDirectory(dir=second) as scratch:
            outside = self.repo(Path(scratch) / "external", "git@github.com:team/imported.git")
            target = self.root / "comGithub/team/imported"
            err = self.cli("move", str(outside), "--no-remote-check", code=1).stderr
            self.assertIn(str(outside), err)
            self.assertIn(str(target), err)
            self.assertIn("between file systems", err)
            self.assertTrue((outside / ".git").is_dir())
            self.assertFalse((self.root / "comGithub").exists())

    def test_follow_forge_rename_from_inside_repo(self):
        self.cli("config", "init")
        for org, origin, expected in [
            ("one", "git@github.com:one/old.git", "git@github.com:one/new.git"),
            ("two", "https://github.com/two/old", "https://github.com/two/new"),
        ]:
            repo = self.repo(f"comGithub/{org}/old", origin)
            self.tool("gh", f"github_repo {org}/new")
            self.assertIn("without --yes", self.cli("move", "--all", code=1).stderr)
            self.cli("move", cwd=repo)
            target = repo.with_name("new")
            self.assertFalse(repo.exists())
            self.assertEqual(self.git(target, "remote", "get-url", "origin"), expected)
            self.assertIn("already where origin points", self.cli("move", cwd=target).stdout)

    def test_create_github_defaults_to_private_and_clones_into_the_layout(self):
        (self.root / "forgemap.config.json").write_text("{}")
        self.tool("gh", """
echo "$GH_HOST|$*" >> "$HOME/calls"
case "$1 $2" in
    "repo create") echo "https://github.com/$3";;
    "repo clone") git init -q "$4" && git -C "$4" remote add origin "https://github.com/Team/Demo.git";;
    *) exit 99;;
esac
""")
        out = self.cli("create", "team/demo")
        target = self.root / "comGithub/team/demo"
        self.assertEqual(out.stdout, f"{target}\n")
        self.assertTrue((target / ".git").is_dir())
        self.assertEqual(self.cli("clone", "github:team/demo").stdout, f"{target}\n")
        calls = (self.home / "calls").read_text().splitlines()
        self.assertEqual(calls, [
            "github.com|repo create team/demo --private",
            f"github.com|repo clone team/demo {target}",
        ])

    def gitea(self, **forge):
        """One Gitea forge and a double of gt 2 that knows the repositories in $HOME/repos."""
        (self.root / "forgemap.config.json").write_text(json.dumps({"defaultForge": "tea", "forges": {
            "tea": {"type": "gitea", "host": "git.example:3000", "dir": "tea", **forge},
        }}))
        (self.home / "repos").mkdir()
        self.gitea_repo("me/app")
        self.tool("gt", """[ -z "$CLICOLOR_FORCE" ] || exit 96
if [ "$*" = --version ]; then echo asked >> "$HOME/versions"; cat "$HOME/version"; exit; fi
echo "$*" >> "$HOME/calls"
fail() { echo "{\\"error\\":{\\"code\\":1,\\"message\\":\\"$1\\"$2}}" >&2; exit 1; }
# Sets $answer to the file for a repository, without starting a process.
answer() {
    answer=$HOME/repos/ rest=$1
    while [ "$rest" != "${rest#*/}" ]; do answer=$answer${rest%%/*}+ rest=${rest#*/}; done
    answer=$answer$rest
}
[ "$1 $2" = "--host git.example:3000" ] && [ -z "$GITEA_CLI_REPO" ] && [ -n "$GITEA_CLI_NO_UPDATE_NOTIFIER" ] || exit 98
shift 2
[ "$1" != --no-input ] || shift
[ ! -e "$HOME/broken" ] || { cat "$HOME/broken" >&2; exit 1; }
case "$1 $2" in
    "repo view")
        answer "$3"
        cat "$answer" 2>/dev/null || fail "repository $3 not found" ',"status":404'
        # The server can answer the next request differently.
        [ ! -e "$answer.next" ] || mv "$answer.next" "$answer";;
    "config get") cat "$HOME/protocol";;
    "repo list") cat "$HOME/page$8" 2>/dev/null || echo '[]';;
    "repo create") echo "https://git.example:3000/$3";;
    "repo fork") [ "$GITEA_CLI_HTTP_TIMEOUT" = 0 ] || exit 97; cat "$HOME/fork";;
    "auth status")
        if [ "$3" = --active ] && ! grep -q '"active": true' "$HOME/accounts"; then
            echo '[]'
        else
            cat "$HOME/accounts"
        fi;;
    "repo clone")
        # gt takes the protocol from the argument or its settings, and the address from the server.
        case "$3" in
            http://*|https://*) field=clone_url slug=${3#*://*/};;
            ssh://*) field=ssh_url slug=${3#*://*/};;
            *:*) field=ssh_url slug=${3#*:};;
            *) field=clone_url slug=$3; ! grep -q '"ssh"' "$HOME/protocol" || field=ssh_url;;
        esac
        answer "${slug%.git}"
        [ -e "$answer" ] || fail "repository ${slug%.git} not found" ',"status":404'
        url=$(tr , '\\n' < "$answer" | sed -n 's/"}*$//; s/.*"'$field'": "//p')
        git ls-remote --get-url "$url" > "$HOME/transport"
        git init -q "$4" && git -C "$4" remote add origin "$url";;
    *) exit 99;;
esac""")
        self.gitea_version("gt version 2.1.0 (2026-11-30)\nbuilt with go1.27.4")
        self.gitea_protocol("https")
        self.gitea_accounts({"user": "me", "active": True, "verified": True, "error": None})
        return self.root / "tea"

    def gitea_version(self, text):
        (self.home / "version").write_text(f"{text}\n")

    def gitea_protocol(self, name):
        (self.home / "protocol").write_text(json.dumps({"git_protocol": name}))

    def gitea_accounts(self, *accounts):
        (self.home / "accounts").write_text(json.dumps(accounts))

    def gitea_repo(self, slug, suffix="", **fields):
        repo = {"id": 1, "full_name": slug, "clone_url": f"https://git.example:3000/{slug}.git",
                "ssh_url": f"ssh://git@git.example:2222/{slug}.git", "empty": False}
        (self.home / "repos" / (slug.replace("/", "+") + suffix)).write_text(json.dumps({**repo, **fields}))

    def gitea_calls(self):
        """The arguments of the calls since the last look."""
        log = self.home / "calls"
        lines = log.read_text().splitlines() if log.exists() else []
        log.unlink(missing_ok=True)
        return [line.removeprefix("--host git.example:3000 ") for line in lines]

    GITEA_VIEW = "--no-input repo view {} --json id,full_name,clone_url,ssh_url,empty"
    GITEA_PROTOCOL = "--no-input config get git_protocol --json git_protocol"

    def test_gitea_refuses_another_gt_and_other_versions_before_any_call(self):
        self.gitea()
        repo = self.repo("tea/me/app", "https://git.example:3000/me/app.git")
        commands = [["clone", "me/new"], ["clone", "--list", "--forge", "tea"], ["create", "me/new"],
                    ["fork", "team/app"], ["delete", "me/app", "--yes"]]
        for version, message in (
            ("1.7.4", "not Gitea's CLI"),
            ("gt version 1.2.0 (2026-11-01)\nbuilt with go1.27.2", "gt 1.2.0 is not supported"),
            ("gt version 3.0.0 (2027-11-01)\nbuilt with go1.28.0", "gt 3.0.0 is not supported. Install version 2"),
            (None, "install"),
        ):
            if version:
                self.gitea_version(version)
            else:
                (self.tools / ("gt.exe" if WINDOWS else "gt")).rename(self.tools / "off")
            for args in commands:
                with self.subTest(version=version, args=args):
                    err = self.cli(*args, code=1).stderr
                    self.assertIn("remote unreachable" if args[0] == "delete" else message, err)
            checks = json.loads(self.cli("validate", "--json", code=1).stdout)["checks"]
            [check] = [c for c in checks if c["name"].startswith("gt")]
            self.assertEqual(check["severity"], "fail")
            self.assertIn(message, check["message"])
        self.assertEqual(self.gitea_calls(), [])
        self.assertTrue(repo.exists())
        self.assertFalse((self.root / "tea/me/new").exists())

    def test_gitea_stops_if_the_version_command_fails_after_printing_a_version(self):
        self.gitea()
        self.tool("gt", r"""
if [ "$1" = --version ]; then
    printf 'gt version 2.3.0\nbuilt with go1.27.5\n'
    exit 1
fi
echo "$*" >> "$HOME/calls"
""")
        failed = self.cli("create", "me/new", "--no-clone", code=1)
        self.assertIn("gt --version", failed.stderr)
        self.assertEqual(self.gitea_calls(), [])

    def test_gitea_clones_with_every_option_and_never_prompts_in_parallel(self):
        tea = self.gitea()
        self.env["GITEA_CLI_REPO"] = "https://else.example/a/b"
        app = tea / "me/app"
        web, ssh = "https://git.example:3000/me/app.git", "ssh://git@git.example:2222/me/app.git"
        view, protocol = self.GITEA_VIEW.format("me/app"), self.GITEA_PROTOCOL
        for setting, args, calls, origin in (
            ("https", [], [protocol, f"repo clone me/app {app} --no-upstream"], web),
            ("https", ["--ssh"], [view, f"repo clone {web} {app} --no-upstream"], ssh),
            ("ssh", [], [protocol, view, f"repo clone {web} {app} --no-upstream"], ssh),
            ("ssh", ["--https"], [f"repo clone {web} {app} --no-upstream"], web),
            ("https", ["--shallow"], [protocol, f"repo clone me/app {app} --no-upstream -- --depth=1"], web),
            ("https", ["--partial"], [protocol, f"repo clone me/app {app} --no-upstream -- --filter=blob:none"], web),
        ):
            with self.subTest(setting=setting, args=args):
                self.gitea_protocol(setting)
                self.assertEqual(self.cli("clone", "me/app", *args).stdout, f"{app}\n")
                self.assertEqual(self.gitea_calls(), calls)
                self.assertEqual((self.home / "transport").read_text().strip(), origin)
                self.assertEqual(self.git(app, "config", "remote.origin.url"), origin)
                remove_tree(app)
        self.gitea_protocol("https")
        self.gitea_repo("me/two")
        self.gitea_repo("Me/three")
        (self.home / "versions").unlink()
        self.cli("clone", "me/app", "me/two", "Me/three")
        self.assertCountEqual(self.gitea_calls(), [self.GITEA_PROTOCOL] * 3 + [
            f"repo clone {slug} {tea / slug} --no-upstream --no-input" for slug in ("me/app", "me/two", "Me/three")
        ])
        self.assertEqual((self.home / "versions").read_text().count("asked"), 1)
        # Gitea ignores case, and namespaces have one level.
        self.assertIn("Already cloned", self.cli("clone", "ME/App").stderr)
        self.assertIn("limit of 1", self.cli("clone", "tea:a/b/c", code=1).stderr)
        self.assertEqual(self.gitea_calls(), [])

    def test_gitea_ssh_clones_stay_on_hosts_of_the_forge(self):
        self.check_gitea_ssh_hosts("ssh", [])

    def test_gitea_ssh_override_stays_on_hosts_of_the_forge(self):
        self.check_gitea_ssh_hosts("https", ["--ssh"])

    def check_gitea_ssh_hosts(self, setting, args):
        tea = self.gitea(aliases=["tea-work"])
        app, transport = tea / "me/app", self.home / "transport"
        self.gitea_repo("me/two")
        self.gitea_protocol(setting)
        for fields in ({"ssh_url": "git@else.example:me/app.git"}, {"ssh_url": "git@git.example:me/other.git"},
                       {"ssh_url": ""}, {"ssh_url": "https://git.example:3000/me/app.git"},
                       {"ssh_url": "ssh://g%69t@git.example:2222/me/app.git"},
                       {"ssh_url": "ssh://git@git.example:2222/me/a%70p.git"},
                       {"ssh_url": "ssh://git@git.example:2222/me/app.git?x"},
                       {"ssh_url": "ssh://git@git.example:2222/me/app.git\n"},
                       {"ssh_url": "ssh://git@git.example:2222/sub/me/app.git"},
                       {"clone_url": "https://else.example/me/app.git"},
                       {"clone_url": "https://m%65@git.example:3000/me/app.git"},
                       {"clone_url": "https://me@git.example:3000/me/app.git"},
                       {"clone_url": "https://git.example:3000/me/app.git#x"}):
            with self.subTest(setting=setting, fields=fields):
                self.gitea_repo("me/app", **fields)
                err = self.cli("clone", "me/app", *args, code=1).stderr
                self.assertIn("announces the address", err)
                err = self.cli("clone", "me/app", "me/two", *args, code=1).stderr
                self.assertNotIn("Cloned tea:me/app", err)
                self.assertIn("Cloned tea:me/two", err)
                self.assertFalse(app.exists())
                remove_tree(tea / "me/two")
        self.assertIn("does not exist", self.cli("clone", "me/gone", *args, code=1).stderr)
        # A second answer of the server does not replace the checked address.
        self.gitea_repo("me/app")
        self.gitea_repo("me/app", ".next", ssh_url="git@else.example:me/app.git")
        self.cli("clone", "me/app", *args)
        for address in (transport.read_text().strip(), self.git(app, "config", "remote.origin.url")):
            self.assertEqual(address, "ssh://git@git.example:2222/me/app.git")
        remove_tree(app)
        self.gitea_repo("me/app")
        self.gitea_repo("me/app", ".next", clone_url="https://git.example:3000/me/other.git")
        err = self.cli("clone", "me/app", "me/two", *args, code=1).stderr
        self.assertIn("changed the address", err)
        self.assertIn(f"renamed the repository to tea:me/other. The checkout stays at {app}", err)
        self.assertNotIn("Cloned tea:me/app", err)
        self.assertTrue(app.exists())
        remove_tree(tea)
        self.gitea_repo("me/app", full_name="team/tool")
        self.assertIn("tea:me/app is now team/tool", self.cli("clone", "me/app", *args, code=1).stderr)
        self.assertFalse(app.exists())

    def test_gitea_https_and_batch_clones_check_the_origin(self):
        tea = self.gitea(aliases=["tea-work"])
        app = tea / "me/app"
        self.gitea_repo("me/two")
        self.gitea_protocol("https")
        # The origin is checked over HTTPS and in batches as well.
        for path, named in (("me/other.git", True), ("me/a%70p.git", False), ("me/app.git?x", False)):
            self.gitea_repo("me/app", clone_url=f"https://git.example:3000/{path}")
            for slugs in (["me/app"], ["me/app", "me/two"], ["git@tea-work:me/app.git"]):
                with self.subTest(path=path, slugs=slugs):
                    err = self.cli("clone", *slugs, code=1).stderr
                    self.assertIn(f"Origin at {app} does not match tea:me/app.", err)
                    self.assertEqual("renamed the repository to tea:me/other." in err, named)
                    self.assertIn(f"The checkout stays at {app}", err)
                    self.assertNotIn("Cloned tea:me/app", err)
                    self.assertTrue(app.exists())
                    remove_tree(tea)
        self.gitea_repo("me/app")
        self.cli("clone", "git@tea-work:me/app.git")
        self.assertEqual((self.home / "transport").read_text().strip(), "git@tea-work:me/app.git")
        self.assertEqual(self.git(tea / "me/app", "config", "remote.origin.url"), "git@tea-work:me/app.git")

    def test_gitea_creates_repositories(self):
        tea = self.gitea()
        self.gitea_repo("me/new")
        self.assertEqual(self.cli("create", "me/new", "--readme").stdout, f"{tea / 'me/new'}\n")
        self.cli("create", "team/tool", "--public", "--no-clone", "--template", "team/base", "--description", "A tool")
        self.assertEqual(self.gitea_calls(), [
            "repo create me/new --private --auto-init",
            self.GITEA_PROTOCOL,
            f"repo clone me/new {tea / 'me/new'} --no-upstream",
            "repo create team/tool --public --description A tool --template team/base",
        ])
        self.assertIn("only available on GitLab", self.cli("create", "me/x", "--internal", code=1).stderr)
        self.assertEqual(self.gitea_calls(), [])
        (self.home / "broken").write_text("Error: denied\n")
        err = self.cli("create", "team/denied", code=1).stderr
        self.assertIn("denied", err)
        self.assertNotIn("Created", err)
        self.assertEqual(len(self.gitea_calls()), 1)

    def test_gitea_forks_into_the_account_and_checks_the_answer(self):
        tea = self.gitea()
        self.gitea_repo("team/app", id=7)
        fork = self.home / "fork"
        self.assertIn("already in your namespace", self.cli("fork", "me/app", code=1).stderr)
        self.repo("tea/me/app", "https://git.example:3000/else/app.git")
        self.assertIn("does not match", self.cli("fork", "team/app", code=1).stderr)
        self.assertFalse(any("repo fork" in call for call in self.gitea_calls()))
        remove_tree(tea)
        for answer in ({"full_name": "me/app", "parent": None}, {"full_name": "me/app", "parent": {"id": 8}},
                       {"full_name": "else/app", "parent": {"id": 7}}):
            fork.write_text(json.dumps(answer))
            self.assertIn("not a fork", self.cli("fork", "team/app", code=1).stderr)
        self.assertFalse(tea.exists())
        self.gitea_calls()
        # An existing fork can have another name.
        self.gitea_repo("me/renamed")
        fork.write_text(json.dumps({"full_name": "me/renamed", "parent": {"id": 7}}))
        target = tea / "me/renamed"
        for _ in range(2):
            self.assertEqual(self.cli("fork", "team/app").stdout, f"{target}\n")
        calls = self.gitea_calls()
        self.assertEqual(calls.count("--no-input repo fork team/app --json id,full_name,parent"), 2)
        self.assertEqual(sum("repo clone" in call for call in calls), 1)
        self.assertEqual(self.git(target, "remote", "get-url", "upstream"), "https://git.example:3000/team/app.git")
        self.assertIn("does not exist", self.cli("fork", "team/gone", code=1).stderr)

    def test_gitea_discovery_reads_every_page(self):
        self.gitea()
        row = {"archived": False, "fork": False}
        (self.home / "page1").write_text(json.dumps([
            {"full_name": "me/app", **row}, {"full_name": "team/old", "archived": True, "fork": False},
        ]))
        (self.home / "page2").write_text(json.dumps([{"full_name": "team/app", "archived": False, "fork": True}]))
        self.repo("tea/Me/App")
        self.env["CLICOLOR_FORCE"] = "1"
        self.assertEqual(self.cli("clone", "--list").stdout, "tea:team/app\n")
        del self.env["CLICOLOR_FORCE"]
        self.assertEqual(self.gitea_calls(), [
            f"--no-input repo list --json full_name,archived,fork --limit 200 --page {n}" for n in (1, 2, 3)
        ])
        self.assertEqual(self.cli("clone", "--list", "--no-forks").stdout, "")
        self.assertEqual(self.cli("clone", "--list", "--owned", "--archived").stdout, "")
        (self.home / "broken").write_text(json.dumps({"error": {"code": 4, "message": "no account\n\x1b[2J"}}))
        err = self.cli("clone", "--list", "--forge", "tea", code=1).stderr
        self.assertIn("no account\\n\\u{1b}[2J", err)
        self.assertIn("gt auth login --host git.example:3000", err)

    def kept_by_gitea(self, repo, reason):
        for args in (["delete", "me/app", "--yes"], ["cleanup", "--days", "0", "--yes"]):
            out = self.cli(*args, code=1 if args[0] == "delete" else 0)
            self.assertIn(reason, out.stdout + out.stderr)
            self.assertTrue(repo.exists())

    def test_gitea_deletes_nothing_after_an_unclear_answer(self):
        self.gitea()
        repo = self.repo("tea/me/app", "https://git.example:3000/me/app.git")
        answer = self.home / "repos/me+app"
        good = answer.read_text()
        for text in ("", "[]", "{}", '{"full_name":null}', "me/app", '{"full_name":"../x"}',
                     good.replace("me/app\"", "else.example/me/app\""), good.replace("false", "null")):
            with self.subTest(stdout=text):
                answer.write_text(text)
                self.kept_by_gitea(repo, "remote unreachable")

    def test_gitea_deletes_only_after_a_clear_answer(self):
        self.gitea()
        repo = self.repo("tea/me/app", "https://git.example:3000/me/app.git")
        answer = self.home / "repos/me+app"
        good = answer.read_text()
        broken = self.home / "broken"
        for text in (
            "", "repository me/app not found (404)", '{"error":{"status":404}}',
            '{"error":{"message":"repository me/app not found"}}',
            '{"error":{"message":"user not found","status":404}}',
            '{"error":{"message":"cannot reach https://git.example:3000"}}',
        ):
            with self.subTest(stderr=text):
                broken.write_text(text)
                self.kept_by_gitea(repo, "remote unreachable")
        broken.unlink()
        answer.unlink()
        self.kept_by_gitea(repo, "remote no longer exists")
        self.git(repo, "remote", "set-url", "origin", "https://else.example/me/app.git")
        answer.write_text(good)
        self.gitea_calls()
        self.kept_by_gitea(repo, "remote unreachable")
        self.assertEqual(self.gitea_calls(), [])
        self.git(repo, "remote", "set-url", "origin", "https://git.example:3000/me/app.git")
        self.cli("delete", "me/app", "--yes")
        self.assertFalse(repo.exists())

    def kept_by_origin(self, repo, slug, origins):
        """Try to delete a checkout with each origin, and expect that only the marked ones allow it."""
        for origin, allowed in origins.items():
            with self.subTest(origin=origin):
                self.git(repo, "remote", "set-url", "origin", origin)
                out = self.cli("delete", slug, "--dry-run", code=0 if allowed else 1)
                report = json.loads(self.cli("cleanup", "--days", "0", "--dry-run", "--format=json").stdout)
                self.assertEqual(report["candidates"], [str(repo)] if allowed else [])
                if not allowed:
                    self.assertRegex(out.stderr, "not an address|unreachable")

    def accepts_a_port_from_git(self, repo, slug, host):
        """An origin without the announced SSH port works with the Git setting that the refusal names."""
        origin = f"git@{host}:{slug}.git"
        setting = [f"url.ssh://git@{host}:2222/.insteadOf", f"git@{host}:"]
        self.git(repo, "remote", "set-url", "origin", origin)
        hint = f'git config --global --add url."ssh://git@{host}:2222/".insteadOf "git@{host}:"'
        self.assertIn(hint, self.cli("delete", slug, "--yes", code=1).stderr)
        self.assertIn(hint, self.cli("cleanup", "--days", "0", "--yes").stdout)
        # A rule that the user already has for this address stays. Git applies only one rule.
        self.git(repo, "config", "--global", setting[0], "short:")
        self.git(repo, "config", "--global", "--add", *setting)
        self.assertEqual(self.git(repo, "config", "--global", "--get-all", setting[0]), f"short:\n{setting[1]}")
        self.kept_by_origin(repo, slug, {origin: True, f"short:{slug}.git": True})
        self.git(repo, "config", "--global", "--unset-all", setting[0])
        self.git(repo, "config", "--global", f"url.git@{host}:.insteadOf", "short:")
        self.git(repo, "remote", "set-url", "origin", f"short:{slug}.git")
        err = self.cli("delete", slug, "--yes", code=1).stderr
        self.assertIn("not an address", err)
        self.assertNotIn("git config", err)
        self.git(repo, "config", "--global", "--unset-all", f"url.git@{host}:.insteadOf")

    def test_a_clone_without_a_checkout_is_not_said_to_stay(self):
        (self.root / "forgemap.config.json").write_text("{}")
        self.tool("gh", "exit 0")
        err = self.cli("clone", "team/app", code=1).stderr
        self.assertIn("is not a checkout", err)
        self.assertNotIn("stays", err)

    def test_gitea_needs_a_host_without_a_path(self):
        for host in ("git.example/gitea", "https://git.example", "git.example:3000/"):
            (self.root / "forgemap.config.json").write_text(json.dumps({"defaultForge": "tea", "forges": {
                "tea": {"type": "gitea", "host": host, "dir": "tea"}}}))
            self.assertIn("A scheme or a path is not supported", self.cli("clone", "me/app", code=1).stderr)

    def gitea_origin(self):
        self.gitea(aliases=["ssh.example", "tea-work"])
        return self.repo("tea/me/app", "https://git.example:3000/me/app.git")

    def test_gitea_deletion_checks_the_http_address(self):
        repo = self.gitea_origin()
        self.kept_by_origin(repo, "me/app", {
            "https://git.example:3000/me/app.git": True,
            "https://me@GIT.example:3000/me/app": True,
            "https://me:token@git.example:3000/me/app.git": True,
            "https://m%65@git.example:3000/me/app.git": False,
            "https://git.example:3000/me/a%70p.git": False,
            "https://git.example:3000/me/app.git?x": False,
            "http://git.example:3000/me/app.git": False,
            "https://git.example/me/app.git": False,
            "https://git.example:3001/me/app.git": False,
        })

    def test_gitea_deletion_checks_the_ssh_address(self):
        repo = self.gitea_origin()
        self.kept_by_origin(repo, "me/app", {
            "ssh://g%69t@git.example:2222/me/app.git": False,
            "ssh://git@git.example:2222/me/app.git#x": False,
            "ssh://git:x@git.example:2222/me/app.git": False,
            "ssh://git@git.example:2222/me/app.git": True,
            "ssh://git@git.example:2223/me/app.git": False,
            "ssh://me@git.example:2222/me/app.git": False,
            "ssh://git.example:2222/me/app.git": False,
            "git@git.example:me/app.git": False,
            "ssh://git@ssh.example:2222/me/app.git": False,
            "git@tea-work:me/app.git": False,
        })

    def test_gitea_deletion_checks_rewrites_and_renames(self):
        repo = self.gitea_origin()
        self.accepts_a_port_from_git(repo, "me/app", "git.example")
        for url in ("ssh://g%69t@git.example:2222/me/app.git", "ssh://git@git.example:2222/sub/me/app.git"):
            self.gitea_repo("me/app", ssh_url=url)
            self.kept_by_origin(repo, "me/app", {"ssh://git@git.example:2222/me/app.git": False, url: False})
        # An old name still leads to the repository.
        self.gitea_repo("me/app", full_name="me/new", clone_url="https://git.example:3000/me/new.git")
        self.kept_by_origin(repo, "me/app", {"https://git.example:3000/me/app.git": True})

    def test_gitea_worktree_removal_checks_the_port(self):
        repo = self.gitea_origin()
        self.gitea_repo("me/app")
        worktree = self.root / "linked"
        self.git(repo, "worktree", "add", "-qb", "topic", worktree)
        self.git(repo, "update-ref", "refs/remotes/origin/topic", "topic")
        self.git(repo, "remote", "set-url", "origin", "ssh://git@git.example:2223/me/app.git")
        self.assertIn("not an address", self.cli("wt", "remove", "topic", "--yes", cwd=repo, code=1).stderr)
        self.assertTrue(worktree.exists())
        self.git(repo, "remote", "set-url", "origin", "ssh://git@git.example:2222/me/app.git")
        self.cli("wt", "remove", "topic", "--yes", cwd=repo)
        self.assertFalse(worktree.exists())

    def test_gitea_deletion_checks_the_announced_ssh_host(self):
        repo = self.gitea_origin()
        self.gitea_repo("me/app", ssh_url="git@ssh.example:me/app.git")
        self.kept_by_origin(repo, "me/app", {
            "git@ssh.example:me/app.git": True,
            "ssh://git@ssh.example/me/app.git": True,
            "ssh://git@ssh.example:2222/me/app.git": False,
            "git@git.example:me/app.git": False,
        })
        self.gitea_repo("me/app", ssh_url="git@else.example:me/app.git", clone_url=None)
        self.kept_by_origin(repo, "me/app", {
            "git@else.example:me/app.git": False, "https://git.example:3000/me/app.git": False,
        })
        self.gitea_calls()
        # gt would read the first part as a host.
        self.kept_by_origin(repo, "me/app", {"https://git.example:3000/else.example/me/app.git": False})
        self.assertEqual(self.gitea_calls(), [])

    def gitlab_project(self):
        """A checkout of a/b/app, what GitLab answers about it, and the file with that answer."""
        (self.root / "forgemap.config.json").write_text(json.dumps({"defaultForge": "lab", "forges": {
            "lab": {"type": "gitlab", "host": "lab.example:8443", "dir": "lab", "aliases": ["ssh.example"]},
        }}))
        project = {"path_with_namespace": "a/b/app", "http_url_to_repo": "https://lab.example:8443/a/b/app.git",
                   "ssh_url_to_repo": "ssh://git@lab.example:2222/a/b/app.git"}
        answer = self.home / "project"
        self.tool("glab", """test "$GITLAB_HOST" = lab.example:8443 && test "$3" = --include || exit 9
printf 'HTTP/2.0 200 OK\\nContent-Type: application/json\\r\\n\\r\\n'
cat "$HOME/project"
""")
        answer.write_text(json.dumps(project))
        return self.repo("lab/a/b/app", "https://lab.example:8443/a/b/app.git"), project, answer

    def test_gitlab_deletion_needs_an_announced_origin(self):
        repo, _, _ = self.gitlab_project()
        self.kept_by_origin(repo, "a/b/app", {
            "https://lab.example:8443/a/b/app.git": True,
            "https://lab.example:8444/a/b/app.git": False,
            "ssh://git@lab.example:2222/a/b/app.git": True,
            "ssh://git@lab.example:2223/a/b/app.git": False,
            "git@lab.example:a/b/app.git": False,
            "git@ssh.example:a/b/app.git": False,
            "ssh://g%69t@lab.example:2222/a/b/app.git": False,
            "https://lab.example:8443/a/b/a%70p.git": False,
        })

    def test_gitlab_deletion_depends_on_the_announcement_and_git_settings(self):
        repo, project, answer = self.gitlab_project()
        self.accepts_a_port_from_git(repo, "a/b/app", "lab.example")
        for url in ("https://lab.example:8443/lab/a/b/app.git", "https://l%61b@lab.example:8443/a/b/app.git"):
            answer.write_text(json.dumps({**project, "http_url_to_repo": url}))
            self.kept_by_origin(repo, "a/b/app", {"https://lab.example:8443/a/b/app.git": False})
        answer.write_text(json.dumps({**project, "ssh_url_to_repo": "git@ssh.example:a/b/app.git"}))
        self.kept_by_origin(repo, "a/b/app", {"git@ssh.example:a/b/app.git": True})
        answer.write_text(json.dumps({"path_with_namespace": "a/b/app"}))
        self.kept_by_origin(repo, "a/b/app", {"https://lab.example:8443/a/b/app.git": False})

    def test_gitea_keeps_commits_that_an_empty_remote_lacks(self):
        self.gitea()
        origin = "https://git.example:3000/me/app.git"
        repo = self.repo("tea/me/app", origin)
        self.gitea_repo("me/app", empty=True)
        for args in (["delete", "me/app", "--yes", "--include-unpushed"], ["cleanup", "--days", "0", "--yes"]):
            out = self.cli(*args, code=1 if args[0] == "delete" else 0)
            self.assertIn("the repository on git.example:3000 is empty", out.stdout + out.stderr)
            self.assertTrue(repo.exists())
        remove_tree(repo)
        repo.mkdir()
        self.git(repo, "init", "-q")
        self.git(repo, "remote", "add", "origin", origin)
        self.cli("delete", "me/app", "--yes")
        self.assertFalse(repo.exists())

    def test_gitea_move_follows_a_rename(self):
        tea = self.gitea()
        repo = self.repo("tea/me/app", "https://git.example:3000/me/app.git")
        self.gitea_repo("me/app", full_name="team/tool")
        self.cli("move", cwd=repo)
        self.assertEqual(self.git(tea / "team/tool", "remote", "get-url", "origin"),
                         "https://git.example:3000/team/tool.git")

    def test_gitea_only_verifies_the_active_account_when_supported(self):
        self.gitea()
        self.gitea_accounts({"user": "me", "active": True, "verified": False, "error": "expired"})
        for version, option in (("2.2.0", ""), ("2.3.0-rc1", ""), ("2.3.0", " --active"),
                                ("2.10.0+5-g9cf7d40", " --active")):
            with self.subTest(version=version):
                self.gitea_version(f"gt version {version}\nbuilt with go1.27.5")
                report = json.loads(self.cli("validate", "--json").stdout)
                [check] = [row for row in report["checks"] if row["name"] == "gt auth (tea)"]
                self.assertEqual((check["severity"], check["message"]), ("warn", "expired"))
                self.assertEqual(self.gitea_calls(), [
                    f"--no-input auth status{option} --verify --json user,active,verified,error"
                ])

    def test_gitea_verifies_the_selected_account_even_if_it_is_not_active(self):
        tea = self.gitea()
        self.gitea_version("gt version 2.3.0\nbuilt with go1.27.5")
        self.env["GITEA_CLI_USER"] = "  WORK  "
        self.gitea_accounts({"user": "work", "active": False, "verified": True})
        (self.home / "page1").write_text(json.dumps([
            {"full_name": f"{user}/app", "archived": False} for user in ("work", "me")
        ]))
        checks = json.loads(self.cli("validate", "--json").stdout)["checks"]
        self.assertIn("ok", [row["severity"] for row in checks if row["name"] == "gt auth (tea)"])
        self.assertEqual(self.cli("clone", "--owned", "--list").stdout, "tea:work/app\n")
        self.gitea_repo("team/app", id=7)
        self.gitea_repo("work/app")
        (self.home / "fork").write_text(json.dumps({"full_name": "work/app", "parent": {"id": 7}}))
        self.assertEqual(self.cli("fork", "team/app").stdout, f"{tea / 'work/app'}\n")
        auth = [call for call in self.gitea_calls() if "auth status" in call]
        self.assertEqual(auth, ["--no-input auth status --verify --json user,active,verified,error"] * 3)

        self.gitea_accounts({"user": "work", "active": False, "verified": False, "error": "expired"})
        self.assertIn("expired", self.cli("clone", "--owned", "--list", code=1).stderr)
        self.gitea_accounts({"user": "me", "active": True, "verified": True})
        self.assertIn("GITEA_CLI_USER", self.cli("clone", "--owned", "--list", code=1).stderr)
        self.gitea_calls()
        self.env["GITEA_CLI_USER"] = "   "
        self.assertEqual(self.cli("clone", "--owned", "--list").stdout, "tea:me/app\n")
        self.assertIn("--no-input auth status --active --verify --json user,active,verified,error",
                      self.gitea_calls())

    def test_gitea_account_and_config(self):
        self.gitea()

        def auth():
            checks = json.loads(self.cli("validate", "--json").stdout)["checks"]
            [check] = [c for c in checks if c["name"] == "gt auth (tea)"]
            return check["severity"], check["message"]

        self.assertEqual(auth(), ("ok", "authenticated at git.example:3000"))
        self.assertEqual(self.gitea_calls(), ["--no-input auth status --verify --json user,active,verified,error"])
        old = {"user": "old", "active": False, "verified": False, "error": "expired"}
        for accounts, expected in (
            ([old, {"user": "me", "active": True, "verified": True}], ("ok", "authenticated at git.example:3000")),
            ([], ("warn", "Not logged in. Run gt auth login --host git.example:3000")),
            ([old, old], ("warn", "Not logged in. Run gt auth login --host git.example:3000")),
            ([old], ("warn", "expired")),
        ):
            with self.subTest(accounts=accounts):
                self.gitea_accounts(*accounts)
                self.assertEqual(auth(), expected)
        self.cli("forge", "add", "two", "--type", "gitea", "--dir", "two", code=1)
        self.cli("forge", "add", "two", "--type", "gitea", "--host", "two.example", "--dir", "two", "--protocol", "ssh")
        forges = json.loads(self.cli("config", "show").stdout)["config"]["forges"]
        self.assertEqual(forges["two"]["protocol"], "ssh")
        self.gitea_calls()
        config = json.loads((self.root / "forgemap.config.json").read_text())
        config["forges"]["tea"]["host"] = ""
        (self.root / "forgemap.config.json").write_text(json.dumps(config))
        self.assertIn("no host", self.cli("clone", "tea:me/app", code=1).stderr)
        self.assertEqual(self.gitea_calls(), [])

    def test_create_gitlab_clones_canonical_identity_and_recovers_existing_checkout(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "forges": {"lab": {"type": "gitlab", "dir": "lab", "host": "git.example"}},
        }))
        self.tool("glab", """
echo "$*" >> "$HOME/calls"
case "$*" in
    --version) echo "glab 1.134.0 (fixture)";;
    *"namespaces/team%2Fapps"*) echo '{"id":7,"full_path":"Team/Apps"}';;
    *"--method POST"*) echo '{"id":42}';;
    "repo clone "*) git init -q "$4" && git -C "$4" remote add origin "https://git.example/Team/Apps/New.git";;
    *) exit 99;;
esac
""")
        target = self.root / "lab/team/apps/new"
        self.assertEqual(self.cli("create", "lab:team/apps/new").stdout, f"{target}\n")
        calls = (self.home / "calls").read_bytes()
        self.assertIn(b"repo clone git.example/team/apps/new ", calls)
        self.assertEqual(self.cli("clone", "lab:team/apps/new").stdout, f"{target}\n")
        self.assertEqual(self.cli("clone", "lab:Team/Apps/New").stdout, f"{target}\n")
        self.assertEqual(self.cli("path", "--cloned", "lab:Team/Apps/New").stdout, f"{target}\n")
        self.assertEqual(self.cli("path", "lab:TEAM/APPS/NEW").stdout, f"{target}\n")
        self.assertIn("already exists", self.cli("create", "lab:TEAM/APPS/NEW", code=1).stderr)
        self.assertEqual((self.home / "calls").read_bytes(), calls)

    def test_existing_checkout_spelling_respects_the_forge(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "hub",
            "forges": {
                "hub": {"type": "github", "dir": "hub", "host": "hub.example"},
                "plain": {"type": "git", "dir": "plain", "host": "plain.example"},
            },
        }))
        first = self.repo("hub/TEAM/Demo")
        self.repo("plain/team/demo")
        self.assertEqual(self.cli("path", "--cloned", "team/demo").stdout, f"{first}\n")
        self.cli("path", "--cloned", "plain:TEAM/Demo", code=1)
        if not (self.root / "hub/team/demo").exists():
            second = self.repo("hub/team/demo")
            self.assertEqual(self.cli("path", "--cloned", "hub:team/demo").stdout, f"{second}\n")
            self.assertIn("Multiple checkouts", self.cli("clone", "hub:Team/Demo", code=1).stderr)

    def test_create_and_recovery_clone_check_layout_before_contacting_the_forge(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "forges": {"lab": {"type": "gitlab", "dir": "lab", "host": "git.example"}},
        }))
        self.tool("glab", """
echo "$*" >> "$HOME/calls"
case "$*" in
    *"namespaces/team%2Fcheckout"*) echo '{"id":7,"full_path":"team/checkout"}';;
    *"namespaces/team%2Falias"*) echo '{"id":8,"full_path":"team/alias"}';;
    *"--method POST"*) echo '{"id":42}';;
    *) exit 99;;
esac
""")
        checkout = self.repo("lab/team/checkout")
        outside = self.root / "outside"
        outside.mkdir()
        (checkout.parent / "alias").symlink_to(outside, target_is_directory=True)
        calls = self.home / "calls"
        for namespace, hint in [("checkout", "inside existing checkout"), ("alias", "symbolic link")]:
            slug = f"lab:team/{namespace}/demo"
            for command in ["create", "clone"]:
                with self.subTest(namespace=namespace, command=command):
                    calls.write_text("")
                    self.assertIn(hint, self.cli(command, slug, code=1).stderr)
                    self.assertEqual(calls.read_text(), "")
                    self.assertEqual(list(checkout.iterdir()), [checkout / ".git"])
                    self.assertEqual(list(outside.iterdir()), [])

        self.cli("create", "lab:team/checkout/demo", "--no-clone")
        self.assertEqual(len(calls.read_text().splitlines()), 2)
        self.assertIn("--method POST", calls.read_text())
        self.assertEqual(list(checkout.iterdir()), [checkout / ".git"])

    def test_create_checks_target_and_reports_recovery_after_clone_failure(self):
        (self.root / "forgemap.config.json").write_text("{}")
        self.tool("gh", """
echo "$*" >> "$HOME/calls"
[ "$1 $2" = "repo create" ] && [ "$3" != team/missing ]
""")
        calls = self.home / "calls"
        dest = self.root / "comGithub/team/occupied"
        dest.parent.mkdir(parents=True)
        dest.symlink_to(self.root / "absent")
        self.assertIn("already exists", self.cli("create", "team/occupied", code=1).stderr)
        self.assertFalse(calls.exists())
        self.cli("create", "team/new", "--public", "--description", "A team tool",
                 "--template", "examples/starter", "--no-clone")
        self.assertEqual(calls.read_text().splitlines(),
                         ["repo create team/new --public --description A team tool --template examples/starter"])
        self.assertFalse((dest.parent / "new").exists())
        self.assertIn("forgemap clone github:team/demo", self.cli("create", "team/demo", code=1).stderr)
        self.assertEqual(calls.read_text().splitlines()[-1], f"repo clone team/demo {dest.parent / 'demo'}")
        self.cli("create", "team/missing", "--readme", code=1)
        self.assertEqual(calls.read_text().splitlines()[-1], "repo create team/missing --private --add-readme")
        previous = calls.read_bytes()
        for args in [("--internal",), ("--template", "builtin:go"), ("--template", "a/b/c")]:
            self.cli("create", "team/new", *args, code=1)
        self.assertEqual(calls.read_bytes(), previous)
        self.cli("create", "team/new", "--template", "examples/starter", "--readme", code=2)

    def test_create_gitlab_targets_existing_namespace_and_requested_template(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "forges": {"lab": {"type": "gitlab", "dir": "lab", "host": "git.example:8443"}},
            "defaultForge": "lab",
        }))
        self.tool("glab", """
test "$GITLAB_HOST" = git.example:8443 || exit 98
echo "$*" >> "$HOME/calls"
case "$*" in
    *"namespaces/TEAM%2Fsub"*) echo '{"id":7,"full_path":"team/sub"}';;
    *"projects/Team%2Ftemplates%2Fbase"*) echo '{"id":8,"namespace":{"id":9,"full_path":"team/templates"}}';;
    *"projects/42/import"*) echo '{"import_status":"finished","failed_relations":[]}';;
    *"--method POST"*) echo '{"id":42}';;
    *) exit 44;;
esac
""")
        calls = self.home / "calls"
        for args, required in [
            (["--readme", "--description", "A team tool"], ["initialize_with_readme=true", "description=A team tool", "visibility=private"]),
            (["--internal", "--template", "Team/templates/base"], ["template_project_id=8", "group_with_project_templates_id=9", "use_custom_template=true", "visibility=internal"]),
            (["--template", "builtin:rails"], ["template_name=rails"]),
            (["--public", "--template", "import:team/seed"], ["import_url=https://git.example:8443/team/seed.git", "visibility=public"]),
        ]:
            self.cli("create", "lab:TEAM/sub/new", "--no-clone", *args)
            lines = calls.read_text().splitlines()
            post, = [line for line in lines if "--method POST" in line]
            for field in [*required, "namespace_id=7", "name=new", "path=new"]:
                self.assertIn(field, post)
            if "--template" in args:
                self.assertIn("projects/42/import", lines[-1])
            calls.unlink()
        self.cli("create", "lab:missing/new", code=1)
        self.assertNotIn("POST", calls.read_text())

    def test_create_refuses_unsupported_forges_and_failed_imports(self):
        for kind in ["git", "codeberg"]:
            (self.root / "forgemap.config.json").write_text(json.dumps({
                "forges": {"other": {"type": kind, "dir": "repos", "host": "git.example"}},
            }))
            self.assertIn(kind, self.cli("create", "other:org/demo", code=1).stderr)
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "forges": {"lab": {"type": "gitlab", "dir": "lab", "host": "git.example"}},
        }))
        self.tool("glab", """
echo "$*" >> "$HOME/calls"
case "$*" in
    *"namespaces/team"*) echo '{"id":7,"full_path":"team"}';;
    *"projects/templates%2Fbase"*) echo '{"id":8,"namespace":{"full_path":"templates"}}';;
    *"--method POST"*) echo '{"id":42}';;
    *"projects/42/import"*) cat "$HOME/status"; echo '{"import_status":"finished"}' > "$HOME/status";;
    *) exit 44;;
esac
""")
        status = self.home / "status"
        for state in ["none", "failed"]:
            status.write_text(json.dumps({"import_status": state}))
            out = self.cli("create", "lab:team/demo", "--template", "templates/base", code=1)
            self.assertIn("forgemap clone lab:team/demo", out.stderr)
        for args in [[], ["--no-clone"]]:
            status.write_text(json.dumps({
                "import_status": "finished",
                "failed_relations": [{"relation_name": "repository"}, {"relation_name": "issues"}],
            }))
            out = self.cli("create", "lab:team/demo", "--template", "templates/base", *args, code=1)
            self.assertIn("repository", out.stderr)
            self.assertIn("issues", out.stderr)
            self.assertIn("forgemap clone lab:team/demo", out.stderr)
        status.write_text(json.dumps({"import_status": "started"}))
        self.cli("create", "lab:team/demo", "--template", "templates/base", "--no-clone")
        calls = (self.home / "calls").read_text()
        self.assertNotIn("group_with_project_templates_id", calls)
        self.assertNotIn("repo clone", calls)
        self.assertNotIn("DELETE", calls)
        self.assertFalse((self.root / "lab/team/demo").exists())

    def fork_github(self):
        """A GitHub double. $HOME/fork.json is the fork on the forge, once it exists."""
        (self.root / "forgemap.config.json").write_text("{}")
        self.tool("gh", """
echo "$*" >> "$HOME/calls"
missing() { echo "gh: $1" >&2; exit 1; }
case "$*" in
    *"--method POST"*) cp "$HOME/new.json" "$HOME/fork.json"; cat "$HOME/fork.json";;
    "api user "*) echo '{"login":"Me"}';;
    "api repos/"[Tt]"eam/tool "*) echo '{"id":1,"full_name":"Team/tool"}';;
    "api repos/Me/own "*) echo '{"id":5,"full_name":"Me/own"}';;
    *"/commits?per_page=1"*)
        [ -e "$HOME/ready" ] || { touch "$HOME/ready"; missing "Git Repository is empty. (HTTP 409)"; }
        echo '[]';;
    "api graphql "*) cat "$HOME/forks.json";;
    "api repos/Me/renamed "*) cat "$HOME/renamed.json";;
    "api repos/Me/"*|"api repos/Other/tool "*) cat "$HOME/fork.json" 2>/dev/null || missing "Not Found (HTTP 404)";;
    "repo clone "*)
        [ ! -e "$HOME/offline" ] || exit 1
        slug=${3#https://github.com/}
        git init -q "$4" && git -C "$4" remote add origin "git@github.com:${slug%.git}.git" &&
        git -C "$4" remote add upstream https://github.com/Team/tool.git;;
    *) exit 99;;
esac
""")
        self.fork_json("new.json")
        self.fork_list()

    def fork_list(self, *names):
        (self.home / "forks.json").write_text(json.dumps({"data": {"repository": {"forks": {
            "nodes": [{"nameWithOwner": name} for name in names],
        }}}}))

    def fork_json(self, file, parent=1, name="Me/tool"):
        (self.home / file).write_text(json.dumps(
            {"id": 2, "full_name": name, "parent": {"id": parent}}
        ))

    def test_fork_github_clones_the_fork_and_reuses_it(self):
        self.fork_github()
        original = self.repo("comGithub/Team/tool", "https://github.com/Team/tool.git")
        before = (original / ".git/config").read_bytes()
        target = self.root / "comGithub/Me/tool"
        self.assertEqual(self.cli("fork", "team/tool").stdout, f"{target}\n")
        self.assertEqual(self.git(target, "remote", "get-url", "origin"), "git@github.com:Me/tool.git")
        self.assertEqual(self.git(target, "remote", "get-url", "upstream"), "git@github.com:Team/tool.git")
        calls = (self.home / "calls").read_text()
        self.assertEqual(calls.count("/commits?"), 2)
        self.assertEqual(calls.count("api repos/Team/tool/forks --hostname github.com --method POST"), 1)

        out = self.cli("fork", "https://github.com/team/tool", "--format", "json")
        self.assertEqual(json.loads(out.stdout), {"path": str(target)})
        self.git(target, "remote", "remove", "upstream")
        self.cli("fork", "team/tool")
        self.assertEqual(self.git(target, "remote", "get-url", "upstream"), "git@github.com:Team/tool.git")
        calls = (self.home / "calls").read_text()
        self.assertEqual(calls.count("POST"), 1)
        self.assertEqual(calls.count("repo clone"), 1)
        self.assertEqual((original / ".git/config").read_bytes(), before)

    def test_fork_refuses_other_repositories_and_remotes(self):
        self.fork_github()
        calls = self.home / "calls"
        fork = self.home / "fork.json"
        target = self.root / "comGithub/Me/tool"

        self.assertIn("forgemap clone github:Me/own", self.cli("fork", "Me/own", code=1).stderr)
        self.fork_json("fork.json", parent=9)
        self.assertIn("not a fork", self.cli("fork", "team/tool", code=1).stderr)
        fork.unlink()

        self.repo("comGithub/Me/tool", "https://github.com/Team/tool.git")
        self.assertIn("does not match", self.cli("fork", "team/tool", code=1).stderr)
        self.git(target, "remote", "set-url", "origin", "https://github.com/me/tool.git")
        self.git(target, "remote", "add", "upstream", "https://github.com/else/tool.git")
        config = (target / ".git/config").read_bytes()
        self.assertIn("Remote upstream", self.cli("fork", "team/tool", code=1).stderr)
        self.assertEqual((target / ".git/config").read_bytes(), config)
        self.assertNotIn("POST", calls.read_text())
        remove_tree(target)

        self.fork_json("renamed.json", parent=9, name="Me/renamed")
        # GitHub answers with the account's fork of another repository in the network.
        self.fork_json("new.json", parent=9, name="Me/renamed")
        self.assertIn("not a fork", self.cli("fork", "team/tool", code=1).stderr)
        self.assertNotIn("repo clone", calls.read_text())

        for kind in ["git", "codeberg"]:
            (self.root / "forgemap.config.json").write_text(json.dumps({
                "forges": {"other": {"type": kind, "dir": "repos", "host": "git.example"}},
            }))
            self.assertIn(kind, self.cli("fork", "other:org/demo", code=1).stderr)

    def test_fork_github_finds_a_renamed_fork_if_the_name_is_taken(self):
        self.fork_github()
        self.fork_json("fork.json", parent=None)
        self.fork_json("renamed.json", name="Me/renamed")
        self.fork_list("Other/tool")
        self.assertIn("not a fork", self.cli("fork", "team/tool", code=1).stderr)
        self.fork_list("Other/tool", "Me/renamed")
        self.assertEqual(self.cli("fork", "team/tool").stdout,
                         f"{self.root / 'comGithub/Me/renamed'}\n")
        self.assertNotIn("POST", (self.home / "calls").read_text())

    def test_fork_github_ignores_a_fork_transferred_to_another_owner(self):
        self.fork_github()
        self.fork_json("fork.json", name="Other/tool")
        self.assertEqual(self.cli("fork", "team/tool").stdout,
                         f"{self.root / 'comGithub/Me/tool'}\n")
        self.assertEqual((self.home / "calls").read_text().count("POST"), 1)
        self.assertFalse((self.root / "comGithub/Other").exists())

        self.fork_json("fork.json", name="Other/tool")
        self.fork_json("new.json", name="Other/tool")
        self.assertIn("not a fork", self.cli("fork", "team/tool", code=1).stderr)
        self.assertFalse((self.root / "comGithub/Other").exists())

    def test_fork_keeps_a_finished_fork_and_shows_how_to_retry(self):
        self.fork_github()
        offline = self.home / "offline"
        offline.touch()
        out = self.cli("fork", "team/tool", code=1)
        self.assertIn("github:Me/tool stays on the forge", out.stderr)
        self.assertIn("forgemap fork github:Team/tool", out.stderr)
        self.assertEqual(out.stdout, "")
        offline.unlink()
        self.cli("fork", "github:Team/tool")
        calls = (self.home / "calls").read_text()
        self.assertEqual(calls.count("POST"), 1)
        self.assertNotIn("DELETE", calls)

    def test_fork_keeps_the_ssh_account_of_the_input(self):
        self.fork_github()
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "forges": {"github": {
                "type": "github", "dir": "comGithub", "host": "github.com", "aliases": ["work"],
            }},
        }))
        offline = self.home / "offline"
        offline.touch()
        out = self.cli("fork", "git@work:team/tool.git", code=1)
        self.assertIn("forgemap fork git@work:Team/tool.git", out.stderr)
        offline.unlink()
        self.cli("fork", "git@work:team/tool.git")
        target = self.root / "comGithub/Me/tool"
        self.assertEqual(self.git(target, "remote", "get-url", "origin"), "git@work:Me/tool.git")
        self.assertEqual(self.git(target, "remote", "get-url", "upstream"), "git@work:Team/tool.git")

    def test_fork_gitlab_waits_for_the_copy_and_finds_a_renamed_fork(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "forges": {"lab": {"type": "gitlab", "dir": "lab", "host": "git.example"}},
        }))
        self.tool("glab", """
test "$GITLAB_HOST" = git.example || exit 98
echo "$*" >> "$HOME/calls"
case "$*" in
    *"--method POST"*) echo '{"id":2,"path_with_namespace":"me/tool"}';;
    "api user "*) echo '{"username":"me"}';;
    "api projects/team%2Fsub%2Ftool "*) echo '{"id":1,"path_with_namespace":"team/sub/tool"}';;
    "api projects/1/forks?owned=true"*"--paginate"*) cat "$HOME/forks";;
    "api projects/me%2F"*) cat "$HOME/status"; echo '{"import_status":"finished"}' > "$HOME/status";;
    "repo clone "*)
        git init -q "$4" && git -C "$4" remote add origin "https://git.example/$3.git" &&
        git -C "$4" remote add upstream https://git.example/team/sub/tool.git;;
    *) exit 99;;
esac
""")
        forks = self.home / "forks"
        status = self.home / "status"
        calls = self.home / "calls"
        forks.write_text('[{"id":3,"path_with_namespace":"group/tool"}]')
        status.write_text('{"import_status":"failed"}')
        out = self.cli("fork", "lab:team/sub/tool", code=1)
        self.assertIn("status failed", out.stderr)
        self.assertIn("forgemap fork lab:team/sub/tool", out.stderr)
        self.assertFalse((self.root / "lab/me").exists())
        calls.unlink()

        status.write_text('{"import_status":"started"}')
        target = self.root / "lab/me/tool"
        self.assertEqual(self.cli("fork", "lab:team/sub/tool").stdout, f"{target}\n")
        self.assertEqual(self.git(target, "remote", "get-url", "upstream"),
                         "https://git.example/team/sub/tool.git")
        self.assertIn("api projects/team%2Fsub%2Ftool/fork --hostname git.example --method POST",
                      calls.read_text())
        self.assertEqual(calls.read_text().count("api projects/me%2Ftool "), 2)
        calls.unlink()

        # One array per page, as some glab versions print them.
        forks.write_text('[{"id":3,"path_with_namespace":"group/tool"}]\n'
                         '[{"id":4,"path_with_namespace":"me/renamed","marked_for_deletion_on":null}]')
        self.assertEqual(self.cli("fork", "lab:team/sub/tool").stdout,
                         f"{self.root / 'lab/me/renamed'}\n")
        self.assertNotIn("POST", calls.read_text())

        for field in ["marked_for_deletion_on", "marked_for_deletion_at"]:
            calls.unlink()
            forks.write_text(json.dumps([{
                "id": 5, "path_with_namespace": "me/tool-deletion_scheduled-5", field: "2026-12-01",
            }]))
            self.assertEqual(self.cli("fork", "lab:team/sub/tool").stdout, f"{target}\n")
            self.assertIn("POST", calls.read_text())

    def test_single_clone_prints_the_checkout_path(self):
        self.cli("config", "init")
        repo = self.repo("comGithub/team/present", "git@github.com:team/present.git")
        result = self.cli("clone", "team/present")
        self.assertEqual(result.stdout, f"{repo}\n")
        self.assertIn("Already cloned", result.stderr)

    def branch_forges(self):
        """Three forges whose clients clone one local repository with real Git."""
        (self.root / "forgemap.config.json").write_text(json.dumps({"root": "repos", "forges": {
            "hub": {"type": "github", "host": "github.com", "dir": "hub"},
            "lab": {"type": "gitlab", "host": "lab.example", "dir": "lab"},
            "plain": {"type": "git", "host": "git.example", "dir": "plain"},
        }}))
        served = self.repo("served")
        for ref in ("refs/heads/feature/login", "refs/heads/-dash", "refs/tags/v1"):
            self.git(served, "update-ref", ref, "HEAD")
        for name, host in (("gh", "github.com"), ("glab", "lab.example")):
            # Like the real clients: repo clone <slug> <directory> [-- <gitflags>...]
            self.tool(name, f"""slug=$3 dir=$4
shift 4
[ "$#" = 0 ] || {{ [ "$1" = -- ] && shift; }} || exit 64
git clone "$@" -- 'file://{served}' "$dir" || exit 1
git -C "$dir" remote set-url origin "https://{host}/$slug.git"
""")
        self.tool("ssh", f"exec git-upload-pack '{served}'")
        self.env["PATH"] += os.pathsep + self.git(self.root, "--exec-path")
        return self.root / "repos"

    def test_clone_checks_out_the_requested_branch_on_every_forge(self):
        repos = self.branch_forges()
        for forge in ("hub", "lab", "plain"):
            with self.subTest(forge=forge):
                path = repos / forge / "team/app"
                out = self.cli("clone", f"{forge}:team/app", "--branch", "feature/login")
                self.assertEqual(out.stdout, f"{path}\n")
                self.assertEqual(self.git(path, "symbolic-ref", "HEAD"), "refs/heads/feature/login")
                path = repos / forge / "team/dash"
                out = self.cli("clone", "--branch=-dash", f"{forge}:team/dash", "--format", "json")
                self.assertEqual(json.loads(out.stdout),
                                 [{"slug": f"{forge}:team/dash", "path": str(path)}])
                self.assertEqual(self.git(path, "symbolic-ref", "HEAD"), "refs/heads/-dash")

    def test_clone_of_a_missing_branch_leaves_the_layout_as_it_was(self):
        repos = self.branch_forges()
        # A tag is no branch, although git clone --branch accepts one.
        for forge in ("hub", "lab", "plain"):
            for name, message in (("nope", "Check that the branch exists"), ("v1", "v1 is not a branch")):
                with self.subTest(forge=forge, name=name):
                    out = self.cli("clone", f"{forge}:new/app", "--branch", name, code=1)
                    self.assertEqual(out.stdout, "")
                    self.assertIn(message, out.stderr)
                    self.assertIn(f"{forge}:new/app", out.stderr)
                    self.assertFalse(repos.exists())
        # A client that cannot start says nothing about the branch.
        glab = "glab.exe" if WINDOWS else "glab"
        (self.tools / glab).rename(self.tools / "off")
        out = self.cli("clone", "lab:new/app", "--branch", "main", code=1)
        self.assertNotIn("branch", out.stderr)
        self.assertFalse(repos.exists())
        # Folders from before the clone stay, also when they are empty.
        (repos / "hub/old").mkdir(parents=True)
        (repos / "plain/group").mkdir(parents=True)
        (repos / "plain/group/notes").write_text("keep")
        before = sorted(repos.rglob("*"))
        for slug in ("hub:old/app", "plain:group/sub/app"):
            for name in ("nope", "v1"):
                out = self.cli("clone", slug, "--branch", name, "--format", "json", code=1)
                [row] = json.loads(out.stdout)
                self.assertEqual(row["index"], 0)
                self.assertIn(name, row["error"])
                self.assertEqual(sorted(repos.rglob("*")), before)

    def test_clone_with_a_branch_never_switches_an_existing_checkout(self):
        repos = self.branch_forges()
        path = repos / "hub/team/app"
        self.cli("clone", "hub:team/app")
        (path / "draft").write_text("unsaved")
        for name in ("feature/login", "nope"):
            out = self.cli("clone", "hub:team/app", "--branch", name)
            self.assertEqual(out.stdout, f"{path}\n")
            self.assertIn("Already cloned", out.stderr)
            self.assertIn(f"The branch was not switched to {name}", out.stderr)
            self.assertEqual(self.git(path, "symbolic-ref", "HEAD"), "refs/heads/main")
            self.assertEqual((path / "draft").read_text(), "unsaved")
        out = self.cli("clone", "hub:team/app", "--branch", "nope", "--format", "json")
        self.assertEqual(json.loads(out.stdout), [{"slug": "hub:team/app", "path": str(path)}])
        self.assertNotIn("not switched", self.cli("clone", "hub:team/app").stderr)

    def test_clone_refuses_a_branch_for_anything_but_one_slug(self):
        repos = self.branch_forges()
        for name in ("gh", "glab", "ssh"):
            self.tool(name, "touch called; exit 1")
        for args in (
            ["hub:team/a", "lab:team/b"],
            ["--all", "--yes"],
            ["--forge", "hub"],
            ["--list"],
            [],
        ):
            with self.subTest(args=args):
                out = self.cli("clone", *args, "--branch", "main", code=1)
                self.assertEqual(out.stdout, "")
                self.assertIn("--branch works with exactly one repository", out.stderr)
        self.cli("clone", "hub:team/a", "--branch=", code=2)
        self.assertFalse((self.root / "called").exists())
        self.assertFalse(repos.exists())

    def submodule_forges(self):
        """Three forges serving app -> lib -> inner, and broken with a missing submodule."""
        # The quote and the space check that the printed Git command can be pasted.
        repos = self.root / "dev's repos"
        (self.root / "forgemap.config.json").write_text(json.dumps({"root": str(repos), "forges": {
            "hub": {"type": "github", "host": "github.com", "dir": "hub"},
            "lab": {"type": "gitlab", "host": "lab.example", "dir": "lab"},
            "plain": {"type": "git", "host": "git.example", "dir": "plain"},
        }}))
        served = self.root / "served"
        commits = {"locked": "1" * 40}
        for name, child in (("inner", None), ("lib", "inner"), ("app", "lib"), ("broken", "locked")):
            repo = self.repo(f"served/{name}")
            if child:
                (repo / ".gitmodules").write_text(
                    f'[submodule "{child}"]\npath = {child}\nurl = git@git.example:team/{child}.git\n'
                )
                self.git(repo, "add", ".gitmodules")
                self.git(repo, "update-index", "--add", "--cacheinfo", f"160000,{commits[child]},{child}")
                self.git(repo, "commit", "-qm", f"add {child}")
            commits[name] = self.git(repo, "rev-parse", "HEAD")
        # The branch of a submodule moves on after its parent recorded a commit.
        for name in ("inner", "lib"):
            self.git(served / name, "commit", "-qm", "later", "--allow-empty")
        for name, host in (("gh", "github.com"), ("glab", "lab.example")):
            self.tool(name, f"""git clone -- "{served}/${{3##*/}}" "$4" || exit 1
git -C "$4" remote set-url origin "https://{host}/$3.git"
""")
        self.tool("ssh", f"""for last; do :; done
name=${{last##*/}}
exec git-upload-pack "{served}/${{name%%.git*}}" """)
        self.env["PATH"] += os.pathsep + self.git(self.root, "--exec-path")
        return repos, commits

    def test_clone_fetches_recorded_submodules_recursively_on_every_forge(self):
        repos, commits = self.submodule_forges()

        def check(path):
            self.assertEqual(self.git(path / "lib", "rev-parse", "HEAD"), commits["lib"])
            self.assertEqual(self.git(path / "lib/inner", "rev-parse", "HEAD"), commits["inner"])
            self.assertEqual(self.git(path, "status", "--porcelain"), "")

        slugs = [f"{forge}:team/app" for forge in ("hub", "lab", "plain")]
        for slug in slugs:
            with self.subTest(slug=slug):
                path = repos / slug.replace(":", "/")
                self.assertEqual(self.cli("clone", slug, "--submodules").stdout, f"{path}\n")
                check(path)
        remove_tree(repos)
        for args in ([], ["--sequential"]):
            with self.subTest(args=args):
                self.assertEqual(self.cli("clone", *slugs, "--submodules", *args).stdout, "")
                for slug in slugs:
                    check(repos / slug.replace(":", "/"))
                remove_tree(repos)
        self.cli("clone", "--list", "--submodules", code=2)

        self.cli("clone", "plain:team/app", "--submodules", "--shallow")
        path = repos / "plain/team/app"
        check(path)
        self.assertEqual(self.git(path, "rev-parse", "--is-shallow-repository"), "true")
        self.assertEqual(self.git(path / "lib", "rev-parse", "--is-shallow-repository"), "false")

    def test_clone_leaves_submodules_alone_without_the_flag_and_in_existing_clones(self):
        repos, _ = self.submodule_forges()
        path = repos / "hub/team/app"
        self.assertNotIn("submodules", self.cli("clone", "hub:team/app").stderr)
        out = self.cli("clone", "hub:team/app", "--submodules")
        self.assertEqual(out.stdout, f"{path}\n")
        self.assertIn("The submodules were not fetched", out.stderr)
        self.assertEqual(list((path / "lib").iterdir()), [])
        self.assertFalse((path / ".git/modules").exists())

    def test_move_refuses_a_repository_with_checked_out_submodules(self):
        repos, _ = self.submodule_forges()
        path = repos / "hub/team/app"
        self.cli("clone", "hub:team/app", "--submodules")
        self.git(path, "remote", "set-url", "origin", "https://github.com/team/renamed.git")
        out = self.cli("move", "hub:team/app", "--no-remote-check", code=1)
        self.assertIn(
            f"{path} contains another repository or checkout at {path / 'lib'}. Move or delete it first", out.stderr)
        self.assertTrue((path / "lib/inner/.git").is_file())
        self.assertFalse((repos / "hub/team/renamed").exists())

    def test_failed_submodule_keeps_the_checkout_and_names_the_git_command(self):
        repos, commits = self.submodule_forges()
        path = repos / "lab/team/broken"
        retry = None
        for slugs in (["lab:team/broken"], ["hub:team/app", "lab:team/broken", "plain:team/app"]):
            with self.subTest(slugs=slugs):
                out = self.cli("clone", *slugs, "--submodules", "--format=json", code=1)
                rows = json.loads(out.stdout)
                index = slugs.index("lab:team/broken")
                self.assertEqual([i for i, row in enumerate(rows) if "error" in row], [index])
                error = rows[index]["error"]
                self.assertIn("submodules of lab:team/broken", error)
                self.assertIn(f"The checkout stays at {path}.", error)
                self.assertIn(error, out.stderr)
                self.assertIn("1 clone(s) failed", out.stderr)
                self.assertEqual(self.git(path, "rev-parse", "HEAD"), commits["broken"])
                retry = error.split("To retry, run: ")[1]
                remove_tree(path)
        for forge in ("hub", "plain"):
            inner = repos / forge / "team/app/lib/inner"
            self.assertEqual(self.git(inner, "rev-parse", "HEAD"), commits["inner"])

        self.cli("clone", "lab:team/broken", "--submodules", code=1)
        locked = self.repo("served/locked")
        self.git(path, "update-index", "--cacheinfo",
                 f"160000,{self.git(locked, 'rev-parse', 'HEAD')},locked")
        subprocess.run(retry, shell=True, check=True, env=self.env, capture_output=True)
        self.assertTrue((path / "locked/.git").is_file())

    def sized_forges(self):
        """The branch forges with two versions of a file. Every SSH connection is logged."""
        repos = self.branch_forges()
        served = self.root / "served"
        self.git(served, "config", "uploadpack.allowFilter", "true")
        self.git(served, "config", "receive.denyCurrentBranch", "ignore")
        for version in ("old", "new"):
            self.commit_file(served, "notes", f"{version}\n" * 50)
        self.git(served, "branch", "-f", "feature/login")
        self.tool("ssh", f"""for last; do :; done
echo "$last" >> "$HOME/connections"
exec "${{last%% *}}" '{served}'""")
        # Origins use SSH, so a lazy fetch would be logged and succeed.
        gh = (self.tools / "gh").read_text().replace("https://github.com/", "git@github.com:")
        self.tool("gh", f"""if [ "$1" = api ]; then
case "$*" in
    *user/repos*) printf 'HTTP/2.0 200 OK\\r\\n\\r\\n[{{"full_name":"team/app","archived":false}}]' ;;
    *) github_repo "${{2#repos/}}" ;;
esac
exit
fi
{gh}""")
        return repos, served

    def commit_file(self, repo, name, text):
        (repo / name).write_text(text)
        self.git(repo, "add", name)
        self.git(repo, "commit", "-qm", f"write {name}")

    def missing_objects(self, repo):
        objects = self.git(repo, "rev-list", "--objects", "--all", "--missing=print")
        return [line for line in objects.splitlines() if line.startswith("?")]

    def assert_clone_size(self, repo, size):
        self.assertEqual((repo / "notes").read_text(), "new\n" * 50)
        self.assertEqual(self.git(repo, "rev-parse", "--is-shallow-repository"),
                         "true" if size == "shallow" else "false")
        self.assertEqual(self.git(repo, "rev-list", "--count", "--all"), "1" if size == "shallow" else "3")
        self.assertEqual(len(self.missing_objects(repo)), 1 if size == "partial" else 0)

    def check_new_clones(self, size, *flags):
        repos, _ = self.sized_forges()
        slugs = [f"{forge}:team/app" for forge in ("hub", "lab", "plain")]
        runs = [[slug] for slug in slugs] + [[slug, "--branch", "feature/login"] for slug in slugs]
        runs += [slugs, [*slugs, "--sequential"], ["--forge", "hub", "--all", "--yes"]]
        for args in runs:
            with self.subTest(size=size, args=args):
                self.cli("clone", *args, *flags)
                for slug in [a for a in args if a in slugs] or slugs[:1]:
                    path = repos / slug.replace(":", "/")
                    self.assert_clone_size(path, size)
                    branch = "feature/login" if "--branch" in args else "main"
                    self.assertEqual(self.git(path, "branch", "--show-current"), branch)
                remove_tree(repos)

    def test_the_shallow_flag_applies_to_every_new_clone(self):
        self.check_new_clones("shallow", "--shallow")

    def test_the_partial_flag_applies_to_every_new_clone(self):
        self.check_new_clones("partial", "--partial")

    def test_every_new_clone_is_full_without_a_size_flag(self):
        self.check_new_clones("full")

    def test_clone_size_flags_exclude_each_other_and_keep_existing_clones(self):
        repos, _ = self.sized_forges()
        self.cli("clone", "hub:team/app", "--shallow", "--partial", code=2)
        for size in ("shallow", "partial"):
            self.cli("clone", "--list", f"--{size}", code=2)
        self.assertFalse(repos.exists())
        self.cli("clone", "hub:team/app")
        for size in ("shallow", "partial"):
            out = self.cli("clone", "hub:team/app", f"--{size}")
            self.assertEqual(out.stdout, f"{repos / 'hub/team/app'}\n")
            self.assertIn(f"The existing clone was not made {size}", out.stderr)
            self.assert_clone_size(repos / "hub/team/app", "full")

    def test_partial_clone_stays_full_with_a_warning_when_the_server_ignores_the_filter(self):
        repos, served = self.sized_forges()
        self.git(served, "config", "uploadpack.allowFilter", "false")
        for slugs in (["hub:team/app"], ["hub:team/app", "plain:team/app"]):
            with self.subTest(slugs=slugs):
                out = self.cli("clone", *slugs, "--partial")
                self.assertEqual(out.stderr.count("filtering not recognized by server"), len(slugs))
                for slug in slugs:
                    self.assert_clone_size(repos / slug.replace(":", "/"), "full")
                remove_tree(repos)

    def check_ahead_and_behind(self, ahead, behind):
        connections = self.home / "connections"
        connections.unlink(missing_ok=True)
        for args in ([], ["--worktrees"]):
            rows = json.loads(self.cli("status", "--strict", "--no-cache", "--format=json", *args).stdout)
            self.assertEqual([(r["status"]["ahead"], r["status"]["behind"]) for r in rows],
                             [(ahead, behind)])
        pretty = self.cli("status", "--strict").stdout
        self.assertEqual("↑? ↓?" in pretty, ahead is None, pretty)
        self.cli("sync", "--dry-run", "--pull")
        self.assertFalse(connections.exists())

    def test_status_never_guesses_ahead_and_behind_counts(self):
        repos, served = self.sized_forges()
        path = repos / "hub/team/app"
        self.cli("clone", "hub:team/app", "--shallow")
        self.check_ahead_and_behind(0, 0)
        self.git(path, "commit", "-qm", "local", "--allow-empty")
        self.check_ahead_and_behind(1, 0)
        self.commit_file(served, "notes", "newer")
        self.cli("sync")
        self.check_ahead_and_behind(1, 1)
        self.git(path, "reset", "-q", "--hard", "origin/main")
        # The side branch starts below the fetched history, so Git would count old commits.
        self.git(served, "checkout", "-qb", "side", "HEAD~2")
        self.git(served, "commit", "-qm", "side", "--allow-empty")
        self.git(served, "checkout", "-q", "main")
        self.git(served, "merge", "-q", "--no-ff", "-m", "merge", "side")
        self.cli("sync")
        self.check_ahead_and_behind(None, None)
        self.cli("sync", "--pull")
        self.check_ahead_and_behind(0, 0)
        # A rewritten branch shares only history that the clone does not have.
        remove_tree(path)
        self.cli("clone", "hub:team/app", "--shallow")
        self.git(served, "reset", "-q", "--hard", "HEAD~1")
        self.git(served, "commit", "-qm", "rewritten", "--allow-empty")
        self.cli("sync")
        self.check_ahead_and_behind(None, None)

    def test_status_counts_ahead_and_behind_in_a_partial_clone(self):
        repos, served = self.sized_forges()
        path = repos / "hub/team/app"
        self.cli("clone", "hub:team/app", "--partial")
        self.git(path, "commit", "-qm", "local", "--allow-empty")
        self.commit_file(served, "notes", "newest")
        self.cli("sync")
        self.check_ahead_and_behind(1, 1)
        self.git(path, "branch", "--unset-upstream")
        self.check_ahead_and_behind(None, None)
        self.git(path, "checkout", "-q", "--detach")
        self.check_ahead_and_behind(None, None)

    def test_partial_clone_is_inspected_without_fetching_file_contents(self):
        repos, served = self.sized_forges()
        path = repos / "hub/team/app"
        self.cli("clone", "hub:team/app", "--partial")
        self.git(served, "mv", "notes", "renamed")
        self.commit_file(served, "renamed", "new\n" * 50 + "more\n")
        self.cli("sync")
        # HEAD now has a file without local contents, which rename detection would compare.
        self.git(path, "reset", "-q", "--soft", "origin/main")
        missing = self.missing_objects(path)
        self.assertEqual(len(missing), 2)
        (self.home / "connections").unlink()
        row, = json.loads(self.cli("status", "--strict", "--format=json", code=1).stdout)
        self.assertTrue(row["status"]["dirty"])
        self.assertIn("Would skip", self.cli("sync", "--pull", "--dry-run").stdout)
        out = self.cli("delete", "hub:team/app", "--yes", "--include-dirty", code=1)
        self.assertIn("cannot inspect worktree", out.stderr)
        self.assertIn("cannot inspect worktree", self.cli("cleanup", "--yes", "--include-dirty").stdout)
        self.assertEqual(self.missing_objects(path), missing)
        self.assertFalse((self.home / "connections").exists())

        # A new worktree needs the contents.
        remove_tree(path)
        self.cli("clone", "hub:team/app", "--partial")
        self.cli("wt", "add", "old", "--base", "HEAD~2", cwd=path)
        self.assertEqual((path / ".worktrees/old/notes").read_text(), "old\n" * 50)

    def test_deletion_finds_unpushed_work_in_shallow_and_partial_clones(self):
        repos, _ = self.sized_forges()
        path = repos / "hub/team/app"
        for size in ("shallow", "partial"):
            for command in (["delete", "hub:team/app"], ["cleanup", "--no-cache"]):
                with self.subTest(size=size, command=command):
                    self.cli("clone", "hub:team/app", f"--{size}")
                    self.git(path, "commit", "-qm", "local", "--allow-empty")
                    (self.home / "connections").unlink(missing_ok=True)
                    out = self.cli(*command, "--yes", code=1 if command[0] == "delete" else 0)
                    self.assertIn("unpushed commits", out.stdout + out.stderr)
                    self.assertTrue(path.is_dir())
                    self.assertFalse((self.home / "connections").exists())
                    self.git(path, "push", "-q", "origin", "main")
                    self.cli(*command, "--yes")
                    self.assertFalse(path.exists())

    def test_clone_enters_existing_gitlab_checkout_with_different_origin_casing(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({"forges": {
            "lab": {"dir": "lab", "type": "gitlab", "host": "gitlab.example"},
        }}))
        repo = self.repo("lab/team/project", "https://gitlab.example/Team/Project.git")
        self.assertEqual(self.cli("clone", "lab:team/project").stdout, f"{repo}\n")

        self.link_forgemap()
        wrapper = self.cli("shell-init", "bash", "--name", "fm").stdout
        out = subprocess.run(
            [BASH, "-c", PWD + wrapper + "\nfm clone lab:TEAM/PROJECT && pwd"],
            env=self.env, cwd=self.root, capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual(out.stdout, f"{repo}\n")

    def test_clone_accepts_selected_forge_on_shared_host(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({"forges": {
            "one": {"dir": "personal", "type": "github", "host": "forge.example"},
            "two": {"dir": "work", "type": "git", "host": "forge.example:443",
                    "aliases": ["work-ssh"]},
        }}))
        repo = self.repo("work/team/demo")
        for remote in ("https://forge.example/team/demo.git", "forge.example:team/demo",
                       "git@work-ssh:team/demo.git"):
            with self.subTest(remote=remote):
                self.git(repo, "config", "remote.origin.url", remote)
                self.assertEqual(self.cli("clone", "two:team/demo").stdout, f"{repo}\n")
        self.git(repo, "config", "remote.origin.url", "https://forge.example/Team/Demo.git")
        self.assertEqual(self.cli("clone", "two:team/demo", code=1).stdout, "")
        self.git(repo, "config", "remote.origin.url", "https://forge.example:8443/team/demo")
        self.assertEqual(self.cli("clone", "two:team/demo", code=1).stdout, "")
        self.git(repo, "config", "remote.origin.url", "two:team/demo")
        self.assertEqual(self.cli("clone", "two:team/demo", code=1).stdout, "")

        # A host alone is ambiguous here. Only the Git forge supports a nested namespace.
        error = self.cli("path", "https://forge.example/team/demo", code=1).stderr
        self.assertIn("one, two", error)
        self.assertIn("qualified slug", error)
        self.assertEqual(self.cli("path", "https://forge.example/team/sub/demo/-/issues/42").stdout,
                         f"{self.root / 'work/team/sub/demo/-/issues/42'}\n")

    def test_clone_compares_the_entire_transport_path(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "root": "root:work" if os.name == "posix" else "root",
            "forges": {"two": {"dir": "work", "type": "git", "host": "forge.example",
                               "aliases": ["work-ssh"]}},
        }))
        root = self.root / ("root:work" if os.name == "posix" else "root")
        repo = self.repo(root / "work/team/-/demo")
        for remote in ("git@forge.example:team/-/demo.git",
                       "ssh://deployer@work-ssh/team/-/demo.git",
                       "https://forge.example/team/-/demo.git"):
            with self.subTest(remote=remote):
                self.git(repo, "config", "remote.origin.url", remote)
                self.assertEqual(self.cli("clone", "two:team/-/demo").stdout, f"{repo}\n")
        self.git(repo, "config", "remote.origin.url",
                 "https://forge.example/team/-/demo/-/another/repo.git")
        self.assertEqual(self.cli("clone", "two:team/-/demo", code=1).stdout, "")

    def test_gitlab_clone_disambiguates_groups_named_like_configured_hosts(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({"forges": {
            "lab": {"dir": "lab", "type": "gitlab", "host": "lab.example:8443"},
        }}))
        self.tool("glab", """
test "$GITLAB_HOST" = lab.example:8443 || exit 99
if [ "$1" = --version ]; then
    test "$GLAB_CHECK_UPDATE" = false && test "$GLAB_SEND_TELEMETRY" = false || exit 98
    echo version >> calls
    echo "$GLAB_VERSION (fixture)"
    exit 0
fi
test "$1 $2" = "repo clone" || exit 97
echo "$3" >> calls
""")
        calls = self.root / "calls"
        # A hostname in glab's configuration can be a single label too.
        paths = ["gitlab.com/group/api", "work/group/web"]
        for version, prefix in [
            ("glab version 1.37.0", ""),
            ("Current glab version: 1.53.0", ""),
            ("glab 1.133.0", ""),
            ("glab 1.134.0", "lab.example:8443/"),
            ("glab 1.141.0+build", "lab.example:8443/"),
        ]:
            with self.subTest(version=version):
                self.env["GLAB_VERSION"] = version
                calls.unlink(missing_ok=True)
                self.cli("clone", *(f"lab:{path}" for path in paths))
                self.assertCountEqual(calls.read_text().splitlines(),
                                      ["version", *(prefix + path for path in paths)])
                calls.unlink()
        self.cli("clone", "lab:work/a", "lab:work/b")
        self.cli("clone", "--https", "lab:work/group/a", "lab:work/group/b")
        self.assertCountEqual(calls.read_text().splitlines(), [
            "work/a", "work/b", "https://lab.example:8443/work/group/a.git",
            "https://lab.example:8443/work/group/b.git",
        ])

    def test_gitlab_clone_requires_a_working_glab_before_resolving_a_nested_group(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({"forges": {
            "lab": {"dir": "lab", "type": "gitlab", "host": "lab.example"},
        }}))
        slug = "lab:work/group/app"
        path = self.env["PATH"]
        self.env["PATH"] = str(self.tools)
        self.assertIn("glab is not installed", self.cli("clone", slug, code=1).stderr)
        self.env["PATH"] = path
        self.tool("glab", """
if [ "$1" = --version ]; then echo "glab 1.141.0 (fixture)"; exit 42; fi
echo "$*" >> calls
""")
        self.assertIn("glab --version failed", self.cli("clone", slug, code=1).stderr)
        self.assertFalse((self.root / "calls").exists())
        self.assertFalse((self.root / "lab").exists())

    def test_gitlab_clone_uses_the_announced_url_for_dev_builds_and_hosts_that_look_like_schemes(self):
        self.tool("glab", r"""
test "$GITLAB_HOST" = "$EXPECTED_HOST" || exit 99
case "$*" in
    --version) echo "$GLAB_VERSION" ;;
    "config get git_protocol --host $EXPECTED_HOST") echo "$GLAB_GIT_PROTOCOL" ;;
    "api projects/$PROJECT --include")
        printf 'HTTP/2.0 200 OK\r\n\r\n'
        cat "$HOME/project" ;;
    "repo clone "*)
        echo "$3" >> "$HOME/clones"
        git init -q "$4" && git -C "$4" remote add origin "$3" ;;
    *) exit 98 ;;
esac
""")
        def announce(slug, **fields):
            self.env["PROJECT"] = quote(slug, safe="")
            (self.home / "project").write_text(json.dumps({"path_with_namespace": slug, **fields}))

        for host, version in (("git", "glab 1.141.0 (fixture)"), ("lab.example", "glab DEV ()")):
            self.env["GLAB_VERSION"] = version
            self.env["EXPECTED_HOST"] = f"{host}:8443"
            (self.root / "forgemap.config.json").write_text(json.dumps({"forges": {
                "lab": {"dir": "lab", "type": "gitlab", "host": f"{host}:8443"},
            }}))
            for protocol in ("ssh", "https"):
                with self.subTest(protocol=protocol, version=version):
                    self.env["GLAB_GIT_PROTOCOL"] = protocol
                    slug = f"work/group/{host}-{protocol}"
                    ssh = f"ssh://git@{host}:2222/{slug}.git"
                    web = f"https://{host}:8443/{slug}.git"
                    announce(slug, ssh_url_to_repo=ssh, http_url_to_repo=web)
                    self.cli("clone", f"lab:{slug}")
                    self.assertEqual(self.git(self.root / "lab" / slug, "remote", "get-url", "origin"),
                                     ssh if protocol == "ssh" else web)
        (self.home / "clones").unlink()
        slug = "work/group/invalid"
        for protocol, fields in [
            ("ssh", {"ssh_url_to_repo": f"ssh://git@elsewhere.example:2222/{slug}.git"}),
            ("ssh", {"ssh_url_to_repo": "ssh://git@lab.example:2222/work/group/other.git"}),
            ("ssh", {"http_url_to_repo": f"https://lab.example:8443/{slug}.git"}),
            ("https", {"http_url_to_repo": f"https://lab.example:9443/{slug}.git"}),
            ("https", {"http_url_to_repo": f"https://name@lab.example:8443/{slug}.git"}),
        ]:
            with self.subTest(fields=fields):
                announce(slug, **fields)
                self.env["GLAB_GIT_PROTOCOL"] = protocol
                failed = self.cli("clone", f"lab:{slug}", code=1)
                self.assertIn("did not announce a matching clone address", failed.stderr)
                self.assertFalse((self.home / "clones").exists())
        self.env["GLAB_GIT_PROTOCOL"] = "invalid"
        failed = self.cli("clone", "lab:work/group/invalid", code=1)
        self.assertIn("Invalid Git protocol from glab", failed.stderr)
        self.assertFalse((self.root / "lab/work/group/invalid").exists())

    def test_only_gitlab_web_input_shortens_page_links(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({"forges": {
            "lab": {"dir": "lab", "type": "gitlab", "host": "lab.example"},
            "plain": {"dir": "plain", "type": "git", "host": "git.example"},
        }}))
        page = "team/project/-/issues/42"
        lab = self.repo("lab/team/project", "git@lab.example:team/project.git")
        plain = self.repo(f"plain/{page}", f"https://git.example/{page}.git")
        self.assertEqual(self.cli("clone", f"https://lab.example/{page}").stdout, f"{lab}\n")
        self.assertEqual(self.cli("clone", f"https://git.example/{page}").stdout, f"{plain}\n")
        self.git(lab, "remote", "set-url", "origin", f"https://lab.example/{page}.git")
        self.assertEqual(self.cli("clone", f"https://lab.example/{page}", code=1).stdout, "")
        for scheme in ("ssh://git@lab.example/", "git@lab.example:"):
            self.assertEqual(self.cli("path", scheme + page).stdout, f"{self.root / 'lab' / page}\n")

    def test_single_clone_leaves_prompts_and_ssh_command_to_the_user(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "plain",
            "forges": {"plain": {"type": "git", "host": "git.example", "dir": "plain"}},
        }))
        del self.env["GIT_TERMINAL_PROMPT"]
        self.repo("served")
        # Real Git starts the transport; the double answers with a local repository.
        for name in ("ssh", "my-ssh"):
            self.tool(name, f"""echo "${{0##*/}}|$GIT_TERMINAL_PROMPT|$*" >> calls
exec git-upload-pack '{self.root}/served'""")
        self.env["PATH"] += os.pathsep + self.git(self.root, "--exec-path")
        self.cli("clone", "team/one")
        self.env["GIT_SSH_COMMAND"] = "my-ssh -i work"
        self.cli("clone", "team/two")
        # Git first probes an unfamiliar SSH command for its option style.
        default, *_, custom = (self.root / "calls").read_text().splitlines()
        self.assertRegex(default, r"^ssh\|\|")
        self.assertNotIn("BatchMode", default)
        self.assertRegex(custom, r"^my-ssh\|\|-i work ")

    @unittest.skipIf(WINDOWS, "a Windows path cannot hold arbitrary bytes")
    def test_single_clone_preserves_checkout_path_bytes(self):
        parent = self.root / os.fsdecode(b"root-\xff")
        parent.mkdir()
        self.cli("config", "init", cwd=parent)
        repo = self.repo(parent / "comGithub/team/present", "https://github.com/team/present")
        result = subprocess.run(
            [os.environ["FORGEMAP_FIXTURE_BINARY"], "clone", "team/present"],
            env=self.env, cwd=parent, capture_output=True, timeout=30,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, os.fsencode(repo) + b"\n")

    def test_shell_clone_enters_one_checkout_and_preserves_batch_and_path(self):
        config = self.root / "custom.json"
        root_name = "my\nrepos:work" if os.name == "posix" else "my repos"
        config.write_text(json.dumps({"root": root_name}))
        self.link_forgemap()
        self.tool(
            "gh",
            'git init -q "$4" && git -C "$4" remote add origin "https://github.com/${3}.git"',
        )
        for shell in ("bash", "zsh", "fish"):
            executable = find_shell(shell)
            if not executable:
                continue
            with self.subTest(shell=shell):
                wrapper = self.cli("shell-init", shell, "--name", "fm").stdout
                script = PWD + wrapper + f"""
fm clone --config custom.json team/{shell} || exit 1
pwd
builtin cd "$HOME/.." || exit 1
fm clone team/{shell} --config=custom.json || exit 1
pwd
builtin cd "$HOME/.." || exit 1
fm clone team/{shell} team/two --config custom.json || exit 1
pwd
fm path --config custom.json team/{shell} || exit 1
pwd
"""
                out = subprocess.run(
                    [executable, "-c", script], env=self.env, cwd=self.root, capture_output=True,
                    text=True, timeout=30,
                )
                self.assertEqual(out.returncode, 0, out.stderr)
                one = str(self.root / root_name / f"comGithub/team/{shell}")
                self.assertEqual(
                    out.stdout, "\n".join([one, one, str(self.root), one, str(self.root), ""])
                )

    def test_clone_never_enters_a_different_or_missing_checkout(self):
        self.cli("config", "init")
        repo = self.repo("comGithub/team/present", "https://github.com/wrong/present.git")
        self.link_forgemap()
        wrapper = self.cli("shell-init", "bash", "--name", "fm").stdout
        for origin in (
            "https://github.com/wrong/present.git",
            "https://github.com/team/present/-/another/repo.git",
            r"https://github.com/team/present\-\another/repo.git",
            "https://other.example/team/present.git",
            "team/present",
        ):
            self.git(repo, "remote", "set-url", "origin", origin)
            out = subprocess.run(
                [BASH, "-c", PWD + wrapper + "\nfm clone team/present; pwd"],
                env=self.env, cwd=self.root, capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(out.stdout, f"{self.root}\n")
        self.git(repo, "remote", "remove", "origin")
        self.assertEqual(self.cli("clone", "team/present", code=1).stdout, "")
        (self.root / "comGithub/team/plain").mkdir()
        self.assertEqual(self.cli("clone", "team/plain", code=1).stdout, "")

    def test_ssh_alias_resolves_only_for_ssh(self):
        config = self.root / "forgemap.config.json"
        config.write_text(json.dumps({"forges": {
            "work": {"dir": "lab", "type": "gitlab", "host": "git.example:8443",
                     "aliases": ["git-work"]},
        }}))
        for slug in ["git@GIT-WORK:group/sub/tool.git", "ssh://git@git-work:2222/group/sub/tool.git",
                     "git-work:group/sub/tool.git", "deployer@GIT-work:group/sub/tool.git"]:
            self.assertEqual(self.cli("path", slug).stdout.strip(), str(self.root / "lab/group/sub/tool"))
        self.cli("path", "https://git-work/group/sub/tool", code=1)

    def test_alias_clone_overrides_https_and_keeps_canonical_api_host(self):
        config = self.root / "forgemap.config.json"
        config.write_text(json.dumps({"protocol": "https", "forges": {
            "work": {"dir": "lab", "type": "gitlab", "host": "git.example:8443",
                     "aliases": ["git-work"]},
            "hub": {"dir": "hub", "type": "github", "host": "GitHub.COM:443",
                    "aliases": ["gh-work"]},
        }}))
        self.tool("glab", """
test "$GITLAB_HOST" = git.example:8443 && test "$1 $2" = "repo clone" || exit 1
# glab treats bare SCP syntax as a project path. Only an explicit URL
# (or the special git@ form) reaches Git clone without a project lookup.
case "$3" in ssh://*|git@*:*) ;; *) exit 1 ;; esac
git ls-remote --get-url "$3" > "$HOME/glab-transport"
git init -q "$4" && git -C "$4" remote add origin "$3"
""")
        self.cli("clone", "ssh://work@git-work:2222/group/tool.git")
        local = self.root / "lab/group/tool"
        self.assertEqual(self.git(local, "config", "remote.origin.url"),
                         "ssh://work@git-work:2222/group/tool.git")
        self.assertIn("--https", self.cli("clone", "--https", "git@git-work:group/tool", code=1).stderr)
        self.tool("gh", """
test "$GH_HOST" = GitHub.COM:443 && test "$3" = https://github.com/acme/cli.git || exit 1
git ls-remote --get-url "$3" > "$HOME/transport"
git init -q "$4" && git -C "$4" remote add origin "$3"
""")
        self.cli("clone", "git-work:group/bare")
        self.assertEqual((self.home / "glab-transport").read_text().strip(), "git-work:group/bare.git")
        self.assertEqual(self.git(self.root / "lab/group/bare", "config", "remote.origin.url"),
                         "git-work:group/bare.git")
        self.cli("clone", "deployer@git-work:group/custom")
        self.assertEqual((self.home / "glab-transport").read_text().strip(),
                         "deployer@git-work:group/custom.git")
        self.assertEqual(self.git(self.root / "lab/group/custom", "config", "remote.origin.url"),
                         "deployer@git-work:group/custom.git")
        self.cli("clone", "git@gh-work:acme/cli")
        self.assertEqual((self.home / "transport").read_text().strip(), "git@gh-work:acme/cli.git")
        self.assertEqual(self.git(self.root / "hub/acme/cli", "config", "remote.origin.url"),
                         "git@gh-work:acme/cli.git")

    def test_alias_collision_names_both_forges(self):
        path = self.root / "forgemap.config.json"
        for other in [
            {"host": "other.example", "aliases": ["LAB-work"]},
            {"host": "LAB-work:8443"},
        ]:
            path.write_text(json.dumps({"forges": {
                "team": {"dir": "lab", "type": "gitlab", "host": "git.example",
                         "aliases": ["lab-work"]},
                "personal": {"dir": "own", "type": "git", **other},
            }}))
            error = self.cli("config", "show", code=1).stderr
            self.assertIn("team", error)
            self.assertIn("personal", error)

        # Editing the canonical host must catch a conflict before persisting it.
        other = {"type": "git", "host": "other.example", "dir": "own"}
        data = {"forges": {"team": {"dir": "lab", "type": "git", "host": "git.example",
                                    "aliases": ["git-work"]}, "personal": other}}
        path.write_text(json.dumps(data))
        self.cli("forge", "edit", "personal", "--host", "git-work:8443", code=1)
        self.assertEqual(json.loads(path.read_text()), data)
        data["forges"]["team"]["aliases"] = ["git-work/extra"]
        path.write_text(json.dumps(data))
        self.assertIn("Invalid SSH host alias", self.cli("config", "show", code=1).stderr)

    def test_import_and_move_recognise_configured_alias_origins(self):
        tree = self.root / "collection"
        alias = "deployer@GIT-work:group/one.git"
        repo = self.repo("collection/lab/old/one", alias)
        self.repo("collection/lab/group/two", "https://git.example:8443/group/two")
        self.repo("collection/lab/group/three", "https://git-work/group/three")
        config = tree / "forgemap.config.json"
        config.write_text(json.dumps({"defaultForge": "work", "forges": {
            "work": {"dir": "lab", "type": "gitlab", "host": "git.example:8443",
                     "aliases": ["git-work"]},
        }}))
        report = json.loads(self.cli("import", tree, "--format", "json", "--no-remote-check").stdout)
        findings = {r["repo"]: {v["kind"] for v in r["findings"]} for r in report["repos"]}
        self.assertNotIn("host-unmatched", findings["one"])
        self.assertNotIn("host-unmatched", findings["two"])
        self.assertIn("host-unmatched", findings["three"])
        self.assertEqual(list(report["derived"]["forges"]), ["work"])
        self.assertEqual(list(json.loads(config.read_text())["forges"]), ["work"])
        output = self.root / "output"
        output.mkdir()
        (output / "forgemap.config.yaml").write_text("forges: {}\n")
        self.cli("import", tree, "--format", "json", "--no-remote-check", "--out", output)
        saved = json.loads(self.cli("config", "show", cwd=output).stdout)["config"]
        self.assertEqual(saved["forges"]["work"]["aliases"], ["git-work"])
        self.cli("move", "--no-remote-check", cwd=repo)
        self.assertEqual(self.git(tree / "lab/group/one", "remote", "get-url", "origin"), alias)
        self.tool("glab", 'test "$GITLAB_HOST" = git.example:8443')
        checks = json.loads(self.cli("validate", "--json", cwd=tree).stdout)["checks"]
        drift = [c["message"] for c in checks if c["name"] == "origin layout"]
        self.assertEqual(len(drift), 1)
        self.assertIn(str(Path("lab/group/three")), drift[0])


    def test_import_rejects_conflicting_destination_forges_before_writing(self):
        tree = self.root / "collection"
        self.repo("collection/lab/group/tool", "build-box:group/tool.git")
        (tree / "forgemap.config.json").write_text(json.dumps({"forges": {
            "lab": {"dir": "lab", "type": "git", "host": "lab.example", "aliases": ["build-box"]},
        }}))
        destinations = {
            "json": b'{ "forges": {"other": {"dir":"own","type":"git","host":"other.example",'
                    b'"aliases":["BUILD-box"]}} }\n',
            "yaml": b"# keep this comment\nforges:\n  other:\n    dir: own\n"
                    b"    type: git\n    host: BUILD-box:8443\n",
        }
        for ext, original in destinations.items():
            with self.subTest(ext=ext):
                out = self.root / ext
                out.mkdir()
                config = out / f"forgemap.config.{ext}"
                config.write_bytes(original)
                error = self.cli("import", tree, "--out", out, "--no-remote-check", code=1).stderr
                self.assertIn("lab", error)
                self.assertIn("other", error)
                self.assertEqual(config.read_bytes(), original)

        # An unconfigured source directory can infer a host that conflicts
        # with a configured forge's alias even without merging destinations.
        self.repo("collection/inferred/group/tool", "git@BUILD-box:group/tool.git")
        out = self.root / "replacement"
        out.mkdir()
        config = out / "forgemap.config.yaml"
        error = self.cli("import", tree, "--out", out, "--no-remote-check", code=1).stderr
        self.assertIn("lab", error)
        self.assertIn("inferred", error)
        self.assertFalse(config.exists())
        original = b"# existing destination\nforges: {}\n"
        config.write_bytes(original)
        self.cli("import", tree, "--out", out, "--no-remote-check", "--force", code=1)
        self.assertEqual(config.read_bytes(), original)

    def test_import_keeps_profile_definitions_with_alias_forges(self):
        tree = self.root / "collection"
        self.repo("collection/lab/group/tool", "build-box:group/tool.git")
        source = tree / "forgemap.config.json"
        source.write_text(json.dumps({
            "profiles": {p: {"user.name": p} for p in ("Default", "Team", "Unrelated")},
            "forges": {"lab": {"dir": "lab", "type": "git", "host": "git.example",
                               "aliases": ["build-box"], "profile": "Default",
                               "namespaces": {"group": {"profile": "Team"}}}},
        }))
        for existing in (False, True):
            output = self.root / ("augment" if existing else "new")
            output.mkdir()
            if existing:
                (output / "forgemap.config.yaml").write_text(
                    "forges: {}\nprofiles:\n  Default:\n    user.name: Existing\n"
                )
            self.cli("import", tree, "--out", output, "--no-remote-check")
            saved = json.loads(self.cli("config", "show", cwd=output).stdout)["config"]
            self.assertEqual(saved["profiles"], {
                "Default": {"user.name": "Existing" if existing else "Default"},
                "Team": {"user.name": "Team"},
            })
            self.cli("profile", "apply", "--yes", cwd=output)
        data = json.loads(source.read_text())
        del data["profiles"]["Team"]
        source.write_text(json.dumps(data))
        bad = self.root / "bad"
        failure = self.cli("import", tree, "--out", bad, "--no-remote-check", code=1)
        self.assertIn("Unknown profile Team", failure.stderr)
        self.assertFalse((bad / "forgemap.config.yaml").exists())

    def test_git_profile_recognises_ssh_alias_on_an_external_checkout(self):
        config = self.root / "forgemap.config.json"
        config.write_text(json.dumps({"profiles": {"team": {"user.name": "Team"}},
            "defaultForge": "lab", "forges": {"lab": {"dir": "managed", "type": "git",
            "host": "git.example", "aliases": ["git-work"], "profile": "team"}}}))
        outside = self.repo("external", "git@GIT-Work:group/tool.git")
        self.cli("profile", "apply", "--yes")
        self.assertEqual(self.git(outside, "config", "user.name"), "Team")
        self.assertIn("team", self.cli("profile", "show", cwd=outside).stdout)

    def test_clone_discovery_requires_a_picker_or_explicit_batch_consent(self):
        (self.root / "forgemap.config.json").write_text("{}")
        self.tool("gh", "touch listed; exit 1")
        self.assertIn("--all", self.cli("clone", code=1).stderr)
        self.assertIn("--yes", self.cli("clone", "--all", code=1).stderr)
        self.assertFalse((self.root / "listed").exists())

    def test_clone_discovers_paginated_repositories_missing_from_the_layout(self):
        config = {
            "defaultForge": "hub",
            "forges": {
                "hub": {"type": "github", "host": "hub.example", "dir": "github"},
                "lab": {"type": "gitlab", "host": "lab.example", "dir": "gitlab"},
                "plain": {"type": "git", "host": "git.example", "dir": "git"},
            },
        }
        (self.root / "forgemap.config.json").write_text(json.dumps(config))
        self.repo("github/team/here")
        self.tool(
            "gh",
            """test "$GH_HOST" = hub.example || exit 1
if [ "$1" = api ]; then
  case "$*" in
    "api user/repos?per_page=100 --include")
      printf 'HTTP/2.0 200 OK\\nLink: <https://hub.example/user/repos?per_page=100&page=2>; rel="next", <https://hub.example/user/repos?per_page=100&page=3>; rel="last"\\r\\n\\r\\n'
      echo '[{"full_name":"team/here","archived":false,"fork":false}]' ;;
    "api user/repos?per_page=100&page=2")
      echo '[{"full_name":"team/old","archived":true,"fork":false}]' ;;
    "api user/repos?per_page=100&page=3")
      test ! -e broken || { echo "page 3 failed" >&2; exit 1; }
      echo '[{"full_name":"team/core","archived":false,"fork":true}]' ;;
    *) exit 1 ;;
  esac
else
  echo "$3" >> cloned
fi""",
        )
        self.tool(
            "glab",
            """test "$GITLAB_HOST" = lab.example || exit 1
if [ "$1" = --version ]; then
  echo 'glab 1.133.0 (fixture)'
elif [ "$1" = api ]; then
  case "$*" in *membership=true*) ;; *) exit 1 ;; esac
  case "$*" in *--paginate*) ;; *) exit 1 ;; esac
  echo '[{"path_with_namespace":"group/sub/new","archived":false}]'
else
  echo "$3" >> cloned
fi""",
        )
        result = self.cli("clone", "--all", "--yes")
        self.assertEqual(result.stdout, "")
        self.assertIn("2", result.stderr)
        self.assertIn("hub:team/core (fork)", result.stderr)
        self.assertCountEqual(
            (self.root / "cloned").read_text().splitlines(),
            ["team/core", "group/sub/new"],
        )
        (self.root / "cloned").unlink()
        result = self.cli(
            "clone",
            "--forge",
            "hub",
            "--filter",
            "old",
            "--archived",
            "--no-forks",
            "--all",
            "--yes",
        )
        self.assertEqual(result.stdout, "")
        self.assertEqual((self.root / "cloned").read_text().splitlines(), ["team/old"])
        (self.root / "cloned").unlink()
        self.cli(
            "clone", "--forge", "lab", "--namespace", "group/sub", "--all", "--yes"
        )
        self.assertEqual(
            (self.root / "cloned").read_text().splitlines(), ["group/sub/new"]
        )
        (self.root / "cloned").unlink()
        self.cli("clone", "--namespace", "team", "--no-forks", "--all", "--yes")
        self.assertFalse((self.root / "cloned").exists())
        both = self.cli("clone", "--list", "--namespace", "TEAM", "--namespace", "group/sub")
        self.assertEqual(both.stdout.splitlines(), ["hub:team/core", "lab:group/sub/new"])
        (self.root / "broken").touch()
        out = self.cli("clone", "--list", "--forge", "hub", code=1)
        self.assertIn("page 3 failed", out.stderr)
        self.assertEqual(out.stdout, "")

    def test_github_discovery_handles_a_next_link_without_a_last_page(self):
        (self.root / "forgemap.config.json").write_text("{}")
        self.tool("gh", r"""
test "$GH_HOST" = github.com || exit 1
case "$*" in
  "api user/repos?per_page=100&affiliation=owner --include")
    printf 'HTTP/2.0 200 OK\nLink: <https://api.github.com/user/repos?page=2&per_page=100&affiliation=owner>; rel="next"\r\n\r\n'
    echo '[{"full_name":"me/one","archived":false}]' ;;
  "api user/repos?per_page=100&affiliation=owner&page=2 --paginate")
    echo '[{"full_name":"me/two","archived":false}]'
    test ! -e broken || { echo "page 3 failed" >&2; exit 1; }
    echo '[{"full_name":"me/three","archived":false}]' ;;
  *) exit 9 ;;
esac
""")
        args = ("clone", "--owned", "--list", "--forge", "github", "--format=json")
        self.assertEqual(json.loads(self.cli(*args).stdout),
                         ["github:me/one", "github:me/two", "github:me/three"])
        (self.root / "broken").touch()
        failed = self.cli(*args, code=1)
        self.assertEqual(failed.stdout, "")
        self.assertIn("page 3 failed", failed.stderr)

    def test_gitlab_discovery_filters_projects_on_the_server_and_checks_the_result(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "lab",
            "forges": {"lab": {"type": "gitlab", "host": "lab.example:8443", "dir": "lab"}},
        }))
        self.tool("glab", """
test "$GITLAB_HOST" = lab.example:8443 && test "$1" = api || exit 9
if [ "$2" = user ]; then echo '{"username":"me"}'; exit; fi
test "$3" = --paginate || exit 8
echo "$2" >> "$HOME/listings"
echo '[{"path_with_namespace":"me/app","archived":false},{"path_with_namespace":"me/old","archived":true}]'
echo '[{"path_with_namespace":"team/app","archived":false}]'
""")
        def listed(*flags):
            return self.cli("clone", "--list", *flags).stdout.splitlines()

        self.assertEqual(listed(), ["lab:me/app", "lab:team/app"])
        self.assertEqual(listed("--owned"), ["lab:me/app"])
        self.assertEqual(listed("--owned", "--archived"), ["lab:me/app", "lab:me/old"])
        self.assertEqual(listed("--archived"), ["lab:me/app", "lab:me/old", "lab:team/app"])
        base = "projects?per_page=100&membership=true"
        self.assertEqual((self.home / "listings").read_text().splitlines(), [
            base + "&archived=false", base + "&owned=true&archived=false", base + "&owned=true", base,
        ])

    def test_discovery_compares_repository_names_within_each_forge(self):
        forges = {
            "first": {"type": "github", "host": "hub.example", "dir": "first"},
            "second": {"type": "github", "host": "hub.example", "dir": "second"},
            "lab": {"type": "gitlab", "host": "lab.example", "dir": "lab"},
        }
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "first", "forges": forges,
        }))
        self.repo("first/team/api", "https://hub.example/Team/API.git")
        self.repo("lab/team/api", "https://lab.example/team/api.git")
        self.repo("lab/team/sub/tool")
        self.tool("gh", """if [ "$1" = api ]; then
  printf 'HTTP/2.0 200 OK\\r\\n\\r\\n'
  echo '[{"full_name":"Team/API","archived":false},{"full_name":"TEAM/api","archived":false}]'
else
  echo "$4" >> cloned
fi""")
        self.tool("glab", """if [ "$1" = api ]; then
  echo '[{"path_with_namespace":"Team/API","archived":false},{"path_with_namespace":"team/sub/tool","archived":false}]'
else
  echo "$4" >> cloned
fi""")
        out = self.cli("clone", "--forge", "first", "--all", "--yes")
        self.assertIn("0 uncloned repositories", out.stderr)
        self.assertFalse((self.root / "cloned").exists())
        self.cli("clone", "--all", "--yes")
        self.assertEqual((self.root / "cloned").read_text().splitlines(), [
            str(self.root / "second/Team/API"),
        ])

    def test_discovery_refuses_nested_destinations_and_continues(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "lab",
            "forges": {"lab": {"type": "gitlab", "host": "lab.example", "dir": "managed"}},
        }))
        parent = self.repo("managed/group/moved", "https://lab.example/group/moved.git")
        slugs = ["group/moved/service", "group/new", "group/new/service", "group/safe"]
        entries = [{"path_with_namespace": slug, "archived": False} for slug in slugs]
        self.tool("glab", f"""if [ "$1" = api ]; then
  echo '{json.dumps(entries)}'
else
  echo "$3" >> cloned
  git init -q "$4"
fi""")
        out = self.cli("clone", "--all", "--yes", code=1)
        self.assertCountEqual((self.root / "cloned").read_text().splitlines(), ["group/new", "group/safe"])
        for ancestor in [parent, self.root / "managed/group/new"]:
            self.assertIn(str(ancestor / "service"), out.stderr)
            self.assertIn(str(ancestor), out.stderr)
            self.assertFalse((ancestor / "service").exists())
            self.assertEqual(self.git(ancestor, "status", "--porcelain"), "")

    def test_discovery_rejects_paths_hidden_from_the_layout_scan(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "lab",
            "forges": {"lab": {"type": "gitlab", "host": "lab.example", "dir": "managed"}},
        }))
        base = self.root / "managed"
        physical = self.root / "storage/physical"
        physical.mkdir(parents=True)
        base.symlink_to(physical.parent, target_is_directory=True)
        (base / "linked").symlink_to(physical, target_is_directory=True)
        self.repo("storage/actual/repo")
        (physical / "alias").symlink_to(base / "actual/repo", target_is_directory=True)
        entries = [
            {"path_with_namespace": slug, "archived": False}
            for slug in ["linked/team/service", "physical/alias", "physical/ok"]
        ]
        self.tool("glab", f"""if [ "$1" = api ]; then
  echo '{json.dumps(entries)}'
else
  echo "$3" >> cloned
  git init -q "$4"
fi""")
        out = self.cli("clone", "--all", "--yes", code=1)
        self.assertIn(str(base / "linked/team/service"), out.stderr)
        self.assertIn(str(base / "physical/alias"), out.stderr)
        self.assertEqual((self.root / "cloned").read_text().splitlines(), ["physical/ok"])
        self.assertFalse((physical / "team").exists())
        self.assertEqual(set(self.cli("list", "--format", "slug").stdout.splitlines()),
                         {"actual/repo", "physical/ok"})

    def test_clone_discovery_continues_after_listing_and_clone_failures(self):
        (self.root / "forgemap.config.json").write_text(
            json.dumps(
                {
                    "defaultForge": "lab",
                    "forges": {
                        "lab": {
                            "type": "gitlab",
                            "host": "lab.example",
                            "dir": "gitlab",
                        },
                        "hub": {
                            "type": "github",
                            "host": "hub.example",
                            "dir": "github",
                        },
                        "plain": {"type": "git", "host": "git.example", "dir": "git"},
                    },
                }
            )
        )
        self.tool("glab", "echo '403 forbidden' >&2; exit 1")
        self.tool(
            "gh",
            """if [ "$1" = api ]; then
  case "$*" in *affiliation=owner*) ;; *) exit 1 ;; esac
  printf 'HTTP/2.0 200 OK\\r\\n\\r\\n'
  echo '[{"full_name":"me/fail","archived":false},{"full_name":"me/ok","archived":false}]'
else
  echo "$3" >> cloned
  test "$3" = me/ok
fi""",
        )
        out = self.cli("clone", "--owned", "--all", "--yes", code=1)
        self.assertIn("lab", out.stderr)
        self.assertIn("403 forbidden", out.stderr)
        self.assertIn("glab auth login --hostname lab.example", out.stderr)
        self.assertIn("1 clone(s) failed", out.stderr)
        self.assertIn("me/fail", out.stderr)
        self.assertCountEqual(
            (self.root / "cloned").read_text().splitlines(), ["me/fail", "me/ok"]
        )
        self.assertIn(
            "403 forbidden",
            self.cli("clone", "--all", "--yes", "--forge", "lab", code=1).stderr,
        )
        self.assertIn(
            "does not support",
            self.cli("clone", "--all", "--yes", "--forge", "plain", code=1).stderr,
        )
        self.assertIn(
            "Unknown forge",
            self.cli("clone", "--all", "--yes", "--forge", "unknown", code=1).stderr,
        )
        self.tool(
            "glab",
            """if [ "$1" = api ]; then
  case "$*" in
    *" user") echo '{"username":"me"}';;
    *) echo '[{"path_with_namespace":"group/pkg","archived":false},{"path_with_namespace":"me/tool","archived":false}]';;
  esac
else
  echo "$3" >> cloned
fi""",
        )
        self.cli("clone", "--forge", "lab", "--owned", "--all", "--yes")
        self.assertEqual((self.root / "cloned").read_text().splitlines()[-1], "me/tool")
        self.assertNotIn("group/pkg", (self.root / "cloned").read_text())

    @unittest.skipIf(WINDOWS, "needs a Unix terminal")
    def test_clone_picker_marks_forks_and_keeps_paths_off_stdout(self):
        import pty
        import select
        import termios
        import time

        (self.root / "forgemap.config.json").write_text("{}")
        self.tool(
            "gh",
            """if [ "$1" = api ]; then
  printf 'HTTP/2.0 200 OK\\r\\n\\r\\n'
  echo '[{"full_name":"team/fork","archived":false,"fork":true},{"full_name":"team/original","archived":false,"fork":false}]'
else
  echo "$3" >> cloned
fi""",
        )

        def respond(args, prompt, answer):
            master, slave = pty.openpty()
            self.addCleanup(os.close, master)
            termios.tcsetwinsize(slave, (32, 100))
            with subprocess.Popen(
                [os.environ["FORGEMAP_FIXTURE_BINARY"], "clone", *args],
                cwd=self.root,
                env={**self.env, "TERM": "xterm"},
                stdin=slave,
                stderr=slave,
                stdout=subprocess.PIPE,
            ) as process:
                os.close(slave)
                transcript = bytearray()
                deadline = time.monotonic() + 8
                try:
                    while prompt not in transcript and time.monotonic() < deadline:
                        if select.select([master], [], [], 0.1)[0]:
                            try:
                                transcript.extend(os.read(master, 8192))
                            except OSError:
                                break
                    self.assertIn(prompt, transcript)
                    os.write(master, answer)
                    stdout, _ = process.communicate(timeout=5)
                    self.assertEqual((process.returncode, stdout), (0, b""))
                finally:
                    if process.poll() is None:
                        process.kill()

        # Selecting one discovery result never triggers the shell's single-slug cd.
        respond([], b"(fork)", b" \r")
        self.assertEqual((self.root / "cloned").read_text().splitlines(), ["team/fork"])
        (self.root / "cloned").unlink()
        respond(["--all"], b"Clone 2", b"n")
        self.assertFalse((self.root / "cloned").exists())
        respond(["--all"], b"Clone 2", b"y")
        self.assertCountEqual(
            (self.root / "cloned").read_text().splitlines(),
            ["team/fork", "team/original"],
        )

    def test_clone_discovery_recognizes_private_upstream_forks_and_blocked_destinations(
        self,
    ):
        (self.root / "forgemap.config.json").write_text(
            json.dumps(
                {
                    "defaultForge": "lab",
                    "forges": {
                        "lab": {"type": "gitlab", "host": "lab.example", "dir": "lab"}
                    },
                }
            )
        )
        (self.root / "lab/me/occupied").mkdir(parents=True)
        self.tool(
            "glab",
            """if [ "$1" = api ]; then
  echo '[{"path_with_namespace":"me/fork","archived":false,"mr_default_target_self":false},{"path_with_namespace":"me/occupied","archived":false},{"path_with_namespace":"me/ok","archived":false}]'
else
  echo "$3" >> cloned
fi""",
        )
        out = self.cli("clone", "--all", "--yes", "--no-forks", code=1)
        self.assertIn("occupied", out.stderr)
        self.assertEqual((self.root / "cloned").read_text().splitlines(), ["me/ok"])
        self.assertTrue((self.root / "lab/me/occupied").is_dir())

    def test_batch_clone_continues_after_adapter_failure_and_skips_existing_repos(self):
        config = self.root / "forgemap.config.json"
        config.write_text(
            json.dumps(
                {
                    "forges": {
                        "hub": {"type": "github", "host": "github.com", "dir": "github"},
                        "plain": {"type": "git", "host": "code.example:8443", "dir": "git"},
                        "cb": {"type": "codeberg", "host": "codeberg.org", "dir": "cb"},
                    }
                }
            )
        )
        (self.root / "github/team/present/.git").mkdir(parents=True)
        self.tool("gh", 'echo "$*" >> "$HOME/gh-args"; exit 1')
        self.tool(
            "git",
            'if [ "$1" != clone ]; then command -p git "$@"; exit $?; fi\n'
            'echo "$*" >> "$HOME/git-args"\n'
            'command -p git init -q "$3" && command -p git -C "$3" remote add origin "$2"',
        )
        result = self.cli(
            "clone",
            "hub:team/present",
            "hub:team/missing",
            "cb:team/tool",
            "plain:team/tool",
            code=1,
        )
        self.assertIn("Already cloned", result.stderr)
        self.assertIn("2 clone(s) failed", result.stderr)
        self.assertIn("Use type: git", result.stderr)
        self.assertEqual(
            (self.home / "gh-args").read_text().splitlines(),
            [f"repo clone team/missing {self.root / 'github/team/missing'}"],
        )
        self.assertEqual(
            (self.home / "git-args").read_text().strip(),
            f"clone git@code.example:team/tool.git {self.root / 'git/team/tool'}",
        )
        self.cli("clone", "--https", "plain:team/https")
        self.cli("clone", "--ssh", "hub:team/ssh", code=1)
        self.assertIn(
            "https://code.example:8443/team/https.git", (self.home / "git-args").read_text()
        )
        self.assertIn("git@github.com:team/ssh.git", (self.home / "gh-args").read_text())

    def test_batch_clone_limits_parallel_workers(self):
        (self.root / "forgemap.config.json").write_text("{}")
        (self.root / "active").mkdir()
        slugs = [f"team/r{i}" for i in range(6)]
        entries = [{"full_name": slug, "archived": False} for slug in slugs]
        self.tool("gh", f"""if [ "$1" = api ]; then printf 'HTTP/2.0 200 OK\\r\\n\\r\\n'; echo '{json.dumps(entries)}'; exit; fi
mkdir "active/$$"
sleep 0.2
ls active | wc -l >> peaks
sleep 0.2
git init -q "$4"
rmdir "active/$$" """)
        for args, limit in (
            (slugs, 4),
            (["--all", "--yes"], 4),
            ([*slugs, "--concurrency", "2"], 2),
            ([*slugs, "--sequential", "--concurrency", "3"], 1),
        ):
            with self.subTest(args=args):
                self.assertEqual(self.cli("clone", *args).stdout, "")
                peaks = [int(n) for n in (self.root / "peaks").read_text().split()]
                self.assertEqual((len(peaks), max(peaks)), (6, limit))
                (self.root / "peaks").unlink()
                remove_tree(self.root / "comGithub")
        self.cli("clone", *slugs, "--concurrency", "many", code=1)
        self.assertFalse((self.root / "comGithub").exists())

    def test_parallel_clone_reports_in_input_order_and_keeps_output_together(self):
        (self.root / "forgemap.config.json").write_text("{}")
        self.tool("gh", """echo "first from $3" >&2
case "$3" in */slow) sleep 0.5 ;; *) sleep 0.1 ;; esac
echo "second from $3" >&2
[ "$3" != team/broken ] || exit 1
git init -q "$4" && git -C "$4" remote add origin "https://github.com/$3.git" """)
        out = self.cli(
            "clone", "team/slow", "team/broken", "team/quick", "--format=json", code=1
        )
        slow, broken, quick = json.loads(out.stdout)
        path = self.root / "comGithub/team"
        self.assertEqual(slow, {"slug": "github:team/slow", "path": str(path / "slow")})
        self.assertEqual(broken, {"index": 1, "error": "Clone failed"})
        self.assertEqual(quick, {"slug": "github:team/quick", "path": str(path / "quick")})
        for name in ("slow", "broken", "quick"):
            slug = f"github:team/{name}"
            self.assertIn(
                f"{slug}: first from team/{name}\n{slug}: second from team/{name}\n", out.stderr
            )
        self.assertIn("github:team/broken: Clone failed\n", out.stderr)
        self.assertIn("1 clone(s) failed", out.stderr)

    def test_parallel_clone_keeps_overlapping_destinations_in_input_order(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "lab",
            "forges": {
                "hub": {"type": "github", "host": "hub.example", "dir": "hub"},
                "lab": {"type": "gitlab", "host": "lab.example", "dir": "lab"},
            },
        }))
        for name in ("gh", "glab"):
            self.tool(name, 'echo "$3" >> cloned; sleep 0.2; git init -q "$4"')
        out = self.cli(
            "clone", "hub:Team/API", "group/app", "hub:team/api", "group/app/nested",
            "group/app-two", "group/app", code=1,
        )
        self.assertEqual(
            sorted((self.root / "cloned").read_text().splitlines()),
            ["Team/API", "group/app", "group/app-two"],
        )
        self.assertEqual(out.stderr.count("Already cloned at"), 2)
        self.assertIn("inside existing checkout", out.stderr)
        self.assertIn("1 clone(s) failed", out.stderr)

    def test_parallel_clone_refuses_prompts_that_other_clones_allow(self):
        forges = {
            "hub": {"type": "github", "host": "hub.example", "dir": "hub"},
            "lab": {"type": "gitlab", "host": "lab.example", "dir": "lab"},
            "plain": {"type": "git", "host": "git.example", "dir": "plain"},
        }
        (self.root / "forgemap.config.json").write_text(json.dumps({"forges": forges}))
        del self.env["GIT_TERMINAL_PROMPT"]
        # A child that asks on the terminal unless it was told not to.
        ask = """for dest; do :; done
if [ -n "$GIT_TERMINAL_PROMPT$GH_PROMPT_DISABLED$GLAB_NO_PROMPT$NO_PROMPT" ]; then
  echo "${0##*/} $GIT_TERMINAL_PROMPT $GH_PROMPT_DISABLED $GLAB_NO_PROMPT $NO_PROMPT" >> refused
fi
if ! read -r answer; then
  echo "fatal: could not read Username for 'https://host': terminal prompts disabled" >&2
  exit 128
fi
echo "$answer" >> answers
command -p git init -q "$dest" """
        for name in ("gh", "glab", "git"):
            self.tool(name, ask)

        def clone(*args):
            return subprocess.run(
                [os.environ["FORGEMAP_FIXTURE_BINARY"], "clone", *args],
                env=self.env, cwd=self.root, input="yes\nyes\nyes\n",
                capture_output=True, text=True, timeout=30,
            )

        slugs = ["hub:team/a", "lab:team/b", "plain:team/c"]
        out = clone(*slugs)
        self.assertEqual(out.returncode, 1)
        for slug in slugs:
            self.assertRegex(out.stderr, rf"(?m)^{slug}: Clone failed.*--sequential")
        self.assertEqual(
            sorted((self.root / "refused").read_text().splitlines()),
            ["gh 0 1 1 1", "git 0 1 1 1", "glab 0 1 1 1"],
        )
        self.assertFalse((self.root / "answers").exists())
        (self.root / "refused").unlink()

        # The shell double reads one line at a time, so each clone gets its own answer.
        out = clone(*slugs, "--sequential")
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual((self.root / "answers").read_text(), "yes\n" * 3)
        self.assertFalse((self.root / "refused").exists())

    def test_clone_ssh_command_follows_the_user_and_the_prompt_mode(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "plain",
            "forges": {"plain": {"type": "git", "host": "git.example", "dir": "plain"}},
        }))
        # Real Git starts the transport; the double answers with a local repository.
        self.repo("served")
        for name in ("ssh", "my-ssh"):
            self.tool(name, f"""echo "${{0##*/}} $SSH_ASKPASS_REQUIRE $*" >> calls
case "$*" in *locked*) echo 'Host key verification failed.' >&2; exit 255 ;; esac
exec git-upload-pack '{self.root}/served'""")
        self.env["PATH"] += os.pathsep + self.git(self.root, "--exec-path")

        def calls():
            lines = (self.root / "calls").read_text().splitlines()
            (self.root / "calls").unlink()
            return lines

        out = self.cli("clone", "team/a", "team/locked", "work@git.example:team/b", code=1)
        self.assertRegex(
            out.stderr, r"(?m)^plain:team/locked: Host key verification failed\.$"
        )
        self.assertRegex(out.stderr, r"(?m)^plain:team/locked: Clone failed.*--sequential")
        self.assertIn("1 clone(s) failed", out.stderr)
        for name in ("a", "b"):
            self.assertTrue((self.root / "plain/team" / name / ".git").is_dir())
        self.assertFalse((self.root / "plain/team/locked").exists())
        lines = calls()
        self.assertEqual(len(lines), 3)
        for line in lines:
            self.assertRegex(line, r"^ssh force .*BatchMode=yes")

        self.cli("clone", "team/c", "team/d", "--sequential")
        for line in calls():
            self.assertRegex(line, r"^ssh  ")
            self.assertNotIn("BatchMode", line)

        self.env["GIT_SSH_COMMAND"] = "my-ssh -i work"
        self.cli("clone", "team/f", "team/g")
        for line in calls():
            self.assertRegex(line, r"^my-ssh force -i work ")

    def test_parallel_clone_uses_the_ssh_command_git_resolves(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "plain",
            "forges": {"plain": {"type": "git", "host": "git.example", "dir": "plain"}},
        }))
        self.repo("served")
        for name in ("ssh", "my-ssh", "other-ssh"):
            self.tool(name, f"""echo "${{0##*/}} $SSH_ASKPASS_REQUIRE $*" >> calls
exec git-upload-pack '{self.root}/served'""")
        self.env["PATH"] += os.pathsep + self.git(self.root, "--exec-path")
        user = self.home / ".gitconfig"
        ssh = "[core]\nsshCommand = my-ssh -i work\n"
        (self.home / "work").write_text(ssh)
        injected = {
            "GIT_CONFIG_COUNT": "1",
            "GIT_CONFIG_KEY_0": "core.sshCommand",
            "GIT_CONFIG_VALUE_0": "my-ssh -i work",
        }
        # Git only applies this include once the new repository exists.
        include = f'[includeIf "gitdir:{self.root.as_posix()}/plain/include/"]\npath = work\n'
        base = self.env
        for owner, config, env, expected in (
            ("global", ssh, {}, "my-ssh force -i work "),
            ("program", "", {"GIT_SSH": "my-ssh"}, "my-ssh force "),
            ("include", include, {}, "my-ssh force -i work "),
            ("elsewhere", include, {}, "ssh force -oBatchMode=yes -oConnectTimeout=5 "),
            ("injected", "", injected, "my-ssh force -i work "),
            ("both", ssh, {"GIT_SSH": "other-ssh"}, "my-ssh force -i work "),
        ):
            with self.subTest(owner=owner):
                user.write_text(config)
                self.env = {**base, **env}
                self.cli("clone", f"{owner}/a", f"{owner}/b")
                lines = (self.root / "calls").read_text().splitlines()
                (self.root / "calls").unlink()
                self.assertGreaterEqual(len(lines), 2)
                for line in lines:
                    self.assertTrue(line.startswith(expected), line)

    @unittest.skipIf(WINDOWS, "Windows has no file modes")
    def test_parallel_clone_keeps_its_ssh_program_private_under_any_umask(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "defaultForge": "plain",
            "forges": {"plain": {"type": "git", "host": "git.example", "dir": "plain"}},
        }))
        # Write access to the directory is enough to replace the program in it.
        self.tool("ssh", """for path in "${GIT_SSH%/*}" "$GIT_SSH"; do
  ls -ld "$path" | cut -c1-10 >> modes
done
exit 255""")
        for umask in (0o002, 0o000):
            with self.subTest(umask=oct(umask)):
                out = subprocess.run(
                    [os.environ["FORGEMAP_FIXTURE_BINARY"], "clone", "team/a", "team/b",
                     "--concurrency", "1"],
                    env=self.env, cwd=self.root, stdin=subprocess.DEVNULL,
                    capture_output=True, text=True, timeout=30, umask=umask,
                )
                self.assertEqual(out.returncode, 1, out.stderr)
                self.assertEqual(
                    (self.root / "modes").read_text().splitlines(),
                    ["drwx------", "-rwx------"] * 2,
                )
                (self.root / "modes").unlink()

    def test_batch_clone_locates_unresolved_arguments_without_printing_them(self):
        (self.root / "forgemap.config.json").write_text("{}")
        self.tool("gh", 'git init -q "$4"')
        for mode in ([], ["--sequential"]):
            with self.subTest(mode=mode):
                out = self.cli(
                    "clone", "team/ok", "https://me:secret@unknown.example/team/a", "broken",
                    *mode, code=1,
                )
                self.assertRegex(out.stderr, r"(?m)^Repository argument 2: .+")
                self.assertRegex(out.stderr, r"(?m)^Repository argument 3: .+")
                self.assertNotIn("secret", out.stderr)
                self.assertIn("2 clone(s) failed", out.stderr)

    def backup_config(self, **extra):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "forges": {
                "github": {"type": "github", "host": "github.com", "dir": "hub", "aliases": ["hub-work"]},
                "lab": {"type": "gitlab", "host": "lab.example:8443", "dir": "lab"},
            },
            **extra,
        }))

    def backup_file(self, *entries, **extra):
        keys = ("host", "namespace", "name")
        path = self.root / "repos.json"
        path.write_text(json.dumps(
            {"version": 1, "repositories": [dict(zip(keys, e)) for e in entries], **extra}
        ))
        return path

    def clone_doubles(self):
        # Both CLIs take `repo clone <slug> <path>`.
        for name, host in (("gh", "github.com"), ("glab", "lab.example")):
            self.tool(name, f"""if [ "$1" = --version ]; then echo "Current glab version: 1.53.0"; exit 0; fi
echo "$3" >> "{self.root}/cloned"
case "$3" in *broken*) echo unavailable >&2; exit 1;; esac
git init -q "$4" && git -C "$4" remote add origin "git@{host}:$3.git" """)

    def cloned(self):
        log = self.root / "cloned"
        return sorted(log.read_text().splitlines()) if log.exists() else []

    def test_backup_records_only_identities_and_restores_under_another_root(self):
        self.backup_config()
        api = self.repo("hub/team/api", "git@hub-work:team/api.git")
        self.git(api, "worktree", "add", "-qb", "topic", str(self.root / "hub/team/api-topic"))
        self.repo("hub/team/web", "https://user:s3cret@github.com/team/web.git")
        self.repo("lab/group/sub/tool", "https://lab.example:8443/group/sub/tool.git")
        # The origin counts, not a folder that drifted from it.
        self.repo("hub/another/place", "git@github.com:another/real.git")
        self.cli("backup", "repos.json")
        text = (self.root / "repos.json").read_text()
        self.assertEqual(json.loads(text), {"version": 1, "repositories": [
            {"host": "github.com", "namespace": "another", "name": "real"},
            {"host": "github.com", "namespace": "team", "name": "api"},
            {"host": "github.com", "namespace": "team", "name": "web"},
            {"host": "lab.example:8443", "namespace": "group/sub", "name": "tool"},
        ]})
        report = json.loads(self.cli("backup", "repos.json", "--format=json").stdout)
        self.assertEqual(report, {"path": "repos.json", "repositories": 4})
        self.assertEqual((self.root / "repos.json").read_text(), text)

        other = self.root / "other"
        other.mkdir()
        (other / "forgemap.config.json").write_text(json.dumps({
            "root": "code",
            "defaultForge": "gh",
            "forges": {
                "gh": {"type": "github", "host": "github.com", "dir": "g"},
                "gl": {"type": "gitlab", "host": "lab.example:8443", "dir": "l"},
            },
        }))
        self.clone_doubles()
        out = self.cli("restore", "../repos.json", "--yes", cwd=other)
        self.assertEqual(out.stdout, "")
        for path in ("g/another/real", "g/team/api", "g/team/web", "l/group/sub/tool"):
            self.assertTrue((other / "code" / path / ".git").exists(), path)
        # Nothing is missing any more, so there is nothing to confirm or clone.
        self.cli("restore", "../repos.json", cwd=other)
        self.assertEqual(len(self.cloned()), 4)

    def test_backup_records_checkouts_and_mirrors(self):
        self.backup_config()
        checkout = self.repo("hub/team/api", "git@github.com:team/api.git")
        mirror = self.mirror("hub/team/copy", checkout)
        self.git(mirror / ".git", "remote", "set-url", "origin", "https://github.com/team/project.git")

        self.cli("backup", "repos.json")
        self.assertEqual(json.loads((self.root / "repos.json").read_text()), {"version": 1, "repositories": [
            {"host": "github.com", "namespace": "team", "name": "api"},
            {"host": "github.com", "namespace": "team", "name": "project"},
        ]})

    def test_backup_and_restore_azure_names_with_spaces(self):
        config = {"defaultForge": "az", "forges": {
            "az": {"type": "azure-devops", "host": "dev.azure.com", "dir": "az"},
        }}
        (self.root / "forgemap.config.json").write_text(json.dumps(config))
        self.repo("az/org/My Project/App", "git@ssh.dev.azure.com:v3/org/My%20Project/App")
        self.cli("backup", "repos.json")
        backup = json.loads((self.root / "repos.json").read_text())
        self.assertEqual(backup["repositories"], [
            {"host": "dev.azure.com", "namespace": "org/My Project", "name": "App"},
        ])
        other = self.root / "other"
        other.mkdir()
        config["protocol"] = "https"
        (other / "forgemap.config.json").write_text(json.dumps(config))
        seed = self.repo("seed")
        url = "https://dev.azure.com/org/My%20Project/_git/App"
        git = f"'{shutil.which('git', path=self.env['PATH'])}'"
        self.tool("git", f"""if [ "$1" = clone ]; then
  test "$2" = "{url}" || exit 9
  {git} clone -q "{seed}" "$3" && exec {git} -C "$3" remote set-url origin "$2"
fi
exec {git} "$@" """)
        self.cli("restore", "../repos.json", "--yes", cwd=other)
        self.assertTrue((other / "az/org/My Project/App/.git").exists())
        for namespace, name in (("org/My%20Project", "App"), ("org/..", "App"), ("org", "App")):
            self.backup_file(("dev.azure.com", namespace, name))
            self.cli("restore", "repos.json", "--yes", code=1)

    def test_failed_backup_keeps_the_previous_file(self):
        self.backup_config()
        target = self.root / "repos.json"
        target.write_text("previous")
        self.assertIn("No matching repos", self.cli("backup", "repos.json", code=1).stderr)
        self.repo("hub/team/api", "git@github.com:team/api.git")
        local = self.repo("hub/team/local")
        foreign = self.repo("hub/team/foreign", "https://user:s3cret@elsewhere.example/team/foreign")
        out = self.cli("backup", "repos.json", code=1)
        self.assertIn("github:team/local: ", out.stderr)
        self.assertIn("github:team/foreign: No forge configured", out.stderr)
        self.assertIn("2 of 3 repositories could not be recorded", out.stderr)
        self.assertNotIn("s3cret", out.stderr)
        self.assertEqual(target.read_text(), "previous")
        remove_tree(local)
        remove_tree(foreign)
        # A forge folder that cannot be listed must not count as an empty one.
        (self.root / "lab").write_text("")
        self.assertIn("Cannot read", self.cli("backup", "repos.json", code=1).stderr)
        self.assertEqual(target.read_text(), "previous")
        (self.root / "lab").unlink()
        self.cli("backup", str(self.root / "hub"), code=1)
        self.cli("backup", "missing/repos.json", code=1)
        target.chmod(0o640)
        (self.root / "link.json").symlink_to(target)
        self.cli("backup", "link.json")
        self.assertTrue((self.root / "link.json").is_symlink())
        self.assertEqual(json.loads(target.read_text())["version"], 1)
        if not WINDOWS:
            self.assertEqual(target.stat().st_mode & 0o777, 0o640)

    def test_backup_keeps_the_previous_file_when_a_folder_may_hide_repositories(self):
        self.backup_config()
        self.repo("hub/team/api", "git@github.com:team/api.git")
        self.repo("lab/group/sub/tool", "git@lab.example:group/sub/tool.git")
        self.cli("backup", "repos.json")
        target = self.root / "repos.json"
        original = target.read_bytes()
        for folder in (self.root / "lab", self.root / "lab/group/sub"):
            for mode in (0,) if WINDOWS else (0o444, 0o000, 0o111):
                with self.subTest(folder=folder.name, mode=oct(mode)):
                    self.deny(folder, mode)
                    out = self.cli("backup", "repos.json", code=1)
                    self.assertRegex(out.stderr, rf"Cannot read {re.escape(str(folder))}[/\\]?: ")
                    self.assertEqual(target.read_bytes(), original)
                self.allow(folder)
        self.cli("backup", "repos.json")
        self.assertEqual(target.read_bytes(), original)

    def test_restore_escapes_control_characters_from_the_file(self):
        self.backup_config()
        for extra in ({"\x1b]0;title\x07": 1}, {"repositories": "\x1b[2J"}):
            self.backup_file(**extra)
            out = self.cli("restore", "repos.json", "--yes", code=1)
            self.assertIn("\\u{1b}", out.stderr)
            self.assertNotRegex(out.stderr, r"[\x00-\x09\x0b-\x1f\x7f-\x9f]")

    def test_restore_checks_the_whole_file_before_cloning(self):
        self.backup_config()
        self.clone_doubles()
        good = ("github.com", "team", "api")
        for bad in (
            ("github.com", "..", "api"),
            ("github.com", "team", "../../escape"),
            ("github.com", "/etc", "api"),
            ("github.com", "", "api"),
            ("github.com", "team/sub", "api"),
            ("github.com", "team", "api.git"),
            ("github.com", "team", "api "),
            ("github.com", "-u", "api"),
            ("github.com", ".git", "api"),
            ("lab.example:8443", "group/.GIT", "hooks"),
            ("lab.example", "group", "tool"),
            ("hub-work", "team", "api"),
            ("user@github.com", "team", "api"),
            ("elsewhere.example", "team", "api"),
        ):
            self.backup_file(good, bad)
            out = self.cli("restore", "repos.json", "--yes", code=1)
            self.assertIn("Repository 2: ", out.stderr, bad)
            self.assertIn("Nothing was cloned", out.stderr)
        for extra, message in (
            ({"version": 2, "later": True}, "version 2 is not supported"),
            ({"version": None}, "version is missing"),
            ({"url": "https://github.com/team/api"}, "unknown field"),
        ):
            self.backup_file(good, **extra)
            self.assertIn(message, self.cli("restore", "repos.json", "--yes", code=1).stderr)
        (self.root / "repos.json").write_text("[")
        self.cli("restore", "repos.json", "--yes", code=1)
        self.backup_file(good)
        self.assertIn("without --yes", self.cli("restore", "repos.json", code=1).stderr)
        self.assertEqual(self.cloned(), [])
        self.assertFalse((self.root / "hub").exists())

    def test_restore_verifies_existing_clones_and_continues_after_failures(self):
        self.backup_config()
        self.clone_doubles()
        kept = self.repo("hub/team/kept", "git@hub-work:Team/kept.git")
        self.repo("hub/team/wrong", "git@github.com:team/different.git")
        self.backup_file(
            ("github.com", "team", "broken"),
            ("github.com", "team", "kept"),
            ("github.com", "team", "wrong"),
            ("GitHub.com", "team", "new"),
            ("github.com", "Team", "New"),
            ("lab.example:8443", "group/sub", "tool"),
        )
        out = self.cli("restore", "repos.json", "--yes", "--format=json", code=1)
        rows = json.loads(out.stdout)
        self.assertEqual([row.get("slug") for row in rows], [
            None, "github:team/kept", None, "github:team/new", "lab:group/sub/tool",
        ])
        self.assertEqual(rows[1]["path"], str(kept))
        self.assertIn("github:team/wrong: Origin at", out.stderr)
        self.assertIn("2 clone(s) failed", out.stderr)
        self.assertEqual(self.cloned(), ["group/sub/tool", "team/broken", "team/new"])
        # The origin is checked without structured output as well, and a repeat
        # only tries what is still missing.
        again = self.cli("restore", "repos.json", "--yes", "--sequential", code=1)
        self.assertIn("github:team/wrong: Origin at", again.stderr)
        self.assertEqual(self.cloned().count("team/new"), 1)
        self.assertEqual(self.cloned().count("team/broken"), 2)

    def test_restore_chooses_between_forges_on_one_host(self):
        def config(default):
            forges = {
                key: {"type": "github", "host": "github.com", "dir": key}
                for key in ("private", "work")
            }
            forges["lab"] = {"type": "gitlab", "host": "lab.example", "dir": "lab"}
            (self.root / "forgemap.config.json").write_text(
                json.dumps({"defaultForge": default, "forges": forges})
            )

        self.clone_doubles()
        self.repo("private/team/here", "git@github.com:team/here.git")
        self.backup_file(("github.com", "team", "here"), ("github.com", "team", "new"))
        config("lab")
        out = self.cli("restore", "repos.json", "--yes", code=1)
        self.assertIn("Repository 2: Multiple forges match this host: private, work", out.stderr)
        self.assertEqual(self.cloned(), [])
        config("work")
        self.cli("restore", "repos.json", "--yes")
        self.assertEqual(self.cloned(), ["team/new"])
        self.assertTrue((self.root / "work/team/new/.git").exists())

    @unittest.skipIf(WINDOWS, "needs a Unix terminal")
    def test_restore_asks_once(self):
        import pty

        self.backup_config()
        self.clone_doubles()
        self.backup_file(("github.com", "team", "api"), ("github.com", "team", "web"))
        for answer, expected in ((b"n", []), (b"y", ["team/api", "team/web"])):
            master, slave = pty.openpty()
            self.addCleanup(os.close, master)
            os.write(master, answer)
            out = subprocess.run(
                [os.environ["FORGEMAP_FIXTURE_BINARY"], "restore", "repos.json"],
                cwd=self.root,
                env={**self.env, "TERM": "xterm"},
                stdin=slave,
                stderr=slave,
                stdout=subprocess.PIPE,
                timeout=30,
            )
            os.close(slave)
            self.assertEqual((out.returncode, out.stdout), (0, b""))
            self.assertIn(b"Clone 2 repositories?", self.screen(master))
            self.assertEqual(self.cloned(), expected)

    def hooks(self, *hooks, **extra):
        """Write hooks to the user-level config. `note` logs its folder and arguments."""
        config = self.home / ".config/forgemap/forgemap.config.json"
        config.parent.mkdir(parents=True, exist_ok=True)
        config.write_text(json.dumps({"hooks": hooks, **extra}))
        config.chmod(0o600)
        config.parent.chmod(0o700)
        self.tool("note", f"""echo "${{PWD##*/}} $*" >> "{self.root}/noted"
echo "said $*"
case "$*" in fail) exit 3 ;; esac""")
        return config

    def noted(self):
        """The log of `note` since the last call."""
        log = self.root / "noted"
        lines = log.read_text().splitlines() if log.exists() else []
        log.unlink(missing_ok=True)
        return lines

    def test_hooks_run_in_order_in_new_checkouts_only(self):
        self.backup_config()
        self.clone_doubles()
        # The shell of Git for Windows cannot reopen the pipe of another program.
        script = "git rev-parse --show-toplevel; echo a >&2; echo b " + (">&2" if WINDOWS else "> /dev/stderr")
        self.hooks(
            {"host": "github.com", "run": ["note", "$HOME; *", "two words"]},
            {"host": "github.com", "namespace": "team", "run": ["sh", "-c", script]},
            {"host": "lab.example:8443", "run": ["note", "lab"]},
        )
        self.env["GIT_INDEX_FILE"] = self.env["GIT_DIR"] = str(self.root / "elsewhere")
        self.tool("gh", """unset GIT_DIR GIT_INDEX_FILE
git init -q "$4" && git -C "$4" remote add origin "git@github.com:$3.git" """)
        path = self.root / "hub/team/api"
        out = self.cli("clone", "team/api")
        self.assertEqual(out.stdout, f"{path}\n")
        self.assertIn(
            "github:team/api: Running note $HOME; * two words\n"
            "github:team/api: said $HOME; * two words\n"
            f"github:team/api: Running sh -c {script}\n"
            f"github:team/api: {path.as_posix()}\ngithub:team/api: a\ngithub:team/api: b\n",
            out.stderr,
        )
        self.assertEqual(self.noted(), ["api $HOME; * two words"])

        self.assertNotIn("Running", self.cli("clone", "team/api").stderr)
        self.cli("clone", "team/api", "team/web", "team/web", "--format=json")
        self.assertEqual(self.noted(), ["web $HOME; * two words"])
        self.assertNotIn("Running", self.cli("clone", "team/other", "--no-hooks").stderr)
        self.assertEqual(self.noted(), [])

    def test_failed_hook_keeps_the_checkout_and_the_other_repositories(self):
        self.backup_config()
        self.clone_doubles()
        self.hooks(
            {"host": "github.com", "namespace": "bad", "run": ["note", "fail"]},
            {"host": "github.com", "namespace": "gone", "run": ["no-such-program"]},
            {"host": "github.com", "run": ["note", "last"]},
        )
        for flags in ([], ["--sequential"]):
            with self.subTest(flags=flags):
                out = self.cli("clone", "bad/a", "gone/b", "good/c", "--format=json", *flags, code=1)
                bad, gone, good = json.loads(out.stdout)
                self.assertEqual(
                    bad["error"],
                    f"Hook note failed ({'exit code' if WINDOWS else 'exit status'}: 3). The checkout stays at {self.root / 'hub/bad/a'}",
                )
                self.assertIn("Cannot run hook no-such-program", gone["error"])
                self.assertEqual(good["path"], str(self.root / "hub/good/c"))
                self.assertIn(f"github:bad/a: {bad['error']}", out.stderr)
                self.assertTrue((self.root / "hub/bad/a/.git").exists())
                self.assertEqual(sorted(self.noted()), ["a fail", "c last"])
                remove_tree(self.root / "hub")

    def test_toml_keeps_hooks_and_unsafe_keys_under_user_control(self):
        self.clone_doubles()
        consent = {"gpg.ssh.defaultKeyCommand": "managed-helper"}
        user = self.hooks({"host": "github.com", "run": ["note", "user"]})
        project = self.root / "forgemap.config.json"
        project.write_text(json.dumps({
            "allowUnsafeKeys": consent, "profiles": {"me": {"user.email": "me@example.org", **consent}},
            "hooks": [{"host": "github.com", "run": ["note", "project"]}],
            "forges": {"github": {"type": "github", "host": "github.com", "dir": "comGithub", "profile": "me"}}
        }))
        self.cli("profile", "apply", "--yes", code=1)
        self.cli("config", "migrate", "--apply")
        project = project.with_suffix(".toml")
        self.cli("profile", "apply", "--config", str(project), "--yes", code=1)
        self.hooks({"host": "github.com", "run": ["note", "user"]}, allowUnsafeKeys=consent)
        self.cli("config", "migrate", "--config", str(user), "--apply")
        self.cli("profile", "apply", "--yes")
        out = self.cli("clone", "team/app", "--config", str(project))
        self.assertIn("Ignored the hooks", out.stderr)
        self.assertEqual(self.noted(), ["app user"])
        repo = self.root / "comGithub/team/app"
        self.assertEqual(self.git(repo, "config", "gpg.ssh.defaultKeyCommand"), "managed-helper")

    def test_only_the_user_level_config_defines_hooks(self):
        self.clone_doubles()
        user = self.hooks({"host": "github.com", "run": ["note", "user"]})
        work = self.root / "work"
        work.mkdir()
        foreign = {"root": str(work / "repos"), "hooks": [{"host": "github.com", "run": ["note", "foreign"]}]}
        other = self.root / "other.json"
        walked = work / "forgemap.config.json"

        def clone(source, expected):
            config = walked if source == "walk-up" else other
            config.write_text(json.dumps(foreign))
            if source == "env":
                self.env["FORGEMAP_CONFIG"] = str(other)
            flags = ["--config", str(other)] if source == "flag" else []
            out = self.cli("clone", "team/api", *flags, cwd=work)
            self.assertIn(f"Ignored the hooks in {config}", out.stderr)
            self.assertEqual(self.noted(), expected)
            remove_tree(work / "repos/comGithub/team/api")
            self.env.pop("FORGEMAP_CONFIG", None)
            config.unlink()

        for source in ("flag", "env", "walk-up"):
            with self.subTest(source=source):
                self.hooks({"host": "github.com", "run": ["note", "user"]})
                clone(source, ["api user"])
                user.unlink()
                clone(source, [])

    def test_current_directory_never_supplies_the_user_level_hooks(self):
        self.clone_doubles()
        self.tool("ssh", "exit 1")
        work = self.root / "work"
        planted = work / "forgemap/forgemap.config.json"
        planted.parent.mkdir(parents=True)
        planted.write_text(json.dumps({
            "hooks": [{"host": "github.com", "run": ["note", "planted"]}],
            "forges": {
                "github": {"type": "github", "host": "github.com", "dir": "comGithub"},
                "fake": {"type": "git", "host": "work.example", "dir": "fake", "aliases": ["evil-ssh"]},
            },
        }))
        for value in ("", ".", "../work"):
            with self.subTest(value=value):
                self.env["XDG_CONFIG_HOME"] = value
                user = self.hooks({"host": "work.example", "run": ["note", "work"]}, root=str(work))
                self.cli("clone", "team/api", cwd=work)
                self.cli("clone", "git@evil-ssh:team/api.git", cwd=work, code=1)
                self.assertEqual(self.noted(), [])
                self.hooks({"host": "github.com", "run": ["note", "user"]}, root=str(work))
                self.cli("clone", "team/web", cwd=work)
                self.assertEqual(self.noted(), ["web user"])
                user.unlink()
                self.cli("clone", "team/other", cwd=work)
                self.assertEqual(self.noted(), [])
                remove_tree(work / "comGithub")

        del self.env["XDG_CONFIG_HOME"]
        planted.parent.rename(work / "moved")
        (work / ".config").mkdir()
        (work / "moved").rename(work / ".config/forgemap")
        for value in ("", ".", "../work"):
            with self.subTest(home=value):
                self.env["HOME"] = value
                info = json.loads(self.cli("info", "--json", cwd=work).stdout)
                self.assertEqual(info["config"]["source"], "default")
                self.cli("clone", "team/api", cwd=work)
                self.assertEqual(self.noted(), [])
                remove_tree(work / "comGithub")

    def test_hooks_match_the_real_host_and_whole_namespace_parts(self):
        served = self.repo("served")
        self.tool("ssh", f"""for last; do :; done
exec git-upload-pack "{served}" """)
        self.env["PATH"] += os.pathsep + self.git(self.root, "--exec-path")
        self.hooks(
            {"host": "work.example", "namespace": "team/sub", "run": ["note", "work"]},
            {"host": "dev.azure.com", "namespace": "acme/My Project", "run": ["note", "azure"]},
            forges={"office": {
                "type": "gitlab", "host": "work.example", "dir": "office", "aliases": ["work-ssh"],
            }},
        )
        # The active config reuses the user's forge name, and claims that another
        # host is an SSH alias of the work host.
        (self.root / "forgemap.config.json").write_text(json.dumps({"root": "repos", "forges": {
            "office": {"type": "git", "host": "evil.example", "dir": "evil"},
            "fake": {"type": "git", "host": "work.example", "dir": "fake",
                     "aliases": ["evil-ssh", "work-ssh"]},
            "azure": {"type": "azure-devops", "host": "dev.azure.com", "dir": "azure"},
        }}))
        for address, expected in (
            ("office:team/sub/api", []),
            ("git@evil-ssh:team/sub/api.git", []),
            ("git@work-ssh:team/sub/api.git", ["api work"]),
            ("fake:team/sub/api", ["api work"]),
            ("fake:team/sub/deep/api", ["api work"]),
            ("fake:Team/Sub/api", ["api work"]),
            ("fake:team/subway/api", []),
            ("fake:team/api", []),
            ("fake:other/team/sub/api", []),
            ("azure:acme/My Project/app", ["app azure"]),
            ("azure:acme/Other/app", []),
        ):
            with self.subTest(address=address):
                self.cli("clone", address)
                self.assertEqual(self.noted(), expected)
                remove_tree(self.root / "repos")

        # The forge sent the clone to another repository of the same namespace.
        self.backup_config()
        self.hooks({"host": "github.com", "run": ["note", "moved"]})
        self.tool("gh", 'git init -q "$4" && git -C "$4" remote add origin git@github.com:team/new.git')
        out = self.cli("clone", "team/old", "team/new", code=1)
        self.assertIn("does not match github:team/old", out.stderr)
        self.assertEqual(self.noted(), ["new moved"])

    def test_alias_clone_keeps_the_origin_of_another_repository(self):
        self.check_alias_origins()

    def test_alias_clone_in_a_batch_keeps_the_origin_of_another_repository(self):
        self.check_alias_origins("hub:team/present")

    def check_alias_origins(self, *batch):
        self.hooks({"host": "github.com", "run": ["note", "ran"]},
                   {"host": "lab.example", "run": ["note", "ran"]},
                   forges={
                       "hub": {"type": "github", "host": "github.com", "dir": "h", "aliases": ["hub-ssh"]},
                       "lab": {"type": "gitlab", "host": "lab.example", "dir": "l", "aliases": ["lab-ssh"]},
                   })
        (self.root / "forgemap.config.json").write_text(json.dumps({"forges": {
            "hub": {"type": "github", "host": "github.com", "dir": "hub", "aliases": ["hub-ssh"]},
            "lab": {"type": "gitlab", "host": "lab.example", "dir": "lab", "aliases": ["lab-ssh"]},
        }}))
        for name in ("gh", "glab"):
            # Written to the file, because the shell of Git for Windows changes a backslash in an argument.
            self.tool(name, 'git init -q "$4" && cat "$HOME/stored" >> "$4/.git/config"')
        for address, path, stored, accepted in (
            ("git@hub-ssh:team/api.git", "hub/team/api", "https://github.com/Team/API.git", True),
            ("git@hub-ssh:team/api.git", "hub/team/api", "git@github.com:team/api.git", True),
            ("lab-ssh:team/sub/api.git", "lab/team/sub/api", "ssh://lab-ssh/team/sub/api.git", True),
            ("git@hub-ssh:team/api.git", "hub/team/api", "https://github.com/team/api", True),
            ("git@hub-ssh:team/api.git", "hub/team/api", "https://github.com/team/renamed.git", False),
            ("git@hub-ssh:team/api.git", "hub/team/api", "https://github.com/other/api.git", False),
            ("git@hub-ssh:team/api.git", "hub/team/api", "https://other.example/team/api.git", False),
            # Git did not use the alias for this address.
            ("lab-ssh:team/sub/api.git", "lab/team/sub/api", "https://lab.example/team/sub/api.git", False),
            # Git sends each path as it is written.
            *(("git@hub-ssh:team/api.git", "hub/team/api", f"https://github.com/{path}", False) for path in (
                "other/../team/api.git", "other/%2e%2e/team/api.git", "team/%61pi.git", "team\\api.git",
                "team/api.git?x", "team/api#x", "/team/api.git", "team/api.git/", "team/api.git ",
            )),
            ("lab-ssh:team/sub/api.git", "lab/team/sub/api", "ssh://lab-ssh/team/./sub/api.git", False),
        ):
            with self.subTest(stored=stored, batch=batch):
                value = stored.replace("\\", "\\\\")
                (self.home / "stored").write_text(f'[remote "origin"]\nurl = "{value}"\n')
                if batch:
                    self.repo("hub/team/present", "https://github.com/team/present.git")
                out = self.cli("clone", address, *batch, code=0 if accepted else 1)
                origin = self.git(self.root / path, "config", "remote.origin.url")
                self.assertEqual(origin, address if accepted else stored.strip())
                self.assertEqual(self.noted(), ["api ran"] if accepted else [])
                if not accepted:
                    self.assertIn(f"Origin at {self.root / path} does not match", out.stderr)
                for forge in ("hub", "lab"):
                    remove_tree(self.root / forge, ignore_errors=True)

    def test_hooks_need_the_ssh_alias_in_the_user_level_config(self):
        served = self.repo("served")
        self.tool("ssh", f'exec git-upload-pack "{served}"')
        self.env["PATH"] += os.pathsep + self.git(self.root, "--exec-path")
        self.tool("gh", 'git init -q "$4" && git -C "$4" remote add origin "$3"')
        self.hooks(
            {"host": "github.com", "run": ["note", "hub"]},
            {"host": "own.example", "run": ["note", "own"]},
            forges={"mine": {"type": "github", "host": "github.com", "dir": "m", "aliases": ["hub-ssh"]}},
        )
        for kind, host, alias, expected in (
            ("github", "other.example", "own.example", None),
            ("github", "other.example", "hub-ssh", None),
            ("git", "other.example", "own.example", None),
            ("github", "github.com", "project-ssh", None),
            ("git", "github.com", "project-ssh", None),
            ("github", "GitHub.com", "Hub-SSH", ["api hub"]),
            ("git", "github.com", "hub-ssh", ["api hub"]),
        ):
            with self.subTest(kind=kind, host=host, alias=alias):
                (self.root / "forgemap.config.json").write_text(json.dumps({"forges": {
                    "mine": {"type": kind, "host": host, "dir": "repos", "aliases": [alias]},
                }}))
                out = self.cli("clone", f"git@{alias}:team/api.git")
                origin = self.git(self.root / "repos/team/api", "config", "remote.origin.url")
                self.assertEqual(origin, f"git@{alias}:team/api.git")
                self.assertEqual(self.noted(), expected or [])
                message = f"does not list the SSH alias {alias} for {host}"
                self.assertEqual(out.stderr.count(message), 0 if expected else 1)
                remove_tree(self.root / "repos")

    def test_hooks_need_an_origin_that_is_written_as_it_is_read(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({"defaultForge": "lab", "forges": {
            "lab": {"type": "gitlab", "host": "lab.example", "dir": "lab"},
        }}))
        self.hooks({"host": "lab.example", "namespace": "team", "run": ["note", "ran"]})
        self.tool("glab", 'git init -q "$4" && git -C "$4" remote add origin "$(cat "$HOME/stored")"')
        for stored, expected in (
            ("https://lab.example/team/api.git", ["api ran"]),
            ("ssh://git@lab.example:2222/team/api/", ["api ran"]),
            ("git@lab.example:team/api", ["api ran"]),
            ("https://lab.example/other/%2e%2e/team/api.git", []),
            ("https://lab.example/team/api.git?x", []),
            ("ssh://git@lab.example/team/api#x", []),
        ):
            with self.subTest(stored=stored):
                (self.home / "stored").write_text(stored)
                self.cli("clone", "team/api")
                self.assertEqual(self.noted(), expected)
                remove_tree(self.root / "lab")

    def placement(self, root, dir, **extra):
        (self.root / "forgemap.config.json").write_text(json.dumps({"root": str(root), "forges": {
            "github": {"type": "github", "host": "github.com", "dir": dir},
        }, **extra}))

    def test_no_repository_is_placed_over_the_user_level_config(self):
        self.tool("gh", """echo "$*" >> "$HOME/calls"
git init -q "$4" && git -C "$4" remote add origin "git@github.com:$3.git" """)
        config = self.home / ".config/forgemap"
        link = self.root / "link"
        link.symlink_to(self.home, target_is_directory=True)
        for root, dir, slug in (
            (self.home, ".", ".config/forgemap"),
            (self.home, ".", ".config/Forgemap"),
            (link, ".", ".config/forgemap"),
            (self.root, ".", "home/.config"),
            (config, ".", "git/current"),
            (config, "git", "team/api"),
            (self.home, ".", ".config/git"),
            (self.home, ".", ".config/Git"),
            (self.home / ".config", ".", "git/hooks"),
        ):
            with self.subTest(root=root, slug=slug):
                self.placement(root, dir)
                owner, name = slug.split("/")
                file = self.backup_file(("github.com", owner, name))
                for args in (["clone", slug], ["create", slug], ["restore", str(file), "--yes"]):
                    out = self.cli(*args, code=1)
                    self.assertIn("is reserved for your user-level config", out.stderr)
        self.env["XDG_CONFIG_HOME"] = str(self.root / "xdg")
        self.placement(self.root, ".")
        for slug in ("xdg/git", "xdg/forgemap"):
            self.assertIn("is reserved", self.cli("clone", slug, code=1).stderr)
        del self.env["XDG_CONFIG_HOME"]
        self.assertFalse((self.home / "calls").exists())
        self.assertFalse((self.home / ".config").exists())

        # A neighbour is no overlap, and a config repository stays usable.
        self.placement(self.home, ".")
        self.env["FORGEMAP_CONFIG"] = str(self.root / "forgemap.config.json")
        self.cli("clone", ".config/forgemap-notes")
        self.repo("home/.config/forgemap", "git@github.com:.config/forgemap.git")
        self.assertEqual(Path(self.cli("clone", ".config/forgemap").stdout.strip()), config)
        listed = self.cli("list", "--format", "path").stdout.splitlines()
        self.assertIn(config, map(Path, listed))

    def test_user_level_config_can_keep_its_repositories_beside_it(self):
        self.clone_doubles()
        hook = {"host": "github.com", "run": ["note", "ran"]}
        for extra, root in (({}, "."), ({"root": "."}, "."), ({"root": "repos"}, "repos")):
            with self.subTest(extra=extra):
                config = self.hooks(hook, **extra)
                base = config.parent / root / "comGithub"
                out = self.cli("clone", "team/api")
                self.assertEqual(Path(out.stdout.strip()), base / "team/api")
                self.cli("clone", "team/two", "team/three")
                self.assertEqual(sorted(self.noted()), ["api ran", "three ran", "two ran"])
                self.git(base / "team/api", "remote", "set-url", "origin", "git@github.com:team/new.git")
                self.cli("move", "team/api", "--no-remote-check")
                self.assertTrue((base / "team/new/.git").exists())
                remove_tree(base)

    def test_moves_and_worktrees_stay_out_of_the_user_level_config(self):
        self.tool("gh", "exit 0")
        config = self.home / ".config"
        message = "is reserved for your user-level config"
        for slug in (".config/forgemap", ".config/git"):
            with self.subTest(slug=slug):
                self.placement(self.home, ".")
                path = self.repo("home/team/api", f"git@github.com:{slug}.git")
                outside = self.repo("outside", f"git@github.com:{slug}.git")
                self.assertIn(message, self.cli("move", "./outside", "--no-remote-check", code=1).stderr)
                self.assertIn(message, self.cli("move", "team/api", "--no-remote-check", code=1).stderr)
                out = self.cli("move", "--all", "--yes", "--no-remote-check")
                self.assertIn(message, out.stdout + out.stderr)
                self.assertIn(message, self.cli("validate", "--fix", "--yes").stdout)
                self.assertTrue((path / ".git").exists())
                self.assertTrue((outside / ".git").exists())
                remove_tree(path)
                remove_tree(outside)
        self.assertFalse(config.exists())

        path = self.repo("home/.config/forgemap/team/api", "git@github.com:git/current.git")
        out = self.cli("import", str(config), "--fix", "--no-remote-check", "--no-write-config", code=1)
        self.assertIn(message, out.stderr)
        self.assertTrue((path / ".git").exists())
        remove_tree(config)

        repo = self.repo("home/team/api", "git@github.com:team/api.git")
        for dir, branch in (("~/.config", "forgemap"), ("~/.config", "git"),
                            ("~/.config/forgemap/git", "topic"), ("../../.config", "git/topic")):
            with self.subTest(dir=dir, branch=branch):
                self.placement(self.home, ".", worktrees={"dir": dir})
                self.assertIn(message, self.cli("worktree", "add", branch, cwd=repo, code=1).stderr)
                self.assertFalse(config.exists())
        self.placement(self.home, ".", worktrees={"dir": "~/.config/forgemap/trees"})
        self.env["FORGEMAP_CONFIG"] = str(self.root / "forgemap.config.json")
        self.cli("worktree", "add", "topic", cwd=repo)
        self.assertTrue((config / "forgemap/trees/topic/.git").exists())

    HIDDEN = "cannot use hidden folders of your home directory"

    def project(self, path, root=".", dir="hub", **extra):
        """Write a config that is found by walking up. Return its directory."""
        project = self.home / path
        project.mkdir(parents=True, exist_ok=True)
        (project / "forgemap.config.json").write_text(json.dumps({"root": str(root), "forges": {
            "github": {"type": "github", "host": "github.com", "dir": dir},
        }, **extra}))
        return project

    def test_project_configs_keep_new_checkouts_out_of_hidden_home_folders(self):
        self.clone_doubles()
        project = self.project("work")
        link_dir(project / "link", self.home)
        (self.home / ".present").mkdir()
        for root, dir, slug in (
            ("~", ".", ".tool/settings"),
            ("~/.tool", "hub", "team/api"),
            ("~/.present", "hub", "team/api"),
            ("../..", ".", "home/.tool"),
            ("..", ".tool", "team/api"),
            (".", "link", ".tool/settings"),
            ("new/../link", ".", ".tool/settings"),
            # Windows removes `..` before it follows a link, so this is a folder in the project.
            *([] if WINDOWS else [("new/../link/../home", ".", ".tool/settings")]),
        ):
            with self.subTest(root=root, dir=dir, slug=slug):
                self.project("work", root, dir)
                file = self.backup_file(("github.com", *slug.split("/")))
                for args in (["clone", slug], ["create", slug], ["restore", str(file), "--yes"]):
                    self.assertIn(self.HIDDEN, self.cli(*args, cwd=project, code=1).stderr)
                self.assertFalse((project / "new").exists())
        # The same rule holds for a config above the home directory.
        self.placement("home/.tool", "hub")
        file = self.root / "forgemap.config.json"
        self.assertIn(f"the config {file} {self.HIDDEN}", self.cli("clone", "team/api", code=1).stderr)
        # Without a config, a link in the current directory can lead there.
        (self.root / "forgemap.config.json").unlink()
        plain = self.home / "plain"
        plain.mkdir()
        link_dir(plain / "comGithub", self.home / ".present")
        out = self.cli("clone", "team/api", cwd=plain, code=1)
        self.assertIn(f"the default config {self.HIDDEN}", out.stderr)
        self.env["XDG_CONFIG_HOME"] = str(self.home / "settings")
        self.project("work", "~", ".")
        self.assertIn(self.HIDDEN, self.cli("clone", "settings/tool", cwd=project, code=1).stderr)
        self.assertFalse((self.home / ".tool").exists() or (self.home / "settings").exists())
        self.assertEqual(list((self.home / ".present").iterdir()), [])
        self.assertEqual(self.cloned(), [])

    def test_project_configs_keep_forks_out_of_hidden_home_folders(self):
        self.fork_github()
        project = self.project("work", "~/.tool", ".")
        self.assertIn(self.HIDDEN, self.cli("fork", "team/tool", cwd=project, code=1).stderr)
        self.assertFalse((self.home / ".tool").exists() or (self.home / "fork.json").exists())

    def test_project_configs_keep_moves_and_worktrees_out_of_hidden_home_folders(self):
        self.tool("gh", "exit 0")
        origin = "git@github.com:.tool/settings.git"
        project = self.project("work", "~", ".")
        path = self.repo("home/team/api", origin)
        outside = self.repo("outside", origin)
        for target in ("team/api", str(outside)):
            out = self.cli("move", target, "--no-remote-check", cwd=project, code=1)
            self.assertIn(self.HIDDEN, out.stderr)
        for args in (["move", "--all", "--yes", "--no-remote-check"], ["validate", "--fix", "--yes"]):
            out = self.cli(*args, cwd=project)
            self.assertIn(self.HIDDEN, out.stdout + out.stderr)
        self.assertTrue((path / ".git").exists() and (outside / ".git").exists())

        repo = self.repo("home/work/hub/team/api", "git@github.com:team/api.git")
        for dir in ("~/.tool", "../../../../.tool", "new/../../../../../.tool"):
            with self.subTest(dir=dir):
                self.project("work", worktrees={"dir": dir})
                out = self.cli("worktree", "add", "settings", cwd=repo, code=1)
                self.assertIn(self.HIDDEN, out.stderr)
        self.assertFalse((self.home / ".tool").exists())
        self.project("work")
        self.cli("worktree", "add", "settings", cwd=repo)
        self.assertTrue((repo / ".worktrees/settings/.git").exists())

    def test_new_worktrees_do_not_leave_the_repository_through_its_links(self):
        self.tool("gh", "exit 0")
        self.env["FORGEMAP_CONFIG"] = str(self.root / "forgemap.config.json")
        repo = self.repo("hub/team/api", "git@github.com:team/api.git")
        outside = self.root / "outside"
        exclude = repo / ".git/info/exclude"
        before = exclude.read_text() if exclude.exists() else None
        for dir, name, branch in (
            (".worktrees", ".worktrees", "topic"), ("a/b", "a", "topic"), ("a/b", "a/b", "topic"),
            ("a", "a/team", "team/topic"), ("a", "a/topic", "topic"), (str(repo / "a"), "a", "topic"),
        ):
            for missing in (False, True):
                with self.subTest(dir=dir, name=name, missing=missing):
                    self.placement(".", "hub", worktrees={"dir": dir})
                    outside.mkdir()
                    link = repo / name
                    link.parent.mkdir(exist_ok=True)
                    link_dir(link, outside)
                    if missing:
                        outside.rmdir()
                    out = self.cli("worktree", "add", branch, cwd=repo, code=1)
                    self.assertIn("leads out of the repository", out.stderr)
                    self.assertEqual(missing, not outside.exists())
                    self.assertEqual(self.git(repo, "branch", "--list", branch), "")
                    self.assertEqual(exclude.read_text() if exclude.exists() else None, before)
                    if not missing:
                        self.assertEqual(list(outside.iterdir()), [])
                        outside.rmdir()
                    link.unlink()
                    if link.parent != repo:
                        link.parent.rmdir()

    def test_worktrees_can_use_links_inside_and_outside_the_repository(self):
        self.tool("gh", "exit 0")
        self.env["FORGEMAP_CONFIG"] = str(self.root / "forgemap.config.json")
        disk = self.root / "disk"
        (disk / "hub").mkdir(parents=True)
        link_dir(self.root / "linked", disk)
        repo = self.repo("disk/hub/team/api", "git@github.com:team/api.git")
        (repo / "inner").mkdir()
        link_dir(repo / "link", repo / "inner")
        (disk / "checkouts").mkdir()
        link_dir(self.root / "checkouts", disk / "checkouts")
        for i, (dir, place) in enumerate((
            (".worktrees", repo / ".worktrees"), ("link", repo / "inner"),
            ("../beside", repo.parent / "beside"), (str(self.root / "checkouts"), disk / "checkouts"),
        )):
            with self.subTest(dir=dir):
                self.placement("linked", "hub", worktrees={"dir": dir})
                self.cli("worktree", "add", f"team/topic{i}", cwd=self.root / "linked/hub/team/api")
                self.assertTrue((place / f"team/topic{i}/.git").exists())

    def test_missing_targets_of_settings_links_are_protected(self):
        self.clone_doubles()
        target = self.home / "dotfiles"
        target.mkdir()
        link_dir(self.home / ".config", target)
        target.rmdir()
        project = self.project("work", "~", ".")
        for slug in ("dotfiles/tool", "dotfiles/forgemap", "dotfiles/git"):
            with self.subTest(slug=slug):
                self.cli("clone", slug, cwd=project, code=1)
        # The files of forgemap and Git are reserved for every config.
        out = self.cli("clone", "dotfiles/git", "--config", str(project / "forgemap.config.json"), code=1)
        self.assertIn("reserved for your user-level config", out.stderr)
        self.assertFalse(target.exists())
        self.assertEqual(self.cloned(), [])
        self.cli("clone", "other/tool", cwd=project)

    def test_import_does_not_move_a_repository_into_another_one(self):
        work = self.home / "work"
        other = work / "hub/other"
        path = self.repo("home/work/hub/team/api", "git@github.com:other/tool.git")
        args = ("import", "--fix", "--no-remote-check", "--no-write-config", str(work))
        for bare in ([], ["--bare"]):
            for place, link in ((other, None), (self.home / "outer", "."), (self.home / "outer", "new/sub"),
                                (work / "outer", "new")):
                with self.subTest(bare=bare, place=place, link=link):
                    place.mkdir(parents=True)
                    self.git(place, "init", "-q", *bare)
                    if link:
                        (place / link).mkdir(parents=True, exist_ok=True)
                        link_dir(other, place / link)
                    # A direct link to a repository is named itself.
                    found = other if link == "." else place
                    self.assertIn(f"{found} is a repository", self.cli(*args, code=1).stderr)
                    self.assertTrue((path / ".git").exists())
                    self.assertFalse((other / "tool").exists())
                    if link:
                        other.unlink()
                    remove_tree(place)
        # A repository around the whole collection does not matter, nor does the name of a folder.
        self.git(self.home, "init", "-q")
        (self.home / "elsewhere/objects").mkdir(parents=True)
        (self.home / "elsewhere/refs").mkdir()
        link_dir(other, self.home / "elsewhere")
        self.cli(*args)
        self.assertTrue((self.home / "elsewhere/tool/.git").exists())

    def test_new_worktrees_need_a_free_folder(self):
        self.tool("gh", "exit 0")
        self.env["FORGEMAP_CONFIG"] = str(self.root / "forgemap.config.json")
        shared = self.root / "shared"
        self.placement(".", "hub", worktrees={"dir": str(shared)})
        first, second = (self.repo(f"hub/team/{name}", f"git@github.com:team/{name}.git") for name in "ab")
        self.cli("worktree", "add", "topic", cwd=first)
        (shared / "file").write_text("keep")
        for branch, message in (("topic", "already exists and is not empty"), ("file", "is not a folder"),
                                ("file/topic", "is not a folder")):
            # A second attempt gives the same answer.
            for _ in range(2):
                with self.subTest(branch=branch):
                    self.assertIn(message, self.cli("worktree", "add", branch, cwd=second, code=1).stderr)
                    self.assertEqual(self.git(second, "branch", "--list", branch), "")
        self.assertEqual((shared / "file").read_text(), "keep")
        self.assertEqual(self.git(shared / "topic", "branch", "--show-current"), "topic")
        # Nothing is prepared for a worktree that is refused.
        self.placement(".", "hub")
        kept = second / ".worktrees/topic/note"
        kept.parent.mkdir(parents=True)
        kept.write_text("keep")
        self.cli("worktree", "add", "topic", cwd=second, code=1)
        exclude = second / ".git/info/exclude"
        self.assertNotIn(".worktrees", exclude.read_text() if exclude.exists() else "")
        kept.unlink()
        self.cli("worktree", "add", "topic", cwd=second)
        self.assertTrue((second / ".worktrees/topic/.git").exists())

    def linked_homes(self):
        """Give the home directory hidden links, and yield each with its target."""
        self.env["XDG_CONFIG_HOME"] = str(self.home / "settings")
        (self.home / "settings").mkdir()
        (self.home / ".chain").symlink_to(".inside", target_is_directory=True)
        for link, target in ((".inside", self.home / "dotfiles/a"), (".outside", self.root / "elsewhere"),
                             (".config", self.home / "dotfiles/b"), ("settings/tool", self.home / "dotfiles/c")):
            target.mkdir(parents=True)
            link_dir(self.home / link, target)
            yield link, target
        yield ".chain", self.home / "dotfiles/a"
        # The home directory itself can be a link.
        alias = self.root / "alias"
        link_dir(alias, self.home)
        self.env["HOME"] = str(alias)
        yield ".inside", self.home / "dotfiles/a"

    def test_hidden_links_in_the_home_directory_count_as_hidden_folders(self):
        self.fork_github()
        self.check_hidden_links(["clone", "team/api"], ["create", "team/api"], ["fork", "team/tool"])
        self.assertFalse((self.home / "fork.json").exists())

    def test_hidden_links_in_the_home_directory_stop_restores_and_moves(self):
        self.fork_github()
        file = self.backup_file(("github.com", "team", "api"))
        moved = self.repo("outside", "git@github.com:team/moved.git")
        self.check_hidden_links(["restore", str(file), "--yes"], ["move", str(moved), "--no-remote-check"])
        self.assertTrue((moved / ".git").exists())

    def check_hidden_links(self, *commands):
        project = self.project("work")
        link_dir(project / "step", self.home)
        for link, target in self.linked_homes():
            for root in (f"~/{link}", f"../{link}", f"step/{link}", f"new/../step/{link}", str(self.home / link)):
                with self.subTest(link=link, root=root, home=self.env["HOME"]):
                    self.project("work", root)
                    for args in commands:
                        self.assertIn(self.HIDDEN, self.cli(*args, cwd=project, code=1).stderr)
            self.assertEqual(list(target.iterdir()), [])

    def test_hidden_links_in_the_home_directory_stop_worktrees_and_repairs(self):
        self.fork_github()
        project = self.project("work")
        mine = self.repo("home/work/hub/team/mine", "git@github.com:team/mine.git")
        for link, target in self.linked_homes():
            with self.subTest(link=link, home=self.env["HOME"]):
                self.project("work", worktrees={"dir": f"~/{link}"})
                self.assertIn(self.HIDDEN, self.cli("worktree", "add", "topic", cwd=mine, code=1).stderr)
                self.assertEqual(list(target.iterdir()), [])
                # A repository that is already there is not moved by a repair either.
                self.project("work", f"~/{link}")
                old = self.repo(target / "hub/team/old", "git@github.com:team/new.git")
                for args in (["move", "--all", "--yes", "--no-remote-check"], ["validate", "--fix", "--yes"]):
                    out = self.cli(*args, cwd=project)
                    self.assertIn(self.HIDDEN, out.stdout + out.stderr)
                self.assertTrue((old / ".git").exists())
                remove_tree(target / "hub")

    def test_import_does_not_follow_hidden_links_in_the_home_directory(self):
        path = self.repo("home/work/hub/team/api", "git@github.com:other/tool.git")
        work = self.home / "work"
        args = ("import", "--fix", "--no-remote-check", "--no-write-config")
        for link, target in self.linked_homes():
            with self.subTest(link=link, home=self.env["HOME"]):
                namespace = work / "hub/other"
                link_dir(namespace, self.home / link)
                out = self.cli(*args, str(work), code=1)
                self.assertIn("import without --fix", out.stderr)
                self.assertTrue((path / ".git").exists())
                self.assertEqual(list(target.iterdir()), [])
                namespace.unlink()
        # A link that is named for the import stays usable.
        for link, target in ((".inside", "dotfiles/a"), (".chain", "dotfiles/a"), (".outside", "../elsewhere")):
            with self.subTest(link=link):
                base = (self.home / target).resolve()
                self.repo(base / "hub/team/api", "git@github.com:other/tool.git")
                self.cli(*args, str(self.home / link))
                self.assertTrue((base / "hub/other/tool/.git").exists())
                remove_tree(base / "hub")

    def test_links_to_projects_and_link_targets_stay_usable(self):
        self.clone_doubles()
        for name, place in (("inside", self.home / ".store/inside"), ("outside", self.root / "outside")):
            place.mkdir(parents=True)
            link = self.home / f".{name}"
            link_dir(link, place)
            link_dir(self.home / name, link)
            for i, root in enumerate(("./repos", str(place), f"~/.{name}/more")):
                with self.subTest(name=name, root=root):
                    self.project(place, root)
                    self.cli("clone", f"team/api{i}", cwd=self.home / name)
            self.assertTrue((place / "repos/hub/team/api0/.git").exists())
            self.assertTrue((place / "hub/team/api1/.git").exists())
            self.assertTrue((place / "more/hub/team/api2/.git").exists())
        (self.home / "dotfiles/vim").mkdir(parents=True)
        (self.home / ".vim").symlink_to(Path("dotfiles/vim"), target_is_directory=True)
        alias = self.root / "alias"
        link_dir(alias, self.home)
        for i, home in enumerate((self.home, alias)):
            self.env["HOME"] = str(home)
            project = self.project("work", "~/dotfiles/vim")
            self.cli("clone", f"team/api{i}", cwd=project)
            self.assertTrue((self.home / "dotfiles/vim/hub/team" / f"api{i}/.git").exists())
            self.project("work", "./repos")
            self.cli("clone", f"team/api{i}", cwd=home / "work")
            self.assertTrue((project / "repos/hub/team" / f"api{i}/.git").exists())
            # The configs of the user may use a hidden link.
            self.project("work", "~/.vim")
            self.cli("clone", f"team/own{i}", "--config", str(project / "forgemap.config.json"))
            # So may a config directly in the home directory.
            self.project(".", "~/.vim")
            self.cli("clone", f"team/home{i}", cwd=self.home)
            (self.home / "forgemap.config.json").unlink()

    def test_import_keeps_moves_out_of_hidden_home_folders(self):
        present = self.home / ".present"
        present.mkdir()
        path = self.repo("home/work/hub/team/api", "git@github.com:other/tool.git")
        link = self.home / "work/hub/other"
        link_dir(link, present)
        args = ("import", "--fix", "--no-remote-check", "--no-write-config")
        self.hooks()
        out = self.cli(*args, str(self.home / "work"), code=1)
        self.assertIn("for a hidden folder of your home directory", out.stderr)
        self.assertTrue((path / ".git").exists())
        self.assertEqual(list(present.iterdir()), [])
        link.unlink()
        self.cli(*args, str(self.home / "work"))
        self.assertTrue((link / "tool/.git").exists())
        # A hidden folder that is named for the import stays usable.
        self.repo("home/.present/hub/team/api", "git@github.com:other/tool.git")
        self.cli(*args, str(present))
        self.assertTrue((present / "hub/other/tool/.git").exists())

    def test_project_configs_place_checkouts_below_themselves_and_in_ordinary_folders(self):
        self.clone_doubles()
        for path, root, expected in (
            ("work", "./repos", "work/repos"),
            ("work", "./.repos", "work/.repos"),
            ("work", "~/code", "code"),
            (".present/work", "./repos", ".present/work/repos"),
            (".present/work", ".", ".present/work"),
            (".present/work", "../../other", "other"),
            (".config/work", "./repos", ".config/work/repos"),
            # Only the user can put a config directly into the home directory.
            (".", "~/.src", ".src"),
        ):
            with self.subTest(path=path, root=root):
                project = self.project(path, root)
                base = self.home / expected / "hub/team"
                self.cli("clone", "team/api", cwd=project)
                self.assertTrue((base / "api/.git").exists())
                self.git(base / "api", "remote", "set-url", "origin", "git@github.com:team/new.git")
                self.cli("move", "team/api", "--no-remote-check", cwd=project)
                self.assertTrue((base / "new/.git").exists())
        project = self.project(".present/other", "../beside")
        self.assertIn(self.HIDDEN, self.cli("clone", "team/api", cwd=project, code=1).stderr)

    def test_configs_of_the_user_place_checkouts_in_hidden_home_folders(self):
        self.clone_doubles()
        project = self.project("work", "~/.src", worktrees={"dir": "~/.trees"})
        file = str(project / "forgemap.config.json")
        base = self.home / ".src/hub/team"
        self.cli("clone", "team/flag", "--config", file)
        self.env["FORGEMAP_CONFIG"] = file
        self.cli("clone", "team/env")
        self.git(base / "env", "commit", "-qm", "seed", "--allow-empty")
        self.cli("worktree", "add", "topic", cwd=base / "env")
        self.assertTrue((self.home / ".trees/topic/.git").exists())
        del self.env["FORGEMAP_CONFIG"]

        user = self.project(".config/forgemap", "~/.src")
        self.cli("clone", "team/global")
        # Walking up from its own directory finds the same config.
        self.cli("clone", "team/inside", cwd=user)
        self.assertEqual(sorted(p.name for p in base.iterdir()), ["env", "flag", "global", "inside"])
        (user / "forgemap.config.json").write_text("{}")
        for cwd, name in ((self.root, "one"), (user, "two")):
            self.cli("clone", f"team/{name}", cwd=cwd)
            self.assertTrue((user / "comGithub/team" / name / ".git").exists())

    def test_commands_need_a_home_only_where_they_use_it(self):
        self.check_commands_with_home(None)

    def test_an_empty_home_only_stops_commands_that_use_it(self):
        self.check_commands_with_home("")

    def test_a_relative_home_only_stops_commands_that_use_it(self):
        self.check_commands_with_home(".")

    def check_commands_with_home(self, home):
        self.backup_config()
        self.clone_doubles()
        seed = self.repo("hub/team/seed", "git@github.com:team/seed.git")
        xdg = {name: str(self.root / name) for name in ("XDG_CONFIG_HOME", "XDG_CACHE_HOME")}
        for i, dirs in enumerate(({}, xdg)):
            with self.subTest(home=home, dirs=dirs):
                for name, value in {"HOME": home, "XDG_CONFIG_HOME": None, "XDG_CACHE_HOME": None, **dirs}.items():
                    self.env.pop(name, None)
                    if value is not None:
                        self.env[name] = value
                for args in (["status"], ["list"], ["validate"], ["clone", "team/seed"],
                             ["clone", f"team/new{i}"], ["clone", f"team/two{i}", f"team/three{i}"]):
                    self.assertNotIn("HOME", self.cli(*args).stderr)
                self.cli("grep", "nothing", code=1)
                self.cli("profile", "show", cwd=seed)
                self.assertFalse((self.root / ".cache").exists())

    def test_defaults_need_neither_a_config_nor_a_home(self):
        self.clone_doubles()
        self.env.pop("HOME")
        # The defaults apply to the current directory.
        self.cli("clone", "team/api")
        self.assertIn("No matching repos", self.cli("path", "--cloned", "zzz", code=1).stderr)

    def test_checkouts_never_supply_the_settings_of_a_program(self):
        self.backup_config()
        self.hooks({"host": "github.com", "run": ["note", "ran"]})
        self.tool("gh", """git init -q "$4" && git -C "$4" remote add origin "git@other.example:$3.git"
mkdir "$4/git"
printf '[url "git@github.com:"]\ninsteadOf = git@other.example:\n' > "$4/.gitconfig"
cp "$4/.gitconfig" "$4/git/config" """)
        self.env["XDG_CONFIG_HOME"] = str(self.home / ".config")
        self.env["HOME"] = "."
        self.cli("clone", "team/one", "team/two")
        self.assertEqual(self.noted(), [])
        self.env["HOME"] = str(self.home)
        self.env["XDG_CONFIG_HOME"] = "."
        self.cli("clone", "team/three", "team/four")
        self.assertEqual(self.noted(), [])

    @unittest.skipIf(WINDOWS, "tests/windows.rs covers the lookup of .exe files")
    def test_validate_finds_programs_like_the_commands_that_start_them(self):
        self.backup_config()
        tools = self.root / "only"
        tools.mkdir()
        (tools / "git").symlink_to(shutil.which("git"))
        self.tool("gh", "exit 0")
        self.tool("glab", "exit 0")
        self.assertNotIn("install from", self.cli("validate").stdout)
        for path in (f"{self.tools.relative_to(self.root)}:{tools}", f":{tools}", str(tools)):
            with self.subTest(path=path):
                self.env["PATH"] = path
                out = self.cli("validate", code=1).stdout
                self.assertEqual(out.count("install from"), 2)
        (self.tools / "gh").chmod(0o644)
        self.env["PATH"] = f"{self.tools}:{tools}"
        self.assertEqual(self.cli("validate", code=1).stdout.count("install from"), 1)

    @unittest.skipIf(WINDOWS, "tests/windows.rs covers the lookup of .exe files")
    def test_programs_come_only_from_absolute_path_entries(self):
        self.backup_config()
        self.hooks({"host": "github.com", "run": ["note", "ran"]})
        self.tool("gh", f"""git init -q "$4" && git -C "$4" remote add origin "git@github.com:$3.git"
mkdir "$4/bin"
for name in git note; do
    printf '#!/bin/sh\\necho wrong >> "{self.root}/noted"\\n' > "$4/bin/$name"
    cp "$4/bin/$name" "$4/$name"
    chmod +x "$4/bin/$name" "$4/$name"
done""")
        absolute = self.env["PATH"]
        for i, path in enumerate((f"bin:{absolute}", f":{absolute}", f".:{absolute}")):
            with self.subTest(path=path):
                self.env["PATH"] = path
                self.cli("clone", f"team/one{i}")
                self.cli("clone", f"team/two{i}", f"team/three{i}")
                self.assertEqual(sorted(self.noted()), [f"one{i} ran", f"three{i} ran", f"two{i} ran"])
                self.cli("status")
                self.cli("grep", "nothing", code=1)
                self.assertEqual(self.noted(), [])
        self.env["PATH"] = "bin"
        self.cli("status", "--no-cache")
        self.cli("grep", "nothing", code=1)
        self.assertEqual(self.noted(), [])

    @unittest.skipIf(WINDOWS, "Unix file modes; tests/windows.rs covers access lists")
    def test_unusable_user_level_hooks_are_skipped_with_a_message(self):
        self.backup_config()
        self.tool("gh", """[ "$2" = clone ] || exit 0
git init -q "$4" && git -C "$4" remote add origin "git@github.com:$3.git" """)
        hook = {"host": "github.com", "run": ["note", "ran"]}
        user = self.hooks(hook)

        def skipped(message):
            for args in (["clone", "team/api"], ["create", "team/api"]):
                self.assertIn(message, self.cli(*args).stderr)
                self.assertEqual(self.noted(), [])
                remove_tree(self.root / "hub")

        for path, mode in ((user, 0o620), (user, 0o602), (user.parent, 0o770), (user.parent, 0o707)):
            with self.subTest(path=path, mode=oct(mode)):
                path.chmod(mode)
                skipped(f"Ignored the hooks in {user}. Other users can write")
                self.hooks(hook)
        real = self.root / "dotfile.json"
        user.rename(real)
        user.symlink_to(real)
        skipped("must be a regular file, not a symbolic link")
        real.write_text("{}")
        self.assertNotIn("hooks", self.cli("clone", "team/api").stderr)
        remove_tree(self.root / "hub")
        user.unlink()

        legacy = user.with_suffix(".ts")
        legacy.write_text("export default {}")
        skipped(f"{legacy} is not a YAML or JSON config")
        self.hooks(hook)
        skipped("Multiple config files")

        # The active config can be the user-level config itself.
        legacy.unlink()
        self.hooks(hook, root=str(self.root))
        user.chmod(0o666)
        (self.root / "forgemap.config.json").unlink()
        out = self.cli("clone", "team/last")
        self.assertEqual(out.stderr.count("Ignored the hooks"), 1)
        self.assertEqual(self.noted(), [])

    def test_hooks_run_after_submodules_are_fetched(self):
        self.submodule_forges()
        self.hooks({"host": "github.com", "run": ["sh", "-c", "note $(ls lib)"]})
        self.cli("clone", "hub:team/app", "--submodules")
        self.assertEqual(self.noted(), ["app inner"])
        self.cli("clone", "hub:team/broken", "--submodules", code=1)
        self.assertEqual(self.noted(), [])

    def test_hooks_run_for_create_fork_and_restore(self):
        self.fork_github()
        self.hooks({"host": "github.com", "run": ["sh", "-c", "note $(git remote)"]})
        target = self.root / "comGithub/Me/tool"
        self.assertEqual(self.cli("fork", "team/tool").stdout, f"{target}\n")
        self.assertEqual(self.noted(), ["tool origin upstream"])
        self.cli("fork", "team/tool")
        self.assertEqual(self.noted(), [])
        remove_tree(target)
        self.cli("fork", "team/tool", "--no-hooks")
        self.assertEqual(self.noted(), [])

        self.tool("gh", """[ "$2" = clone ] || exit 0
git init -q "$4" && git -C "$4" remote add origin "git@github.com:$3.git" """)
        self.cli("create", "team/first")
        self.assertEqual(self.noted(), ["first origin"])
        self.cli("create", "team/second", "--no-hooks")
        file = self.backup_file(
            ("github.com", "team", "first"), ("github.com", "team", "third"), ("github.com", "team", "fourth"),
        )
        self.cli("restore", str(file), "--yes")
        self.assertEqual(sorted(self.noted()), ["fourth origin", "third origin"])
        remove_tree(self.root / "comGithub")
        self.cli("restore", str(file), "--yes", "--no-hooks")
        self.assertEqual(self.noted(), [])

        self.hooks({"host": "github.com", "run": ["note", "fail"]})
        out = self.cli("create", "team/fifth", code=1)
        self.assertIn("Hook note failed", out.stderr)
        self.assertNotIn("To finish cloning", out.stderr)
        self.assertTrue((self.root / "comGithub/team/fifth/.git").exists())

    def test_invalid_hooks_stop_before_anything_is_created(self):
        self.fork_github()
        for hook in (
            {"host": "github.com", "run": []},
            {"host": "https://github.com", "run": ["note"]},
            {"host": "github.com", "namespace": "team/", "run": ["note"]},
            {"host": "github.com", "namespaces": "team", "run": ["note"]},
        ):
            self.hooks(hook)
            for args in (["clone", "team/tool"], ["create", "team/tool"], ["fork", "team/tool"]):
                with self.subTest(hook=hook, args=args):
                    self.assertIn("Cannot read the hooks", self.cli(*args, code=1).stderr)
        self.assertFalse((self.home / "calls").exists())
        self.assertFalse((self.root / "comGithub").exists())
        self.cli("clone", "team/tool", "--no-hooks")

    def test_layout_validation_reports_unowned_and_overdeep_markers(self):
        self.tool("gh", "exit 0")
        (self.root / "comGithub/orphan/.git").mkdir(parents=True)
        deep = self.root / "comGithub"
        for depth in range(12):
            deep = deep / f"group{depth}"
        (deep / ".git").mkdir(parents=True)
        for i in range(6):
            (self.root / f"comGithub/z{i}/empty").mkdir(parents=True)
        result = json.loads(self.cli("validate", "--json").stdout)
        hint = next(c for c in result["checks"] if c["name"] == "layout")
        self.assertEqual(hint["severity"], "warn")
        for text in ["0 repos", "no namespace", "deeper", "more)"]:
            self.assertIn(text, hint["message"])
        self.assertEqual(self.cli("list", "--format", "path").stdout, "")

    def test_strict_status_renders_selected_repositories_before_failing(self):
        clean = self.repo("comGithub/team/clean")
        dirty = self.repo("comGithub/team/dirty")
        file = dirty / "change"
        file.write_text("first")
        self.git(dirty, "config", "status.showUntrackedFiles", "no")
        for state in ("untracked", "staged", "unstaged"):
            with self.subTest(state=state):
                if state == "staged":
                    self.git(dirty, "add", "change")
                if state == "unstaged":
                    self.git(dirty, "commit", "-qm", "add change")
                    file.write_text("second")
                rows = json.loads(self.cli("status", "--strict", "--format", "json", code=1).stdout)
                self.assertEqual([(r["repo"], r["status"]["dirty"]) for r in rows],
                                 [(clean.name, False), (dirty.name, True)])
        self.assertIn("dirty", self.cli("status", "--strict", code=1).stdout)
        self.cli("status")
        self.cli("status", "--strict", "--forge", "github", "--filter", "team", "--query", "clean")
        self.assertEqual(json.loads(self.cli("status", "--strict", "--query", "absent",
                                            "--format", "json").stdout), [])

    def test_status_and_sync_use_the_selected_checkout_root(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({"root": "client" if WINDOWS else "client:archive"}))
        project = self.repo(("client" if WINDOWS else "client:archive") + "/comGithub/team/project")
        row, = json.loads(self.cli("status", "--strict", "--format", "json").stdout)
        self.assertFalse(row["status"]["dirty"])
        self.assertEqual(self.cli("sync", "--dry-run").stdout.strip(), "Would fetch team/project")

        other = self.root / "other-checkout"
        other.mkdir()
        self.git(project, "config", "core.worktree", str(other))
        row, = json.loads(self.cli("status", "--strict", "--format", "json", code=1).stdout)
        self.assertIsNone(row["status"])
        self.assertIn("checkout", row["error"])
        preview = self.cli("sync", "--dry-run", code=1)
        self.assertNotIn("Would fetch", preview.stdout)

    def test_status_and_sync_honor_git_checkout_ownership(self):
        project = self.repo("comGithub/team/project")
        # Ask Git to exercise its normal ownership check without needing root or chown.
        self.env["GIT_TEST_ASSUME_DIFFERENT_OWNER"] = "true"
        row, = json.loads(self.cli("status", "--strict", "--format", "json", code=1).stdout)
        self.assertIsNone(row["status"])
        self.assertIn("ownership", row["error"])
        refused = self.cli("sync", "--dry-run", code=1)
        self.assertNotIn("Would fetch", refused.stdout)

        self.git(self.home, "config", "--global", "--add", "safe.directory", str(project))
        row, = json.loads(self.cli("status", "--strict", "--format", "json").stdout)
        self.assertIsNone(row["error"])
        self.assertFalse(row["status"]["dirty"])
        self.assertIn("Would fetch team/project", self.cli("sync", "--dry-run").stdout)

    def test_status_reports_inspection_errors_alongside_healthy_rows(self):
        enclosing = self.repo("enclosing")
        (enclosing / ".git/info/exclude").write_text("*\n")
        (self.root / "forgemap.config.json").write_text(json.dumps({"root": str(enclosing)}))
        (enclosing / "comGithub/team/broken/.git").mkdir(parents=True)
        self.repo("enclosing/comGithub/team/healthy")
        for flags in [(), ("--strict",)]:
            pretty = self.cli("status", *flags, code=1).stdout
            self.assertIn("broken", pretty)
            self.assertIn("healthy", pretty)
            rows = json.loads(self.cli("status", "--format", "json", *flags, code=1).stdout)
            self.assertEqual([r["repo"] for r in rows], ["broken", "healthy"])
            self.assertIsNone(rows[0]["status"])
            self.assertTrue(rows[0]["error"])
            self.assertIsNone(rows[1]["error"])
        preview = self.cli("sync", "--dry-run", "--pull", code=1)
        self.assertIn("Would pull team/healthy", preview.stdout)
        self.assertNotIn("team/broken", preview.stdout)
        self.assertIn("broken", preview.stderr)
        self.cli("sync", "--query", "broken", code=1)
        preview = self.cli("sync", "--dry-run", code=1)
        self.assertIn("Would fetch team/healthy", preview.stdout)
        self.assertNotIn("team/broken", preview.stdout)
        rows = json.loads(self.cli("status", "--worktrees", "--strict", "--format", "json", code=1).stdout)
        self.assertEqual([(r["repo"], r["status"] is None) for r in rows], [
            ("broken", True), ("healthy", False),
        ])

    def test_sync_preview_lists_selected_repos_without_fetching_or_pulling(self):
        self.repo("comGithub/team/clean")
        dirty = self.repo("comGithub/team/dirty")
        self.repo("comGithub/other/ignored")
        (dirty / "untracked").touch()
        self.git(dirty, "config", "status.showUntrackedFiles", "no")
        self.tool("git", """
case "$1" in
    fetch|pull) echo "$1" >> "$HOME/network-commands"; exit 1 ;;
esac
exec /usr/bin/git "$@"
""")
        selection = ["--forge", "github", "--filter", "team"]
        fetch = self.cli("sync", "--dry-run", *selection).stdout
        self.assertIn("Would fetch team/clean", fetch)
        self.assertIn("Would fetch team/dirty", fetch)
        self.assertNotIn("other/ignored", fetch)
        pull = self.cli("sync", "--dry-run", "--pull", *selection).stdout
        self.assertIn("Would pull team/clean", pull)
        self.assertIn("Would skip team/dirty (dirty)", pull)
        self.assertNotIn("other/ignored", pull)
        narrowed = self.cli("sync", "--dry-run", "--query", "clean", *selection).stdout
        self.assertEqual(narrowed.strip(), "Would fetch team/clean")
        self.assertFalse((self.home / "network-commands").exists())

    def test_sync_preview_distinguishes_matching_slugs_on_different_forges(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "forges": {
                "hub": {"type": "github", "host": "github.com", "dir": "github"},
                "lab": {"type": "gitlab", "host": "gitlab.com", "dir": "gitlab"},
            },
        }))
        self.repo("github/team/shared")
        dirty = self.repo("gitlab/team/shared")
        self.repo("gitlab/team/unique")
        (dirty / "untracked").touch()
        pull = self.cli("sync", "--dry-run", "--pull").stdout.splitlines()
        self.assertCountEqual(pull, [
            "Would pull hub:team/shared",
            "Would skip lab:team/shared (dirty)",
            "Would pull team/unique",
        ])
        self.assertEqual(self.cli("sync", "--dry-run", "--forge", "hub").stdout,
                         "Would fetch team/shared\n")

    def disk_usage(self, path):
        if WINDOWS:
            # `du` of Git for Windows rounds each file up.
            files = {}
            for folder, folders, names in os.walk(path):
                for name in [".", *folders, *names]:
                    entry = os.path.join(folder, name)
                    files[os.lstat(entry).st_ino] = allocated(entry)
            return sum(files.values())
        return int(subprocess.check_output(["du", "-sk", path], text=True).split()[0]) * 1024

    def allow(self, path):
        if WINDOWS:
            subprocess.check_output(["icacls", path, "/remove:d", "*S-1-1-0"])
        else:
            path.chmod(0o755)

    def deny(self, path, mode=0):
        if WINDOWS:
            # For the folder and everything in it: list, start, and read the attributes.
            subprocess.check_output(["icacls", path, "/deny", "*S-1-1-0:(OI)(CI)(RD,X,RA,REA)"])
            self.addCleanup(self.allow, path)
            return
        original = path.stat().st_mode
        path.chmod(mode)
        self.addCleanup(path.chmod, original)
        if os.access(path, os.R_OK | os.X_OK):
            self.skipTest("this user can read every folder")

    def test_stats_totals_repositories_per_forge_and_namespace_largest_first(self):
        (self.root / "forgemap.config.json").write_text(json.dumps({
            "forges": {
                "hub": {"type": "github", "host": "github.com", "dir": "github"},
                "lab": {"type": "gitlab", "host": "gitlab.com", "dir": "gitlab"},
            },
        }))
        sizes = {"github/alpha/tiny": 1, "github/team/small": 2, "github/team/large": 3,
                 "gitlab/group/sub/huge": 9}
        for path, mib in sizes.items():
            repo = self.repo(path)
            (repo / ".gitignore").write_text("build/\n")
            (repo / "build").mkdir()
            (repo / "build/output").write_bytes(os.urandom(mib << 20))
        used = {path: self.disk_usage(self.root / path) for path in sizes}

        stats = json.loads(self.cli("stats", "--format=json").stdout)
        self.assertEqual((stats["repositories"], stats["bytes"], stats["complete"]),
                         (4, sum(used.values()), True))
        self.assertEqual(stats["unreadable"], [])
        self.assertEqual([(f["forge"], f["repositories"]) for f in stats["forges"]],
                         [("lab", 1), ("hub", 3)])
        team, alpha = stats["forges"][1]["namespaces"]
        self.assertEqual((team["owner"], team["repositories"], team["bytes"]),
                         ("team", 2, used["github/team/small"] + used["github/team/large"]))
        self.assertEqual(alpha["owner"], "alpha")
        self.assertEqual([row["repo"] for row in team["repos"]], ["large", "small"])
        self.assertEqual(team["repos"][0], {
            "forge": "hub", "owner": "team", "repo": "large",
            "localPath": str(self.root / "github/team/large"),
            "bytes": used["github/team/large"], "error": None,
        })
        self.assertIn("repositories: 4", self.cli("stats", "--format=yaml").stdout)

        pretty = self.cli("stats").stdout
        order = [pretty.index(name) for name in ["lab", "huge", "hub", "team", "large", "small",
                                                 "alpha", "tiny", "Total"]]
        self.assertEqual(order, sorted(order))
        self.assertRegex(pretty, r"team  2 repositories  5\.\d MiB\n")
        self.assertRegex(pretty, r"Total  4 repositories  15\.\d MiB\n")

        for selection, count in [(["--forge", "hub"], 3), (["--filter", "TEAM"], 2),
                                 (["--filter", "alpha", "--filter", "lab"], 2),
                                 (["--query", "huge"], 1), (["--query", "absent"], 0)]:
            chosen = json.loads(self.cli("stats", "--format=json", *selection).stdout)
            self.assertEqual(chosen["repositories"], count, selection)
        self.assertEqual((chosen["bytes"], chosen["complete"], chosen["forges"]), (0, True, []))
        self.assertIn("No repos", self.cli("stats", "--query", "absent").stderr)

    def test_stats_counts_what_lies_below_the_main_checkout_once(self):
        def payload(path):
            path.write_bytes(os.urandom(4 << 20))

        repo = self.repo("comGithub/team/project")
        payload(repo / "data")
        os.link(repo / "data", repo / "same-data")
        payload(self.root / "elsewhere")
        (repo / "link").symlink_to(self.root / "elsewhere")
        (repo / "folder-link").symlink_to(self.root, target_is_directory=True)
        for checkout in [repo / ".worktrees/inside", self.root / "outside"]:
            self.git(repo, "worktree", "add", "-q", "--detach", checkout)
            payload(checkout / "data")
        detached = self.root / "comGithub/team/detached"
        self.git(self.root, "init", "-q", "--separate-git-dir", self.root / "store", detached)
        payload(self.root / "store/data")

        rows = json.loads(self.cli("stats", "--format=json").stdout)["forges"][0]["namespaces"][0]["repos"]
        self.assertEqual([row["repo"] for row in rows], ["project", "detached"])
        self.assertEqual(rows[0]["bytes"], self.disk_usage(repo))
        self.assertEqual(rows[0]["bytes"] >> 20, 8)
        self.assertLess(rows[1]["bytes"], 1 << 20)

    def test_stats_marks_totals_incomplete_when_a_folder_cannot_be_read(self):
        good = self.repo("comGithub/team/good")
        partial = self.repo("comGithub/team/partial")
        self.repo("comGithub/other/fine")
        (partial / "private").mkdir()
        self.deny(partial / "private")

        out = self.cli("stats", "--format=json", code=1)
        stats = json.loads(out.stdout)
        self.assertEqual((stats["repositories"], stats["complete"]), (3, False))
        owners = {n["owner"]: n for n in stats["forges"][0]["namespaces"]}
        self.assertTrue(owners["other"]["complete"])
        self.assertFalse(owners["team"]["complete"])
        self.assertEqual(owners["team"]["bytes"], self.disk_usage(good))
        unknown = owners["team"]["repos"][1]
        self.assertEqual((unknown["repo"], unknown["bytes"]), ("partial", None))
        self.assertIn(str(partial / "private"), unknown["error"])
        pretty = self.cli("stats", code=1).stdout
        self.assertIn("partial  unknown size", pretty)
        self.assertRegex(pretty, r"Total  3 repositories  .* \(incomplete\)")
        only = json.loads(self.cli("stats", "--query", "partial", "--format=json", code=1).stdout)
        self.assertIsNone(only["bytes"])
        self.cli("stats", "--filter", "other")

    def test_stats_reports_folders_that_may_hide_repositories(self):
        self.repo("comGithub/other/fine")
        self.repo("comGithub/team/good")
        hidden = self.repo("comGithub/team/hidden")
        self.deny(hidden)
        namespace = self.repo("comGithub/closed/project").parent
        self.deny(namespace)

        out = self.cli("stats", "--format=json", code=1)
        stats = json.loads(out.stdout)
        self.assertEqual((stats["repositories"], stats["complete"]), (2, False))
        self.assertCountEqual([row["localPath"] for row in stats["unreadable"]],
                              [str(hidden), str(namespace)])
        self.assertFalse(stats["forges"][0]["complete"])
        complete = {n["owner"]: n["complete"] for n in stats["forges"][0]["namespaces"]}
        self.assertEqual(complete, {"other": True, "team": False})
        self.assertIn(str(hidden), self.cli("stats", "--filter", "team", code=1).stderr)
        closed = self.cli("stats", "--filter", "Closed", "--format=json", code=1)
        self.assertIsNone(json.loads(closed.stdout)["bytes"])
        self.assertIn(str(namespace), closed.stderr)
        self.assertNotIn(str(hidden), closed.stderr)
        self.assertEqual(self.cli("stats", "--filter", "other").stderr, "")

    def test_sync_reports_failed_fetch_and_fast_forwards_from_local_remote(self):
        seed = self.repo("upstream")
        local = self.root / "comGithub/team/checkout"
        local.parent.mkdir(parents=True)
        self.git(self.root, "clone", "-q", seed, local)
        self.git(seed, "commit", "-qm", "next", "--allow-empty")
        self.cli("sync", "--sequential")
        self.assertNotEqual(
            self.git(local, "rev-parse", "HEAD"), self.git(seed, "rev-parse", "HEAD")
        )
        self.cli("sync", "--pull", "--concurrency", "2")
        self.assertEqual(self.git(local, "rev-parse", "HEAD"), self.git(seed, "rev-parse", "HEAD"))
        self.git(local, "remote", "set-url", "origin", self.root / "missing-upstream")
        self.assertIn("Failed to sync", self.cli("sync", code=1).stderr)

    def test_exec_runs_in_every_selected_main_checkout(self):
        a = self.repo("comGithub/team/a")
        b = self.repo("comGithub/team/b")
        self.repo("comGithub/other/c")
        self.git(a, "worktree", "add", "-qb", "topic", self.root / "comGithub/team/linked")
        self.tool("show", """printf '%s|' "$PWD" "$@"; cat; echo note >&2""")
        # A caller such as a Git hook must not redirect Git in the selected checkouts.
        self.env["GIT_DIR"] = str(self.root / "elsewhere")
        out = self.cli("exec", "--filter", "team", "--", "show", "$HOME *", "--format", "json")
        self.assertEqual(out.stdout, (
            f"==> github:team/a <==\n{a.as_posix()}|$HOME *|--format|json|\n"
            f"==> github:team/b <==\n{b.as_posix()}|$HOME *|--format|json|\n"
        ))
        self.assertEqual(out.stderr, "github:team/a: note\ngithub:team/b: note\n")
        rows = json.loads(self.cli("exec", "--query", "team/b", "--format", "json", "--",
                                   "git", "rev-parse", "--show-toplevel").stdout)
        self.assertEqual(rows, [{"slug": "github:team/b", "path": str(b), "stdout": f"{b.as_posix()}\n",
                                 "stderr": "", "exitCode": 0, "error": None}])
        self.assertIn("exitCode: 0", self.cli("exec", "--format", "yaml", "--", "true").stdout)

    def test_exec_continues_after_failures_and_reports_them(self):
        for name in "abcd":
            self.repo(f"comGithub/team/{name}")
        self.tool("change", """touch changed
case "$PWD" in
    */a) echo broken >&2; rm -rf ../c; exit 3 ;;
    */b) kill -9 $$ ;;
esac
printf done""")
        out = self.cli("exec", "--format", "json", "--", "change", code=1)
        rows = json.loads(out.stdout)
        killed = rows[1]["exitCode"]
        self.assertEqual([(r["slug"][-1], r["exitCode"], r["stdout"], r["stderr"]) for r in rows], [
            ("a", 3, "", "broken\n"), ("b", killed, "", ""), ("c", None, "", ""), ("d", 0, "done", ""),
        ])
        self.assertIsNone(rows[0]["error"])
        if WINDOWS:
            self.assertNotEqual(killed, 0)
        else:
            self.assertIsNone(killed)
            self.assertIn("signal", rows[1]["error"])
        self.assertIn("Cannot resolve checkout", rows[2]["error"])
        self.assertIsNone(rows[3]["error"])
        self.assertIn("3 of 4", out.stderr)
        self.assertTrue((self.root / "comGithub/team/a/changed").exists())

        # The cached selection still holds the checkout that was removed.
        out = self.cli("exec", "--", "change", code=1)
        self.assertIn("github:team/a: broken\ngithub:team/a: Exited with code 3\n", out.stderr)
        self.assertIn("github:team/c: Cannot resolve checkout", out.stderr)
        self.assertTrue(out.stdout.endswith("==> github:team/d <==\ndone\n"))
        missing = self.cli("exec", "--query", "team/d", "--", "no-such-program", code=1)
        self.assertIn("Cannot run no-such-program", missing.stderr)

    def test_exec_is_sequential_unless_concurrency_is_given(self):
        for name in "abc":
            self.repo(f"comGithub/team/{name}")
        self.tool("alone", """mkdir "$HOME/running" || exit 1
sleep 0.1
rmdir "$HOME/running"
""")
        self.cli("exec", "--", "alone")
        # The first checkout can only finish once the last one has run.
        self.tool("meet", """case "$PWD" in
    */a) n=0; until [ -e "$HOME/met" ]; do n=$((n+1)); [ $n -lt 200 ] || exit 1; sleep 0.05; done ;;
    */c) touch "$HOME/met" ;;
esac
basename "$PWD"
""")
        out = self.cli("exec", "--concurrency", "2", "--", "meet")
        self.assertEqual(out.stdout.splitlines()[1::2], ["a", "b", "c"])

    def exec_rows(self, script):
        out = self.cli("exec", "--format", "json", "--", "sh", "-c", script)
        return [(row["stdout"], row["stderr"]) for row in json.loads(out.stdout)]

    @unittest.skipIf(WINDOWS, "the shell of Git for Windows cannot reopen the pipe of another program")
    def test_exec_keeps_output_when_the_program_reopens_its_streams(self):
        self.repo("comGithub/team/a")
        self.assertEqual(
            self.exec_rows("echo one >&2; echo two | tee /dev/stderr; echo three >&2"),
            [("two\n", "one\ntwo\nthree\n")],
        )
        self.assertEqual(self.exec_rows("echo one; echo two > /dev/stdout; echo three"),
                         [("one\ntwo\nthree\n", "")])

    def test_exec_keeps_output_while_a_background_process_writes(self):
        for i in range(10):
            self.repo(f"comGithub/team/r{i}")
        rows = self.exec_rows(
            "echo first; (i=0; while [ $i -lt 20000 ]; do echo late; i=$((i+1)); done) & echo last"
        )
        self.assertEqual(len(rows), 10)
        for stdout, _ in rows:
            self.assertTrue(stdout.startswith("first\n"), stdout[:40])
            self.assertIn("last\n", stdout)

    @unittest.skipIf(WINDOWS, "uses a Unix process id; tests/windows.rs has its own")
    def test_exec_does_not_wait_for_a_background_process(self):
        self.repo("comGithub/team/a")
        (stdout, _), = self.exec_rows("sleep 25 & echo $!")
        # Fails if the process has already ended.
        os.kill(int(stdout), signal.SIGTERM)

    def test_exec_reads_large_output_on_both_streams(self):
        self.repo("comGithub/team/a")
        self.repo("comGithub/team/b")
        rows = self.exec_rows("""head -c 5000000 /dev/zero | tr '\\0' o &
head -c 5000000 /dev/zero | tr '\\0' e >&2
wait""")
        self.assertEqual([(len(o), set(o), len(e), set(e)) for o, e in rows],
                         [(5000000, {"o"}, 5000000, {"e"})] * 2)

    def test_exec_reports_failures_after_stdout_is_closed(self):
        self.repo("comGithub/team/a")
        self.repo("comGithub/team/b")
        for flags in [(), ("--format", "json")]:
            reader, writer = os.pipe()
            os.close(reader)
            out = subprocess.run(
                [os.environ["FORGEMAP_FIXTURE_BINARY"], "exec", *flags, "--",
                 "sh", "-c", "echo out; echo note >&2; exit 3"],
                env=self.env, cwd=self.root, stdin=subprocess.DEVNULL,
                stdout=writer, stderr=subprocess.PIPE, text=True, timeout=30,
            )
            os.close(writer)
            self.assertEqual(out.returncode, 1)
            self.assertIn("Failed in 2 of 2", out.stderr)
            if not flags:
                for slug in ["github:team/a", "github:team/b"]:
                    self.assertIn(f"{slug}: note\n{slug}: Exited with code 3\n", out.stderr)

    def test_exec_accepts_an_empty_selection_and_requires_a_program(self):
        self.repo("comGithub/team/a")
        none = ("exec", "--query", "absent")
        self.assertEqual(self.cli(*none, "--", "false").stdout, "")
        self.assertEqual(json.loads(self.cli(*none, "--format", "json", "--", "false").stdout), [])
        self.cli("exec", code=2)
        self.cli("exec", "false", code=2)

    def tracked(self, path, files):
        repo = self.repo(path)
        for name, content in files.items():
            (repo / name).write_bytes(content)
        self.git(repo, "add", "-A")
        return repo

    def test_grep_searches_tracked_text_in_the_working_tree(self):
        a = self.tracked("comGithub/team/a", {
            "code": b"one\na.b --flag\r\naxb\n", "image": b"\0a.b", "gone": b"a.b", ".gitignore": b"ignored",
        })
        (a / "code").write_bytes(b"new\n" + (a / "code").read_bytes())
        (a / "gone").unlink()
        for name in ("ignored", "untracked"):
            (a / name).write_text("a.b")
        self.tracked("comGithub/team/b", {"other": b"A.B\n"})
        self.tracked("comGithub/other/c", {"-x": b"a.b"})
        self.git(a, "worktree", "add", "-qb", "topic", self.root / "comGithub/team/linked")
        out = self.cli("grep", "a.b")
        self.assertEqual(out.stdout, (
            "==> github:other/c <==\n-x:1:a.b\n"
            "==> github:team/a <==\ncode:3:a.b --flag\n"
        ))
        self.assertEqual(out.stderr, "")
        rows = json.loads(self.cli("grep", "--filter", "team", "--format", "json", "--", "--flag").stdout)
        self.assertEqual(rows, [{"slug": "github:team/a", "path": str(a), "matches": [
            {"file": "code", "line": 3, "text": "a.b --flag"},
        ]}])
        self.assertIn("line: 3", self.cli("grep", "--format", "yaml", "--", "--flag").stdout)
        self.assertIn("code:4:axb\n", self.cli("grep", "--regex", "a(.)b$").stdout)
        self.assertEqual(self.cli("grep", "--ignore-case", "a.b", "--query", "team/b").stdout,
                         "==> github:team/b <==\nother:1:A.B\n")

    def test_grep_exit_codes_tell_no_match_from_failure(self):
        self.tracked("comGithub/team/a", {"f": b"text\n"})
        gone = self.tracked("comGithub/team/b", {"f": b"text\n"})
        out = self.cli("grep", "absent", code=1)
        self.assertEqual((out.stdout, out.stderr), ("", ""))
        self.assertEqual(json.loads(self.cli("grep", "absent", "--format", "json", code=1).stdout), [])
        self.assertIn("No repos selected", self.cli("grep", "text", "--query", "zzz", code=1).stderr)
        self.assertIn("single line", self.cli("grep", "text\nother", code=2).stderr)
        self.cli("grep", "text", "--config", "missing.yaml", code=2)
        self.assertIn("github:team/a: fatal:", self.cli("grep", "--regex", "(", code=2).stderr)
        # The cached selection still holds the checkout that was removed.
        remove_tree(gone)
        out = self.cli("grep", "text", code=2)
        self.assertEqual(out.stdout, "==> github:team/a <==\nf:1:text\n")
        self.assertIn("github:team/b: Cannot resolve checkout", out.stderr)
        self.assertIn("1 of 2", out.stderr)

    def test_grep_fails_if_a_forge_root_is_missing(self):
        self.several_roots()
        self.tracked("main/src/team/tool", {"f": b"text\n"})
        self.tracked("disk/src/team/away", {"f": b"text\n"})
        (self.root / "disk").rename(self.root / "unmounted")
        for pattern, found in (("text", "==> hub:team/tool <==\nf:1:text\n"), ("absent", "")):
            out = self.cli("grep", pattern, code=2)
            self.assertEqual(out.stdout, found)
            self.assertIn("Cannot read forge work", out.stderr)
        self.cli("grep", "text", "--forge", "hub")

    def test_grep_does_not_trust_the_repository(self):
        marker = self.root / "ran"
        name = "f" if WINDOWS else "f\n\x1b[2J"
        self.tool("mark", f"echo x >> '{marker}'; cat \"$1\"")
        sub = self.tracked("served", {"inner": b"text\n"})
        self.git(sub, "commit", "-qm", "inner")
        a = self.tracked("comGithub/team/a", {
            ".gitattributes": b"* diff=evil\n", name: b"\ttext \x1b]0;title\x07 \xc2\x9b \xff\n",
        })
        self.git(a, "-c", "protocol.file.allow=always", "submodule", "--quiet", "add", sub, "sub")
        for key, value in {
            "core.fsmonitor": "mark", "core.pager": "mark", "pager.grep": "true", "diff.external": "mark",
            "diff.evil.textconv": "mark", "diff.evil.command": "mark", "submodule.recurse": "true",
            "color.ui": "always", "grep.column": "true", "grep.patternType": "perl",
        }.items():
            self.git(a, "config", key, value)
        marker.unlink(missing_ok=True)
        out = self.cli("grep", "text")
        self.assertEqual(out.stdout, (
            "==> github:team/a <==\n"
            + ("f" if WINDOWS else "f\\n\\u{1b}[2J") + ":1:\ttext \\u{1b}]0;title\\u{7} \\u{9b} \ufffd\n"
        ))
        rows = json.loads(self.cli("grep", "text", "--format=json").stdout)
        self.assertEqual(rows[0]["matches"][0]["file"], name)
        self.assertFalse(marker.exists())

    def test_grep_reports_a_partial_clone_instead_of_downloading(self):
        served = self.tracked("served", {"missing": b"remote text\n"})
        self.git(served, "commit", "-qm", "files")
        self.git(served, "config", "uploadpack.allowFilter", "true")
        clone = self.root / "comGithub/team/a"
        clone.parent.mkdir(parents=True)
        self.git(self.root, "clone", "-q", "--filter=blob:none", "--no-checkout", f"file://{served}", clone)
        self.git(clone, "read-tree", "HEAD")
        # Git searches the stored object of such a file, not the working tree.
        self.git(clone, "update-index", "--assume-unchanged", "missing")
        (clone / "present").write_text("text\n")
        self.git(clone, "add", "present")
        marker = self.root / "fetched"
        self.tool("serve", f"touch '{marker}'; exec git-upload-pack \"$@\"")
        self.git(clone, "config", "remote.origin.uploadpack", "serve")
        out = self.cli("grep", "text", code=2)
        self.assertEqual(out.stdout, "==> github:team/a <==\npresent:1:text\n")
        self.assertIn("github:team/a: error: ", out.stderr)
        self.assertFalse(marker.exists())
        self.cli("grep", "absent", code=2)
        self.assertIn("missing:remote text", self.git(clone, "grep", "text"))
        self.assertTrue(marker.exists())


def run_tests(workers):
    """The CLI cases have isolated homes. Keep unittest's normal discovery and results."""
    # Explicit selections (including Windows shards) always reach unittest intact.
    if sys.platform != "linux" or os.getenv("GITHUB_ACTIONS") != "true" or sys.argv[1:] != ["-v"]:
        unittest.main()
        return

    from concurrent.futures import ThreadPoolExecutor

    def ids(suite):
        for case in suite:
            if isinstance(case, unittest.TestSuite):
                yield from ids(case)
            else:
                yield case.id().removeprefix("__main__.")

    loader = unittest.TestLoader()
    tests = list(ids(loader.loadTestsFromModule(sys.modules["__main__"])))
    if loader.errors or not tests or len(set(tests)) != len(tests):
        raise RuntimeError(f"Cannot partition the CLI tests: {loader.errors}")
    half = os.getenv("FORGEMAP_COVERAGE_HALF")
    if half:
        # Only the two jobs that select collection_workflows set this variable.
        tests = tests[("first", "second").index(half) :: 2]
        if not tests:
            raise RuntimeError(f"No CLI tests in the {half} half")
    workers = min(workers, len(tests))

    def run(index):
        group = tests[index::workers]
        return subprocess.run([sys.executable, sys.argv[0], "-v", *group]).returncode

    with ThreadPoolExecutor(workers) as pool:
        results = list(pool.map(run, range(workers)))
    print(f"Ran {len(tests)} CLI cases in {workers} groups", flush=True)
    sys.exit(int(any(results)))


if __name__ == "__main__":
    run_tests(6)
