"""The server of `forgemap ui`, as its page, other websites and other users see it."""

import http.client
import json
import os
import re
import signal
import socket
import subprocess
import sys
import threading
import time
import unittest
from urllib.parse import urlencode

from collection import WINDOWS, Fixture

REMOTE = 'echo "${2#repos/}"'
API = ("/api/checkouts", "/api/search", "/api/cleanup", "/api/stats")


class Ui(Fixture):
    def setUp(self):
        super().setUp()
        config = self.root / "forgemap.config.json"
        config.write_text("{}")
        self.env["FORGEMAP_CONFIG"] = str(config)
        self.tool("gh", REMOTE)
        self.opener('printf "%s\\n" "$@" > "$HOME/arguments"; ls -l "$1" > "$HOME/mode"; '
                    'cp "$1" "$HOME/copy"; mv "$HOME/copy" "$HOME/launch"')

    def wait(self, condition, seconds=20):
        end = time.monotonic() + seconds
        while not condition():
            self.assertLess(time.monotonic(), end, "timed out")
            time.sleep(0.02)

    def start(self, stderr=None):
        self.log = open(self.root / "log", "w+")
        self.addCleanup(self.log.close)
        flags = subprocess.CREATE_NEW_PROCESS_GROUP if WINDOWS else 0
        self.server = subprocess.Popen(
            [os.environ["FORGEMAP_FIXTURE_BINARY"], "ui"],
            env=self.env, cwd=self.root, stdin=subprocess.DEVNULL,
            stdout=self.log, stderr=stderr or self.log, creationflags=flags,
        )
        self.addCleanup(self.server.wait)
        self.addCleanup(self.server.kill)
        self.wait((self.home / "launch").exists)
        page = (self.home / "launch").read_text()
        self.port = int(re.search(r"http://127\.0\.0\.1:(\d+)/", page)[1])
        self.secret = re.search(r'name="secret" value="([0-9a-f]{32})"', page)[1]
        self.origin = f"http://127.0.0.1:{self.port}"
        (self.home / "launch").unlink()

    def stop(self):
        self.server.send_signal(signal.CTRL_BREAK_EVENT if WINDOWS else signal.SIGINT)
        self.assertEqual(self.server.wait(20), 0)

    def request(self, method, path, body=None, **changes):
        """Send what the page sends, with some headers changed or (None) left out."""
        headers = {"X-Forgemap-Secret": self.secret, "Sec-Fetch-Site": "same-origin"}
        if method == "POST":
            headers |= {"Origin": self.origin, "Content-Type": "application/json"}
        headers |= {name.replace("_", "-"): value for name, value in changes.items()}
        headers = {name: value for name, value in headers.items() if value is not None}
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
        self.addCleanup(connection.close)
        if isinstance(body, (dict, list)):
            body = json.dumps(body)
        connection.request(method, path, body, headers)
        response = connection.getresponse()
        response.text = response.read().decode()
        return response

    def api(self, path, body=None, status=200, **changes):
        out = self.request("GET" if body is None else "POST", path, body, **changes)
        self.assertEqual(out.status, status, out.text)
        return json.loads(out.text)

    def enter(self, secret, **changes):
        headers = {"X_Forgemap_Secret": None, "Origin": "null", "Sec_Fetch_Site": "cross-site",
                   "Sec_Fetch_Dest": "document",
                   "Content_Type": "application/x-www-form-urlencoded"}
        return self.request("POST", "/", urlencode({"secret": secret}), **(headers | changes))

    def raw(self, data):
        stream = socket.create_connection(("127.0.0.1", self.port), timeout=30)
        self.addCleanup(stream.close)
        stream.sendall(data)
        return stream

    def status(self, stream):
        return int(stream.recv(4096).split()[1])

    def idle(self, *names):
        return [self.repo(f"comGithub/team/{n}", f"https://github.com/team/{n}") for n in names]

    def confirm(self, *names):
        plan = self.api("/api/cleanup")
        rows = [row["repo"] for row in plan["candidates"]]
        return {"list": plan["list"], "confirmed": [rows.index(name) for name in names]}

    def test_the_secret_reaches_only_the_browser(self):
        self.idle("app")
        self.start()
        arguments = (self.home / "arguments").read_text()
        self.assertNotIn(self.secret, arguments)
        file = next(self.root.__class__(a) for a in arguments.splitlines() if a.endswith(".html"))
        if not WINDOWS:
            self.assertTrue((self.home / "mode").read_text().startswith("-rw------- "))
            self.assertEqual(file.parent.stat().st_mode & 0o777, 0o700)
        self.assertTrue(file.exists())
        # A wrong secret leaves the file for the browser.
        self.assertEqual(self.enter("0" * 32).status, 403)
        self.assertEqual(self.enter(self.secret[:-1]).status, 403)
        self.assertEqual(self.enter(self.secret, Sec_Fetch_Dest="iframe").status, 403)
        self.assertTrue(file.exists())
        page = self.enter(f" {self.secret} ")
        self.assertEqual(page.status, 200)
        self.assertFalse(file.parent.exists())
        self.assertIsNone(page.getheader("Set-Cookie"))
        self.assertIn(self.secret, page.text)
        for name in ("app.js", "app.css"):
            path = re.search(rf'"(/[0-9a-f]{{32}}/{name})"', page.text)[1]
            self.assertNotIn(self.secret, path)
            # The browser loads them without the header of the page.
            self.assertEqual(self.request("GET", path, X_Forgemap_Secret=None).status, 200)
            foreign = self.request("GET", path, X_Forgemap_Secret=None, Sec_Fetch_Site="cross-site")
            self.assertEqual(foreign.status, 403)
            self.assertEqual(self.request("GET", f"/{name}", X_Forgemap_Secret=None).status, 403)
        self.stop()
        self.log.seek(0)
        self.assertNotIn(self.secret, self.log.read())
        with self.assertRaises(OSError):
            socket.create_connection(("127.0.0.1", self.port), timeout=5)

    @unittest.skipIf(WINDOWS, "needs a Unix terminal")
    def test_the_terminal_shows_a_code_if_no_file_can_hold_the_secret(self):
        import pty

        shared = self.root / "shared"
        shared.mkdir()
        shared.chmod(0o777)
        self.env["TMPDIR"] = str(shared)
        self.opener('printf "%s\\n" "$@" > "$HOME/arguments"')
        binary = os.environ["FORGEMAP_FIXTURE_BINARY"]
        pid, terminal = pty.fork()
        if pid == 0:
            os.chdir(self.root)
            os.execve(binary, [binary, "ui"], self.env)
        self.addCleanup(os.close, terminal)
        text = ""
        while not (code := re.search(r"enter this code: ([0-9a-f]{32})", text)):
            text += os.read(terminal, 4096).decode()
        self.assertIn("writable by other users", text)
        self.port = int(re.search(r"http://127\.0\.0\.1:(\d+)/", text)[1])
        self.secret = code[1]
        self.origin = f"http://127.0.0.1:{self.port}"
        self.wait(lambda: (self.home / "arguments").exists() and (self.home / "arguments").read_text())
        self.assertEqual((self.home / "arguments").read_text(), f"{self.origin}/\n")
        # The login page sends no origin, because it never tells its address.
        self.assertEqual(self.enter(self.secret, Sec_Fetch_Site="same-origin").status, 200)
        os.write(terminal, b"\x03")
        self.assertEqual(os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]), 0)
        self.assertEqual(list(shared.iterdir()), [])

    def test_the_launch_page_is_gone_after_the_end(self):
        self.start()
        arguments = (self.home / "arguments").read_text().splitlines()
        file = next(self.root.__class__(a) for a in arguments if a.endswith(".html"))
        self.stop()
        self.assertFalse(file.parent.exists())

    def test_every_request_needs_the_secret(self):
        repo, = self.idle("app")
        self.start()
        confirmed = self.confirm("app")
        for secret in (None, "", "0" * 32, self.secret[:-1], self.secret + "0"):
            for path in (*API, "/api/nothing", "/favicon.ico", "//", "/../api/stats"):
                out = self.request("GET", path, X_Forgemap_Secret=secret)
                self.assertEqual((out.status, out.text), (403, '{"error":"Forbidden"}'), path)
            for path, body in (("/api/open", {"list": 1, "row": 0}), ("/api/delete", confirmed)):
                self.assertEqual(self.request("POST", path, body, X_Forgemap_Secret=secret).status, 403)
        # The secret counts only in the header and in the login form.
        self.assertEqual(self.request("GET", f"/api/stats?secret={self.secret}", X_Forgemap_Secret=None,
                                      Cookie=f"secret={self.secret}").status, 403)
        login = self.request("GET", "/", X_Forgemap_Secret=None)
        self.assertEqual(login.status, 403)
        self.assertNotIn(self.secret, login.text)
        self.assertNotIn("script", login.text)
        self.assertTrue(repo.exists())

    def test_other_names_and_websites_are_refused(self):
        repo, = self.idle("app")
        self.start()
        confirmed = self.confirm("app")
        hosts = ("evil.example", f"evil.example:{self.port}", "127.0.0.1", f"localhost:{self.port}",
                 f"127.0.0.1:{self.port}.", f"127.0.0.1:{self.port + 1}")
        for host in hosts:
            self.assertEqual(self.request("GET", "/api/stats", Host=host).status, 403, host)
            self.assertEqual(self.request("GET", "/", Host=host).text, '{"error":"Forbidden"}')
            self.assertEqual(self.enter(self.secret, Host=host).status, 403)
            self.assertEqual(self.request("POST", "/api/delete", confirmed, Host=host).status, 403)
        origins = (None, "null", "http://evil.example", "http://127.0.0.1", f"https://127.0.0.1:{self.port}",
                   f"http://localhost:{self.port}", f"{self.origin}/", f"{self.origin}0")
        for origin in origins:
            self.assertEqual(self.request("POST", "/api/delete", confirmed, Origin=origin).status, 403, origin)
        for site in ("cross-site", "same-site", "none"):
            self.assertEqual(self.request("POST", "/api/delete", confirmed, Sec_Fetch_Site=site).status, 403)
            self.assertEqual(self.request("GET", "/api/stats", Sec_Fetch_Site=site).status, 403)
        # A preflight gets no permission, and no response allows another origin.
        preflight = self.request("OPTIONS", "/api/delete", X_Forgemap_Secret=None, Origin="http://evil.example",
                                 Access_Control_Request_Method="POST")
        self.assertEqual(preflight.status, 403)
        page = self.enter(self.secret)
        for out in (preflight, page, self.request("GET", "/api/stats"), self.request("GET", "/")):
            headers = {name.lower(): value for name, value in out.getheaders()}
            self.assertFalse([name for name in headers if name.startswith("access-control")])
            self.assertEqual(headers["cache-control"], "no-store")
            self.assertEqual(headers["referrer-policy"], "no-referrer")
            self.assertEqual(headers["x-content-type-options"], "nosniff")
            self.assertEqual(headers["x-frame-options"], "DENY")
            policy = headers["content-security-policy"]
            self.assertIn("default-src 'none'; script-src 'self'; style-src 'self';", policy)
            self.assertIn("frame-ancestors 'none'", policy)
            self.assertNotIn("unsafe", policy)
        self.assertNotIn("<script>", page.text)
        self.assertTrue(repo.exists())

    def test_changes_need_a_post_with_json(self):
        repo, = self.idle("app")
        self.start()
        confirmed = self.confirm("app")
        for path in ("/api/delete", "/api/open"):
            for method in ("GET", "HEAD", "PUT", "DELETE"):
                self.assertEqual(self.request(method, path, json.dumps(confirmed)).status, 405)
            for kind in (None, "text/plain", "application/x-www-form-urlencoded", "multipart/form-data"):
                self.assertEqual(self.request("POST", path, confirmed, Content_Type=kind).status, 415)
        for path in API:
            self.assertEqual(self.request("POST", path, {}).status, 405)
        number = confirmed["list"]
        bad = ("", "[]", "{}", {"list": number}, {"list": number, "confirmed": []},
               {"list": number, "confirmed": [1]}, {"list": number, "confirmed": [-1]},
               {"list": number, "confirmed": [0, 99]}, {"list": number, "confirmed": [str(repo)]},
               confirmed | {"include-dirty": True}, confirmed | {"days": 0})
        for body in bad:
            self.assertEqual(self.request("POST", "/api/delete", body).status, 400, body)
        self.assertTrue(repo.exists())

    def test_only_confirmed_repositories_that_still_qualify_are_deleted(self):
        names = ("clean", "dirty", "frozen", "busy", "unpushed", "gone", "other")
        clean, dirty, frozen, busy, unpushed, gone, other = self.idle(*names)
        kept = self.repo("comGithub/team/local", "https://github.com/team/local")
        (kept / "file").touch()
        self.start()
        plan = self.api("/api/cleanup")
        self.assertEqual({row["repo"] for row in plan["candidates"]}, set(names))
        self.assertEqual([(row["repo"], row["reason"]) for row in plan["kept"]],
                         [("local", f"uncommitted changes in {kept}")])
        confirmed = self.confirm(*names[:-1])
        self.api("/api/delete", {**confirmed, "list": plan["list"]}, status=409)

        (dirty / "file").touch()
        self.git(frozen, "config", "forgemap.frozen", "true")
        self.env["GIT_COMMITTER_DATE"] = f"@{int(time.time())} +0000"
        for repo in (busy, unpushed):
            self.git(repo, "commit", "-qm", "new", "--allow-empty")
        self.git(busy, "update-ref", "refs/remotes/origin/main", "HEAD")
        self.tool("gh", f'test "$2" != repos/team/gone || {{ echo "HTTP 404" >&2; exit 1; }}\n{REMOTE}')
        result = self.api("/api/delete", confirmed)
        self.assertEqual([(row["repo"], row["path"]) for row in result["deleted"]], [("clean", str(clean))])
        self.assertEqual(result["incomplete"], [])
        self.assertEqual({row["repo"]: row["reason"] for row in result["kept"]}, {
            "dirty": f"uncommitted changes in {dirty}",
            "frozen": "frozen",
            "busy": "no longer idle",
            "unpushed": "unpushed commits",
            "gone": "remote no longer exists",
        })
        self.assertFalse(clean.exists())
        for repo in (dirty, frozen, busy, unpushed, gone, other, kept):
            self.assertTrue((repo / ".git").exists(), repo)
        # A confirmation counts once.
        self.api("/api/delete", confirmed, status=409)
        self.assertTrue(other.exists())

    def test_changes_while_the_forge_answers_keep_the_repository(self):
        names = ("clean", "dirty", "unpushed", "busy", "frozen", "origin", "replaced", "nested", "tree",
                 "module")
        repos = dict(zip(names, self.idle(*names)))
        for name in ("nested", "tree"):
            (repos[name] / ".git/info").mkdir(exist_ok=True)
            (repos[name] / ".git/info/exclude").write_text("side\n")
        self.git(repos["tree"], "worktree", "add", "-qb", "topic", "side")
        module = repos["module"]
        self.git(module, "update-index", "--add", "--cacheinfo", f"160000,{'1' * 40},lib")
        self.git(module, "commit", "-qm", "submodule")
        self.git(module, "update-ref", "refs/remotes/origin/main", "HEAD")
        (module / "lib").mkdir()
        self.start()
        confirmed = self.confirm(*names)
        self.tool("gh", f"""
cd "{repos["clean"].parent}/${{2##*/}}" || exit 1
case ${{2##*/}} in
dirty) touch work ;;
unpushed) git commit -qm new --allow-empty ;;
busy)
    unset GIT_COMMITTER_DATE
    git commit -qm new --allow-empty
    git update-ref refs/remotes/origin/main HEAD ;;
frozen) git config forgemap.frozen true ;;
origin) git remote set-url origin https://github.com/team/other ;;
replaced) cd .. && mv replaced "$HOME/before" && cp -R "$HOME/before" replaced ;;
nested) git worktree add -q --detach side ;;
tree) git -C side checkout -q --detach ;;
module) touch lib/work ;;
esac >&2
{REMOTE}""")
        result = self.api("/api/delete", confirmed)
        self.assertEqual([row["repo"] for row in result["deleted"]], ["clean"])
        self.assertEqual(result["incomplete"], [])
        replaced = "another repository is there now, or its origin changed"
        self.assertEqual({row["repo"]: row["reason"] for row in result["kept"]}, {
            "dirty": f"uncommitted changes in {repos['dirty']}",
            "unpushed": "unpushed commits",
            "busy": "no longer idle",
            "frozen": "frozen",
            "origin": replaced,
            "replaced": replaced,
            "nested": f"{repos['nested']} contains another repository or checkout at "
                      f"{repos['nested'] / 'side'}. Move or delete it first",
            "tree": "its worktrees changed",
            "module": f"uncommitted changes in {module / 'lib'} (a submodule that is not checked out)",
        })
        for name, repo in repos.items():
            self.assertEqual((repo / ".git").exists(), name != "clean", name)

    def test_the_views_show_what_the_commands_report(self):
        app, _ = self.idle("app", "web")
        self.git(app, "worktree", "add", "-q", app / ".worktrees/topic", "-b", "topic")
        (app / ".worktrees/topic/new").touch()
        (self.root / "comGithub/empty").mkdir()
        self.start()
        shown = self.api("/api/checkouts")
        self.assertEqual(shown["roots"], [str(self.root)])
        self.assertEqual(shown["forges"], ["github"])
        reported = json.loads(self.cli("status", "--worktrees", "--format=json").stdout)
        rows = [{key: row[key] for key in reported[0]} for row in shown["rows"]]
        self.assertEqual(rows, reported)
        self.assertEqual([(r["folder"], r["main"], r["web"]) for r in shown["rows"]], [
            ("app", True, "https://github.com/team/app"),
            ("topic", False, "https://github.com/team/app"),
            ("web", True, "https://github.com/team/web"),
        ])
        search = urlencode({"list": shown["list"], "query": "tap"})
        self.assertEqual(self.api(f"/api/search?{search}"), {"rows": [0, 1]})
        self.api("/api/search?list=0&query=app", status=409)
        self.assertEqual(self.api("/api/stats"), json.loads(self.cli("stats", "--format=json").stdout))
        plan = self.api("/api/cleanup")
        report = json.loads(self.cli("cleanup", "--dry-run", "--format=json").stdout)
        self.assertEqual([row["path"] for row in plan["candidates"]], report["candidates"])
        self.assertEqual([{k: row[k] for k in ("path", "reason")} for row in plan["kept"]], report["kept"])
        self.assertEqual(plan["emptyFolders"], report["emptyFolders"])

    def test_hostile_names_stay_text(self):
        names = ["a&b';$(x)"] if WINDOWS else [
            "<img src=x onerror=alert(1)>", "</script><script>alert(1)<", '";alert(1);"', "--yes",
            "line\nbreak", "\x1b[2J", "gpj‮exe", os.fsdecode(b"\xff")]
        for name in names:
            self.repo(f"comGithub/team/{name}", "https://github.com/team/app")
        self.start()
        out = self.request("GET", "/api/checkouts")
        self.assertEqual(out.getheader("Content-Type"), "application/json; charset=utf-8")
        rows = json.loads(out.text)["rows"]
        self.assertEqual(len(rows), len(names))
        for row in rows:
            self.assertRegex(row["web"], r"^https://github\.com/team/[^<>\"\s]+$")
            for text in (row["repo"], row["path"], row["folder"]):
                self.assertNotRegex(text, "[\x00-\x1f‮]")
        if not WINDOWS:
            self.assertIn("gpj\\u{202e}exe", [row["repo"] for row in rows])
            self.assertIn("\\xff", [row["repo"] for row in rows])
        page = self.enter(self.secret).text
        self.assertNotIn("onerror", page)
        confirmed = self.api("/api/cleanup")
        everything = list(range(len(confirmed["candidates"])))
        result = self.api("/api/delete", {"list": confirmed["list"], "confirmed": everything})
        self.assertEqual(len(result["deleted"]), len(names), result)

    def test_different_names_look_different(self):
        shown = {"a b": "a b", "a  b": "a  b", "a\u3164": "a\\u{3164}", "a\U000e0041": "a\\u{e0041}",
                 "a\xa0b": "a\\u{a0}b", "a": "a"}
        if not WINDOWS:
            shown |= {"a ": "a\\u{20}", " a": "\\u{20}a", "a\\u{3164}": "a\\\\u{3164}",
                      "a\u202e": "a\\u{202e}", "a\\u{202e}": "a\\\\u{202e}"}
            if sys.platform == "linux":
                shown |= {os.fsdecode(b"a\xff"): "a\\xff", os.fsdecode(b"a\xfe"): "a\\xfe", "a\ufffd": "a\ufffd"}
        for name in shown:
            self.repo(f"comGithub/team/{name}", "https://github.com/team/app")
        self.start()
        plan = self.api("/api/cleanup")
        for rows in (self.api("/api/checkouts")["rows"], plan["candidates"]):
            self.assertEqual(sorted(row["repo"] for row in rows), sorted(shown.values()))
            self.assertEqual(len({row["path"] for row in rows}), len(shown))
            for row in rows:
                self.assertTrue(row["path"].endswith(os.sep + row["repo"]), row)

    def test_a_finished_deletion_does_not_depend_on_the_cache(self):
        repo, = self.idle("app")
        self.start()
        confirmed = self.confirm("app")
        (self.home / ".cache/forgemap/scan-native-v1.json").mkdir(parents=True)
        result = self.api("/api/delete", confirmed)
        self.assertEqual(([row["repo"] for row in result["deleted"]], result["kept"]), (["app"], []))
        self.assertFalse(repo.exists())

    @unittest.skipIf(WINDOWS or os.geteuid() == 0, "needs a folder that this user cannot change")
    def test_a_partly_deleted_repository_is_not_called_kept(self):
        repo, = self.idle("app")
        (repo / "locked").mkdir()
        (repo / "locked/file").touch()
        self.git(repo, "add", ".")
        self.git(repo, "commit", "-qm", "file")
        self.git(repo, "update-ref", "refs/remotes/origin/main", "HEAD")
        (repo / "locked").chmod(0o500)
        self.addCleanup((repo / "locked").chmod, 0o700)
        self.start()
        result = self.api("/api/delete", self.confirm("app"))
        self.assertEqual((result["deleted"], result["kept"]), ([], []))
        self.assertEqual([row["repo"] for row in result["incomplete"]], ["app"])
        self.assertIn("Delete the rest of the folder yourself", result["incomplete"][0]["reason"])

    def test_open_starts_only_the_configured_editor(self):
        app, _ = self.idle("app", "web")
        self.tool("editor", 'printf "%s\\n" "$@" >> "$HOME/edited"; while [ -e "$HOME/open" ]; do sleep 0.05; done')
        self.env["EDITOR"] = "editor --flag"
        self.start()
        shown = self.api("/api/checkouts")
        target = {"list": shown["list"], "row": 0}
        (self.home / "open").touch()
        self.api("/api/open", target)
        self.assertIn("still open", self.api("/api/open", target, status=409)["error"])
        (self.home / "open").unlink()
        self.assertEqual((self.home / "edited").read_text().splitlines(), ["--flag", str(app)])
        self.api("/api/open", target | {"row": 9}, status=400)
        for more in ({"path": "/"}, {"editor": "sh"}):
            self.api("/api/open", target | more, status=400)
        self.api("/api/checkouts")
        self.api("/api/open", target, status=409)

    def test_a_missing_editor_is_reported(self):
        self.idle("app")
        self.start()
        shown = self.api("/api/checkouts")
        error = self.api("/api/open", {"list": shown["list"], "row": 0}, status=500)["error"]
        self.assertIn("Set VISUAL or EDITOR", error)

    def test_large_and_broken_requests_are_refused(self):
        self.start()
        head = f"Host: 127.0.0.1:{self.port}\r\nX-Forgemap-Secret: {self.secret}\r\n"
        post = f"POST /api/delete HTTP/1.1\r\n{head}Origin: {self.origin}\r\nContent-Type: application/json\r\n"
        cases = [
            (413, f"{post}Content-Length: 65537\r\n\r\n"),
            (413, f"{post}Content-Length: 99999999999999999999999\r\n\r\n"),
            (411, f"{post}\r\n"),
            (411, f"{post}Content-Length: -1\r\n\r\n"),
            (411, f"{post}Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n"),
            (400, f"{post}Content-Length: 2\r\nContent-Length: 3\r\n\r\n{{}}"),
            (431, f"GET /api/stats HTTP/1.1\r\n{head}X: {'x' * 40000}\r\n\r\n"),
            (431, f"GET /api/stats HTTP/1.1\r\n{head}" + "X: x\r\n" * 70 + "\r\n"),
            (400, f"GET /api/stats HTTP/1.1\r\n{head}Host: evil.example\r\n\r\n"),
            (400, f"GET /api/stats HTTP/1.1\r\n{head}{head}\r\n"),
            (403, "GET /api/stats HTTP/1.1\r\n\r\n"),
            (403, f"GET {self.origin}/api/stats HTTP/1.1\r\nHost: 127.0.0.1:{self.port}\r\n\r\n"),
            *((403, f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{self.port}\r\n\r\n") for path in ("*", "?", "x")),
            (400, "nonsense\r\n\r\n"),
        ]
        for status, data in cases:
            self.assertEqual(self.status(self.raw(data.encode())), status, data[:200])
        self.api("/api/stats")

    def test_stuck_clients_do_not_block_the_server(self):
        self.start()
        head = f"Host: 127.0.0.1:{self.port}\r\nX-Forgemap-Secret: {self.secret}\r\n"
        begun = time.monotonic()
        waiting = self.raw(b"GET / HTTP/1.1\r\n")
        body = self.raw((f"POST /api/delete HTTP/1.1\r\n{head}Origin: {self.origin}\r\n"
                         "Content-Type: application/json\r\nContent-Length: 9\r\n\r\n").encode())
        dripping = self.raw(b"GET / HTTP/1.1\r\n")
        done = threading.Event()

        def drip():
            # Each byte arrives in time, but the whole request does not.
            while not done.wait(0.5):
                try:
                    dripping.sendall(b"x")
                except OSError:
                    return

        thread = threading.Thread(target=drip)
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(done.set)
        self.api("/api/stats")
        self.assertLess(time.monotonic() - begun, 8)
        # More clients than the server accepts. The next request gets its turn after them.
        crowd = [self.raw(b"") for _ in range(40)]
        self.assertEqual([self.status(s) for s in (waiting, body, dripping)], [408] * 3)
        self.assertLess(time.monotonic() - begun, 20)
        self.api("/api/stats")
        # An unused connection just ends.
        self.assertEqual(crowd[0].recv(1), b"")

    @unittest.skipIf(WINDOWS, "the event also ends the double of gh")
    def test_the_end_stops_before_the_next_removal(self):
        first, second = self.idle("first", "second")
        # Like a terminal that was closed: every message fails.
        terminal, stderr = os.pipe()
        self.start(stderr)
        os.close(stderr)
        os.close(terminal)
        confirmed = self.confirm("first", "second")
        self.tool("gh", f'touch "$HOME/asked"; while [ ! -e "$HOME/go" ]; do sleep 0.05; done; {REMOTE}')
        results = []
        thread = threading.Thread(target=lambda: results.append(self.api("/api/delete", confirmed)))
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup((self.home / "go").touch)
        self.wait((self.home / "asked").exists)
        # One change at a time.
        self.assertIn("still running", self.api("/api/delete", confirmed, status=409)["error"])
        self.server.send_signal(signal.SIGINT)
        time.sleep(0.5)
        self.assertIsNone(self.server.poll())
        (self.home / "go").touch()
        self.assertEqual(self.server.wait(20), 0)
        thread.join()
        result, = results
        self.assertEqual(result["deleted"], [])
        self.assertEqual([row["reason"] for row in result["kept"]], ["forgemap ui was ended"] * 2)
        self.assertTrue(first.exists() and second.exists())

    @unittest.skipIf(WINDOWS, "the event also ends Git")
    def test_the_end_waits_for_a_removal_that_has_started(self):
        repo, = self.idle("app")
        (repo / ".git/info").mkdir(exist_ok=True)
        (repo / ".git/info/exclude").write_text("build\n")
        parts = [repo / f"build/{n}" for n in range(40)]
        for part in parts:
            part.mkdir(parents=True)
            for n in range(500):
                (part / str(n)).touch()
        self.start()
        confirmed = self.confirm("app")
        results = []
        thread = threading.Thread(target=lambda: results.append(self.api("/api/delete", confirmed)))
        thread.start()
        self.addCleanup(thread.join)
        while all(part.exists() for part in parts):
            time.sleep(0.001)
        self.server.send_signal(signal.SIGINT)
        self.assertEqual(self.server.wait(20), 0)
        thread.join()
        self.assertEqual([row["repo"] for row in results[0]["deleted"]], ["app"])
        self.assertFalse(repo.exists())

    def test_there_is_no_other_address_and_no_structured_output(self):
        for option in ("--host=0.0.0.0", "--port=80", "--bind=::"):
            self.cli("ui", option, code=2)
        self.assertIn("for people", self.cli("ui", "--format=json", code=1).stderr)


if __name__ == "__main__":
    unittest.main(argv=sys.argv)
