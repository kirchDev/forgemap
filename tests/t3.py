"""T3 Code integration through the public CLI and disposable local projects."""

from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import shutil
import subprocess
import threading
import time
import unittest

import collection
from mcp import Client
from collection import Fixture


class T3(Fixture):
    def setUp(self):
        super().setUp()
        self.config = self.root / "forgemap.config.json"
        self.config.write_text("{}")
        self.log = self.home / "t3.log"
        self.log.touch()
        self.first_clone = self._testMethodName in {
            "test_a_recorded_move_does_not_authorize_removal_at_the_new_path",
            "test_changed_launcher_before_removal_reports_retention",
            "test_disabled_move_preserves_the_receipt_for_deletion_after_reenabling",
            "test_uncertain_results_never_confer_ownership",
        }
        self.requests = []

    def cli(self, *args, **kwargs):
        if not self.first_clone or args[0] != "clone":
            return super().cli(*args, **kwargs)
        self.first_clone = False
        begin = time.monotonic_ns()
        wall = time.time_ns()
        try:
            return super().cli(*args, **kwargs)
        finally:
            end = time.monotonic_ns()
            count = len(self.log.read_text().splitlines())
            print("First clone", json.dumps({
                "test": self._testMethodName, "start": wall, "elapsed": end - begin,
                "commands": count, "projects": len(list(self.home.glob("project-*"))),
                "last_command": self.log.stat().st_mtime_ns - wall if count else None,
                "requests": [tick - begin for tick in self.requests],
            }), flush=True)

    def server(self):
        requests = self.requests

        class Descriptor(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                requests.append(time.monotonic_ns())
                if self.path != "/.well-known/t3/environment":
                    self.send_error(404)
                    return
                if (self.server.home / "changed").is_file():
                    self.server.environment = "another"
                if self.server.before_reply:
                    self.server.before_reply()
                self.send_response(200)
                self.end_headers()
                self.wfile.write(json.dumps({"environmentId": self.server.environment}).encode())

        server = HTTPServer(("127.0.0.1", 0), Descriptor)
        server.before_reply = None
        server.environment = "local-1"
        server.home = self.home
        self.descriptor = server
        self.addCleanup(server.server_close)
        thread = threading.Thread(target=server.serve_forever, args=(0.05,))
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(server.shutdown)
        self.env["T3_FIXTURE_PORT"] = str(server.server_port)
        self.env["T3_URL"] = f"http://127.0.0.1:{server.server_port}/mcp"
        self.tool("t3", r"""
parent_of() {
    if command -v cygpath >/dev/null; then dirname "$(cygpath -u "$1")"; else dirname "$1"; fi
}
printf '%s\n' "$*" >> "$HOME/t3.log"
case "$*" in
    "mcp url --json") [ ! -f "$HOME/stopped" ] || exit 1; printf '{"url":"%s","connect":false}\n' "$T3_URL";;
    "thread list --json --project "*)
        case "$5" in
            *unknown) echo 'Could not load projects: No T3 Code project matches' >&2; exit 1;;
        esac
        for file in "$HOME"/project-*; do
            [ -f "$file" ] || continue
            id=${file##*/}
            [ -z "$UUIDS" ] || id=${id#project-}
            # This runs for every project. Unlike `cat`, `read` starts no process.
            IFS= read -r path < "$file"
            if [ "$5" = "$id" ] || [ "$5" = "$path" ]; then
                if [ -n "$PRECHECK" ] && [ -d "$path" ]; then
                    case "$path:$5" in
                        *one:"$id") echo '[{"archived":true}]'; exit 0;;
                        *two:"$path") exit 1;;
                    esac
                fi
                if [ -n "$PROBE" ] && [ ! -e "$path" ]; then
                    case "$PROBE:$5" in
                        archive:"$id") echo '[{"archived":true}]'; exit 0;;
                        thread:"$path") echo '[{"threadId":"active"}]'; exit 0;;
                        malformed:"$path") echo '{}'; exit 0;;
                        warning:"$id") echo "partial list" >&2;;
                        moved:"$path") exit 1;;
                        changed:"$path") touch "$HOME/changed";;
                        stopped:"$path") touch "$HOME/stopped";;
                        reused:"$path") mkdir "$path";;
                        parent:"$path") mv "$(parent_of "$path")" "$HOME/previous"; mkdir "$(parent_of "$path")";;
                        receipt:"$path") echo '{}' > "$HOME/.local/state/forgemap/t3.json";;
                        swapped:"$path")
                            file="$HOME/.local/state/forgemap/t3.json"
                            mv "$file" "$file.old"; cp "$file.old" "$file";;
                    esac
                fi
                echo '[]'; exit 0
            fi
        done
        echo "No T3 Code project matches '$5'. Pass a project id or a path inside a project." >&2
        exit 1;;
    "project add "*)
        # forgemap serializes registrations. Keep the sequence across removals
        # and distinguish servers that share a receipt file.
        counter="$HOME/.t3-sequence"
        number=0
        if [ -f "$counter" ]; then read -r number < "$counter" || exit 1; fi
        number=$((number + 1))
        echo "$number" > "$counter" || exit 1
        id=project-$T3_FIXTURE_PORT-$number
        file=$id
        if [ -n "$UUIDS" ]; then
            id=$(printf '3100abaa-9280-4320-849b-%05d%07d' "$T3_FIXTURE_PORT" "$number")
            file=project-$id
        fi
        set -C
        printf '%s' "$3" > "$HOME/$file" || exit 1
        case "$3" in
            *timeout) sleep 60;;
            *ambiguous) echo "Unexpected reply"; exit 0;;
            *interrupted) exit 2;;
            *race) echo "An active project already exists for '$3'." >&2; exit 1;;
        esac
        echo "Added project $id (example) at $3.";;
    "project remove "*)
        [ "$#" = 3 ] && [ -f "$HOME/project-$3" ] || exit 2
        IFS= read -r path < "$HOME/project-$3"
        [ ! -e "$path" ] && [ -d "$(parent_of "$path")" ] || exit 3
        [ -z "$(ls -A)" ] && [ "$PWD" != "$HOME" ] || exit 4
        case "$REPLY" in
            subagent) echo "ProjectNotEmptyError: Project $3 has threads" >&2; exit 1;;
            slow) sleep 60;;
            live) echo "Removed project $3 (example)."; exit 0;;
            wrong) echo "Removed project other (example)."; exit 0;;
            odd) echo "done"; exit 0;;
            transport) echo "network error" >&2; exit 1;;
        esac
        rm "$HOME/project-$3"
        echo "Removed project $3 (example).";;
    *) echo unexpected >> "$HOME/t3.log"; exit 2;;
esac
""")
        self.addCleanup(self.check_calls)

    def check_calls(self):
        for call in self.log.read_text().splitlines():
            self.assertTrue(call.startswith(("mcp url --json", "thread list --json --project ",
                                             "project add ", "project remove ")), call)
            self.assertNotIn("--force", call)

    def adds(self):
        return [line.removeprefix("project add ") for line in self.log.read_text().splitlines()
                if line.startswith("project add ")]

    def test_project_ids_survive_reuse_of_a_shell_pid(self):
        self.server()
        # POSIX subshells keep the same $$. Exercise reuse without waiting
        # for the operating system to recycle an actual process ID.
        script = """
for path in one two; do
    (set -- project add "$path"; . ./tools/t3) || exit 1
done
"""
        for uuids in ("", "1"):
            with self.subTest(uuids=uuids):
                subprocess.run([collection.BASH, "-c", script], check=True, cwd=self.root,
                               env={**self.env, "UUIDS": uuids}, stdout=subprocess.PIPE)
                projects = list(self.home.glob("project-*"))
                values = [p.read_text() for p in projects]
                for project in projects:
                    project.unlink()
                self.assertCountEqual(values, ["one", "two"])

    def test_command_help_explains_automatic_registration(self):
        for command in ("clone", "create", "fork", "restore", "import", "sync", "mcp"):
            with self.subTest(command=command):
                help_text = " ".join(self.cli(command, "--help").stdout.split())
                self.assertIn("T3 Code", help_text)
                self.assertIn("integrations.t3code to false", help_text)
                if command == "sync":
                    self.assertIn("every selected main checkout", help_text)
                    self.assertIn("--changed limits only the report", help_text)
                if command == "import":
                    self.assertIn("even with --no-write-config", help_text)

    def test_sync_once_per_path_across_processes(self):
        self.server()
        origin = self.repo("origin").as_uri()
        paths = [self.repo("comGithub/team/" + name, origin) for name in ("one", "two")]
        for case in ("manual", "archived", "covered"):
            path = self.repo("comGithub/team/" + case, origin)
            (self.home / ("project-" + case)).write_text(str(path))
        self.mirror("comGithub/team/mirror", origin)
        self.git(paths[0], "worktree", "add", "-qb", "linked", str(paths[0].parent / "linked"))
        # Avoid a race between two Git processes updating the same refs.
        self.tool("git", 'if [ "$1" = fetch ]; then exit 0; fi\nexec /usr/bin/git "$@"')
        with ThreadPoolExecutor(2) as pool:
            list(pool.map(lambda _: self.cli("sync"), range(2)))
        self.cli("sync")
        self.assertCountEqual(self.adds(), list(map(str, paths)))
        receipts = json.loads((self.home / ".local/state/forgemap/t3.json").read_text())
        self.assertCountEqual([row["path"] for row in receipts], list(map(str, paths)))
        project = next(p for p in self.home.glob("project-*") if p.read_text() == str(paths[0]))
        project.unlink()
        self.cli("sync")
        self.assertEqual(self.adds()[2:], [str(paths[0])])

    fork_github = collection.Collection.fork_github
    fork_json = collection.Collection.fork_json
    fork_list = collection.Collection.fork_list

    def test_checkout_commands_register_after_successful_hooks(self):
        self.server()
        self.fork_github()
        self.cli("fork", "team/tool")
        self.tool("gh", """[ "$2" = clone ] || exit 0
git init -q "$4" && git -C "$4" remote add origin "git@github.com:$3.git" """)
        self.cli("create", "team/created")
        self.repo("comGithub/team/existing", "git@github.com:team/existing.git")
        self.cli("clone", "team/new", "team/existing")
        self.cli("restore", str(collection.Collection.backup_file(
            self, ("github.com", "team", "restored"))), "--yes")
        collection.Collection.hooks(self, {"host": "github.com", "run": ["note", "fail"]})
        self.assertIn("Hook note failed", self.cli("clone", "team/failed", code=1).stderr)
        self.assertCountEqual(self.adds(), [str(self.root / "comGithub" / name) for name in
                              ("Me/tool", "team/created", "team/new", "team/existing", "team/restored")])
        self.assertEqual(self.log.read_text().count("mcp url --json"), 4)

    def test_duplicate_clone_skips_registration_after_hook_failure(self):
        self.server()
        self.tool("gh", 'git init -q "$4" && git -C "$4" remote add origin "git@github.com:$3.git"')
        collection.Collection.hooks(self, {"host": "github.com", "namespace": "bad",
                                           "run": ["note", "fail"]})
        for flags in ([], ["--sequential"]):
            for prefix in ("", "https://github.com/"):
                with self.subTest(flags=flags, prefix=prefix):
                    name = ("serial" if flags else "default") + ("-url" if prefix else "-slug")
                    failed = "bad/" + name
                    good = "good/" + name
                    existing = "bad/existing-" + name
                    present = self.repo("comGithub/" + existing, "https://github.com/" + existing)
                    self.log.write_text("")
                    out = self.cli("clone", failed, prefix + failed, good, existing,
                                   "--format=json", *flags, code=1)
                    error, duplicate, new, old = json.loads(out.stdout)
                    self.assertIn("Hook note failed", error["error"])
                    self.assertEqual(collection.Collection.noted(self), [name + " fail"])
                    self.assertEqual(duplicate["path"], str(self.root / "comGithub" / failed))
                    self.assertEqual(new["path"], str(self.root / "comGithub" / good))
                    self.assertEqual(old["path"], str(present))
                    self.assertCountEqual(self.adds(), [new["path"], old["path"]])
                    self.assertNotIn(duplicate["path"], self.log.read_text())
                    receipts = json.loads((self.home / ".local/state/forgemap/t3.json").read_text())
                    self.assertNotIn(duplicate["path"], [row["path"] for row in receipts])

    def test_registration_opt_out_for_existing_mcp_clones_and_import_without_config_writes(self):
        self.server()
        existing = self.repo("comGithub/team/tool", "https://github.com/team/tool")
        imported = self.repo("collection/hub/team/app", "https://github.com/team/app")
        for enabled in (False, "auto"):
            self.config.write_text(json.dumps({"integrations": {"t3code": enabled}}))
            client = Client(self, "--config", str(self.config))
            client.initialize()
            client.report("clone_repository", repository="team/tool")
            client.close()
            self.cli("import", self.root / "collection", "--no-write-config", "--no-remote-check")
            self.assertFalse((self.root / "collection/forgemap.config.yaml").exists())
            if not enabled:
                self.assertEqual(self.log.read_text(), "")
        self.assertEqual(self.adds(), [str(existing), str(imported)])

    def test_import_registers_only_final_checkouts(self):
        self.server()
        folder = self.root / "collection"
        self.repo("collection/hub/old/tool", "https://github.com/team/tool.git")
        (folder / "hub/team/plain").mkdir(parents=True)
        out = self.cli("import", folder, "--fix", "--format=json", "--no-remote-check")
        self.assertEqual(len(json.loads(out.stdout)["applied"]), 1)
        self.assertEqual(self.adds(), [str(folder / "hub/team/tool")])
        self.assertNotIn("plain", self.log.read_text())

    def test_consecutive_moves_report_only_the_new_checkout_path(self):
        self.server()
        first = self.repo("comGithub/team/alpha", "git@github.com:team/alpha.git")
        self.cli("clone", "team/alpha")
        [project] = self.home.glob("project-*")
        self.log.write_text("")
        for before, after in (("alpha", "beta"), ("beta", "gamma")):
            self.git(first.with_name(before), "remote", "set-url", "origin",
                     f"git@github.com:team/{after}.git")
            out = self.cli("move", "team/" + before, "--no-remote-check")
            self.assertIn(project.name, out.stderr)
            self.assertIn(str(first.with_name(after)), out.stderr)
            self.assertNotIn(str(first.with_name(before)), out.stderr)
        self.assertEqual(self.log.read_text(), "")
        self.assertEqual(project.read_text(), str(first))

    def test_disabled_move_preserves_the_receipt_for_deletion_after_reenabling(self):
        self.server()
        self.tool("gh", 'github_repo "${2#repos/}"')
        old = self.repo("comGithub/team/old", "https://github.com/team/old")
        self.cli("clone", "team/old")
        [project] = self.home.glob("project-*")
        self.log.write_text("")
        self.config.write_text('{"integrations":{"t3code":false}}')
        self.git(old, "remote", "set-url", "origin", "https://github.com/team/new")
        out = self.cli("move", "team/old", "--no-remote-check")
        self.assertIn(project.name, out.stderr)
        self.assertIn(str(old.with_name("new")), out.stderr)
        self.config.write_text("{}")
        self.assertIn(project.name, self.cli("delete", "team/new", "--yes").stderr)
        self.assertEqual(self.log.read_text(), "")

    def test_case_only_move_follows_the_checkout_but_not_its_replacement(self):
        self.server()
        old = self.repo("comGithub/team/tool", "https://github.com/team/tool")
        self.cli("clone", "team/tool")
        [project] = self.home.glob("project-*")
        self.log.write_text("")
        self.git(old, "remote", "set-url", "origin", "https://github.com/team/Tool")
        out = self.cli("move", "team/tool", "--no-remote-check")
        self.assertIn(project.name, out.stderr)
        new = old.with_name("Tool")
        [receipt] = json.loads((self.home / ".local/state/forgemap/t3.json").read_text())
        self.assertEqual(receipt["path"], str(new))

        new.rename(self.root / "kept")
        self.repo("comGithub/team/Tool", "https://github.com/team/other")
        self.assertNotIn(project.name, self.cli("move", "team/Tool", "--no-remote-check").stderr)
        self.assertEqual(self.log.read_text(), "")

    def test_receipts_follow_moves_and_protect_replacements(self):
        self.server()
        self.env["XDG_STATE_HOME"] = str(self.root / "state")
        old = self.repo("comGithub/team/old", "git@github.com:team/old.git")
        new = old.with_name("new")
        self.cli("clone", "team/old")
        self.git(old, "remote", "set-url", "origin", "git@github.com:team/new.git")
        [project] = self.home.glob("project-*")
        self.log.write_text("")
        self.assertNotIn(project.name, self.cli("move", "team/old", "--dry-run",
                                                "--no-remote-check").stderr)
        self.assertIn(project.name, self.cli("move", "team/old", "--no-remote-check").stderr)
        self.assertEqual(self.log.read_text(), "")
        self.git(new, "remote", "set-url", "origin", self.repo("origin").as_uri())
        self.assertIn(project.name, self.cli("sync").stderr)
        self.assertEqual(self.adds(), [])
        self.assertEqual(project.read_text(), str(old))
        [receipt] = json.loads((self.root / "state/forgemap/t3.json").read_text())
        self.assertEqual((receipt["environment"], receipt["project"], receipt["path"]),
                         ("local-1", project.name, str(new)))
        self.descriptor.environment = "local-2"
        self.cli("sync")
        self.assertEqual(self.adds(), [str(new)])
        self.descriptor.environment = "local-1"
        for other in self.home.glob("project-*"):
            if other != project:
                other.unlink()
        self.log.write_text("")
        new.rename(self.root / "kept")
        self.repo("comGithub/team/new", (self.root / "origin").as_uri())
        self.cli("sync")
        self.assertEqual(self.adds(), [str(new)])

    def test_disabled_registration_still_reports_retained_projects(self):
        self.server()
        self.tool("gh", 'github_repo "${2#repos/}"')
        old = self.repo("comGithub/team/old", "https://github.com/team/old")
        idle = self.repo("comGithub/team/idle", "https://github.com/team/idle")
        self.cli("clone", "team/old", "team/idle")
        projects = {p.read_text(): p.name for p in self.home.glob("project-*")}
        self.log.write_text("")
        self.config.write_text('{"integrations":{"t3code":false}}')

        self.git(old, "remote", "set-url", "origin", "https://github.com/team/new")
        moved = self.cli("move", "team/old", "--no-remote-check")
        deleted = self.cli("delete", "team/new", "--yes")
        cleaned = self.cli("cleanup", "--yes", "--format=json")
        self.assertEqual(len(json.loads(cleaned.stdout)["deleted"]), 1)
        self.assertEqual(self.log.read_text(), "")
        self.assertEqual({p.read_text(): p.name for p in self.home.glob("project-*")}, projects)
        for command, out, path in (("move", moved, old), ("delete", deleted, old),
                                   ("cleanup", cleaned, idle)):
            with self.subTest(command=command):
                expected = projects[str(path)]
                self.assertIn(expected, out.stderr)
                self.assertNotIn(expected, out.stdout)

    def test_removal_only_reports_receipts_for_deleted_checkouts(self):
        self.server()
        self.tool("gh", 'github_repo "${2#repos/}"')
        projects = {}
        for name in ("delete", "idle", "keep"):
            repo = self.repo("comGithub/team/" + name, "https://github.com/team/" + name)
            self.cli("clone", "team/" + name)
            projects[name] = next(p.name for p in self.home.glob("project-*")
                                  if p.read_text() == str(repo))
        self.cli("freeze", "team/keep")
        self.log.write_text("")
        self.assertNotIn(projects["delete"], self.cli("delete", "team/delete", "--dry-run").stderr)
        self.assertIn(projects["delete"], self.cli("delete", "team/delete", "--yes").stderr)
        out = self.cli("cleanup", "--yes", "--format=json")
        self.assertEqual(len(json.loads(out.stdout)["deleted"]), 1)
        self.assertIn(projects["idle"], out.stderr)
        self.assertNotIn(projects["keep"], out.stderr)
        self.assertEqual(self.log.read_text(), "")

    def removal_checkouts(self, *names):
        self.server()
        self.tool("gh", 'github_repo "${2#repos/}"')
        self.env["UUIDS"] = "1"
        repos = []
        # Cleanup visits the oldest commit first. Give each checkout a distinct date.
        for year, name in enumerate(names, 2016):
            self.env["GIT_COMMITTER_DATE"] = f"{year}-01-02T03:04:05Z"
            repos.append(self.repo(f"comGithub/team/{name}", f"https://github.com/team/{name}"))
        out = self.cli("clone", *("team/" + name for name in names))
        self.projects = {p.name.removeprefix("project-"): p.read_text() for p in self.home.glob("project-*")}
        self.assertCountEqual(self.projects.values(), map(str, repos), out.stderr)
        self.receipts = self.home / ".local/state/forgemap/t3.json"
        rows = json.loads(self.receipts.read_bytes())
        self.assertCountEqual([(r["environment"], r["project"], r["path"]) for r in rows],
                              [(self.descriptor.environment, project, path)
                               for project, path in self.projects.items()])
        self.log.write_text("")
        return repos

    def assert_t3_unchanged(self, out, before):
        self.assertEqual(self.receipts.read_bytes(), before)
        self.assertEqual(self.log.read_text(), "")
        self.assertEqual({p.name.removeprefix("project-"): p.read_text() for p in self.home.glob("project-*")}, self.projects)
        self.assertNotIn("T3 Code project", out.stdout)
        for project in self.projects:
            self.assertNotIn(project, out.stdout)

    def removals(self):
        return [line for line in self.log.read_text().splitlines() if line.startswith("project remove ")]

    def check_two_environments(self, disabled):
        one, two = self.removal_checkouts("one", "two")
        # Give the second server an empty project list, keeping ForgeMap's receipts.
        for project in self.projects:
            (self.home / ("project-" + project)).rename(self.home / ("first-" + project))
        self.descriptor.environment = "local-2"
        self.cli("clone", "team/one", "team/two")
        before = self.receipts.read_bytes()
        rows = json.loads(before)
        self.log.write_text("")
        if disabled:
            self.config.write_text('{"integrations":{"t3code":false}}')
        reason = "integration disabled" if disabled else "ambiguous receipts"
        for args, path in ((("delete", "team/one"), one), (("cleanup",), two)):
            with self.subTest(command=args[0]):
                matches = [r for r in rows if r["path"] == str(path)]
                self.assertCountEqual([r["environment"] for r in matches], ["local-1", "local-2"])
                projects = {r["project"] for r in matches}
                self.assertEqual(len(projects), 2)
                out = self.cli(*args, "--yes", "--format=json")
                self.assertFalse(path.exists())
                self.assertEqual(self.log.read_text(), "")
                self.assertEqual(self.receipts.read_bytes(), before)
                for project in projects:
                    self.assertNotIn(project, out.stdout)
                    notice = f"T3 Code project {project} for {path}: retained ({reason})."
                    self.assertEqual(out.stderr.count(notice), 1, out.stderr)

    def test_ambiguous_receipts_report_each_project(self):
        self.check_two_environments(False)

    def test_disabled_integration_reports_each_project(self):
        self.check_two_environments(True)

    def intercept_checkout(self, probe, action):
        # The second forge response precedes T3 preparation. Intercept just one Git read.
        for marker in ("first", "pending", "pair", "triggered"):
            (self.home / marker).unlink(missing_ok=True)
        self.tool("gh", r"""
if [ -f "$HOME/first" ]; then touch "$HOME/pending"; else touch "$HOME/first"; fi
github_repo "${2#repos/}"
""")
        self.tool("git", r"""
if [ -f "$HOME/pending" ] && [ ! -f "$HOME/triggered" ]; then
    if [ "$*" = "rev-parse --path-format=absolute --git-dir --git-common-dir" ]; then
        touch "$HOME/pair"
    fi
    if """ + probe + r"""; then
        touch "$HOME/triggered"
        """ + action + r"""
    fi
fi
exec /usr/bin/git "$@"
""")

    def check_git_refusal(self, probe, action):
        one, two = self.removal_checkouts("one", "two")
        before = self.receipts.read_bytes()
        for args, path in ((("delete", "team/one"), one), (("cleanup",), two)):
            with self.subTest(command=args[0]):
                self.intercept_checkout(probe, action)
                out = self.cli(*args, "--yes", "--format=json")
                self.assertTrue((self.home / "triggered").is_file())
                self.assertFalse(path.exists())
                self.assertEqual(json.loads(out.stdout)["deleted"], True if path == one else [str(two)])
                self.assert_t3_unchanged(out, before)
                project = next(p for p, target in self.projects.items() if target == str(path))
                self.assertIn(f"T3 Code project {project} for {path}: retained", out.stderr)

    def test_failed_checkout_root_keeps_project(self):
        self.check_git_refusal('[ -f "$HOME/pair" ] && [ "$*" = "rev-parse --show-toplevel" ]', "exit 128")

    def test_different_checkout_root_keeps_project(self):
        self.check_git_refusal('[ -f "$HOME/pair" ] && [ "$*" = "rev-parse --show-toplevel" ]',
                               'echo "$HOME"; exit 0')

    def test_empty_git_directories_keep_project(self):
        self.check_git_refusal('[ -f "$HOME/pair" ]', "exit 0")

    def test_redirected_git_directories_keep_project(self):
        other = self.repo("other")
        self.env["OTHER"] = str(other)
        self.check_git_refusal('[ -f "$HOME/pair" ]', 'exec /usr/bin/git -C "$OTHER" "$@"')

    def test_incomplete_git_directories_keep_project(self):
        self.check_git_refusal('[ -f "$HOME/pair" ]', 'echo "$PWD/.git"; exit 0')

    def test_distinct_worktree_directories_keep_project(self):
        self.check_git_refusal('[ -f "$HOME/pair" ]', 'echo "$PWD/.git"; echo "$HOME"; exit 0')

    def test_separate_git_directory_allows_removal(self):
        one, two = self.removal_checkouts("one", "two")
        # Git lists the external metadata directory as the worktree. Supply the actual
        # root to the local deletion gate, leaving every rev-parse to real Git.
        self.tool("git", r"""
if [ "$*" = "worktree list --porcelain -z" ]; then
    printf 'worktree %s\0HEAD %s\0branch refs/heads/main\0\0' "$PWD" "$(/usr/bin/git rev-parse HEAD)"
    exit 0
fi
exec /usr/bin/git "$@"
""")
        for args, path in ((("delete", "team/one"), one), (("cleanup",), two)):
            with self.subTest(command=args[0]):
                directory = self.home / (path.name + " metadata")
                self.git(path, "init", "-q", "--separate-git-dir", directory)
                self.assertTrue((path / ".git").is_file())
                project = next(p for p, target in self.projects.items() if target == str(path))
                self.log.write_text("")
                out = self.cli(*args, "--yes", "--format=json")
                self.assertFalse(path.exists())
                self.assertTrue(directory.is_dir())
                self.assertEqual(self.removals(), ["project remove " + project], out.stderr)
        self.assertEqual(json.loads(self.receipts.read_text()), [])

    def test_concurrent_registration_in_another_environment_keeps_both_projects(self):
        one, two = self.removal_checkouts("one", "two")
        other = T3()
        other.setUp()
        self.addCleanup(other.doCleanups)
        other.server()
        other.descriptor.environment = "local-2"
        other.env.update(UUIDS="1", XDG_STATE_HOME=str(self.home / ".local/state"))
        other.tool("gh", 'github_repo "${2#repos/}"')
        for args, path in ((("delete", "team/one"), one), (("cleanup",), two)):
            with self.subTest(command=args[0]), ThreadPoolExecutor(1) as pool:
                resume = self.home / "resume"
                resume.unlink(missing_ok=True)
                self.intercept_checkout('[ -f "$HOME/pair" ]', 'while [ ! -f "$HOME/resume" ]; do sleep 0.05; done')
                pending = pool.submit(self.cli, *args, "--yes", "--format=json")
                try:
                    for _ in range(1200):
                        if (self.home / "triggered").is_file() or pending.done():
                            break
                        time.sleep(0.05)
                    self.assertTrue((self.home / "triggered").is_file())
                    other.cli("clone", "team/" + path.name, cwd=self.root)
                    before = self.receipts.read_bytes()
                    rows = [r for r in json.loads(before) if r["path"] == str(path)]
                    self.assertCountEqual([r["environment"] for r in rows], ["local-1", "local-2"])
                    self.assertEqual(rows[0]["identity"], rows[1]["identity"])
                    self.assertNotEqual(rows[0]["project"], rows[1]["project"])
                finally:
                    resume.touch()
                out = pending.result()
                self.assertFalse(path.exists())
                self.assertEqual(json.loads(out.stdout)["deleted"], True if path == one else [str(two)])
                self.assert_t3_unchanged(out, before)
                for row in rows:
                    self.assertNotIn(row["project"], out.stdout)
                    notice = f"T3 Code project {row['project']} for {path}: retained"
                    self.assertEqual(out.stderr.count(notice), 1, out.stderr)

    def test_receipt_conflict_during_final_checks_reports_only_actual_removals(self):
        one, two = self.removal_checkouts("one", "two")
        for args, path, reply in ((("delete", "team/one"), one, 5), (("cleanup",), two, 4)):
            with self.subTest(command=args[0]):
                self.log.write_text("")
                rows = json.loads(self.receipts.read_bytes())
                row = next(r for r in rows if r["path"] == str(path))
                other = f"00000000-0000-4000-8000-{reply:012d}"
                # Match by identity alone, even though the path and environment differ.
                rows.append(dict(row, project=other, environment="local-2", path=str(self.home)))
                changed = json.dumps(rows).encode()

                def before_reply():
                    if self.log.read_text().splitlines().count("mcp url --json") == reply:
                        self.receipts.write_bytes(changed)

                self.descriptor.before_reply = before_reply
                out = self.cli(*args, "--yes", "--format=json")
                self.assertFalse(path.exists())
                self.assertEqual(self.receipts.read_bytes(), changed)
                self.assertEqual(self.removals(), ["project remove " + row["project"]] if reply == 5 else [])
                status = "removed but receipts changed" if reply == 5 else "retained"
                self.assertIn(f"T3 Code project {row['project']} for {path}: {status}", out.stderr)
                self.assertIn(f"T3 Code project {other} for {path}: retained", out.stderr)

    def test_delete_uses_only_the_receipt_uuid_after_two_independent_empty_checks(self):
        [repo] = self.removal_checkouts("tool")
        [project] = self.projects
        out = self.cli("delete", "team/tool", "--yes", "--format=json")
        self.assertIs(json.loads(out.stdout)["deleted"], True)
        self.assertFalse(repo.exists())
        self.assertEqual(self.removals(), ["project remove " + project], out.stderr)
        self.assertIn(project, out.stderr)
        self.assertNotIn(project, out.stdout)
        self.assertFalse((self.home / ("project-" + project)).exists(), out.stderr)
        self.assertIn(f"T3 Code project {project} for {repo}: removed.", out.stderr)
        self.assertEqual(json.loads(self.receipts.read_text()), [], out.stderr)
        before, after = self.log.read_text().split("project remove " + project)
        for target in (repo, repo.parent, project):
            self.assertEqual(before.splitlines().count(f"thread list --json --project {target}"), 2)
        self.assertIn("thread list --json --project " + project, after)

    def test_replaced_receipt_file_prevents_removal_even_with_the_same_contents(self):
        self.removal_checkouts("tool")
        self.env["PROBE"] = "swapped"
        before = self.receipts.read_bytes()
        out = self.cli("delete", "team/tool", "--yes")
        self.assertEqual(self.removals(), [], out.stderr)
        self.assertEqual(self.receipts.read_bytes(), before)

    def test_failed_probes_keep_projects(self):
        self.check_kept_projects("archive", "thread", "warning", "malformed", "moved")

    def test_post_delete_changes_keep_projects(self):
        self.check_kept_projects("reused", "stopped", "changed", "parent", "receipt")

    def check_kept_projects(self, *cases):
        repos = self.removal_checkouts(*cases)
        for case, path in zip(cases, repos):
            with self.subTest(case=case):
                self.env["PROBE"] = case
                out = self.cli("delete", "team/" + case, "--yes", "--format=json")
                self.assertIs(json.loads(out.stdout)["deleted"], True)
                self.assertIn("T3 Code project", out.stderr)
                self.assertEqual(self.removals(), [], out.stderr)
                (self.home / "stopped").unlink(missing_ok=True)
                (self.home / "changed").unlink(missing_ok=True)
                self.descriptor.environment = "local-1"
                if case == "parent":
                    if path.parent.exists():
                        path.parent.rmdir()
                    path.parent.parent.mkdir(exist_ok=True)
                    (self.home / "previous").rename(path.parent)

    def check_launch_failure(self, change, reason):
        [repo] = self.removal_checkouts("tool")
        [project] = self.projects
        before = self.receipts.read_bytes()

        def before_reply():
            if self.log.read_text().splitlines().count("mcp url --json") == 4:
                change(self.tools / ("t3.exe" if collection.WINDOWS else "t3"))

        self.descriptor.before_reply = before_reply
        out = self.cli("delete", "team/tool", "--yes", "--format=json")
        self.assertIs(json.loads(out.stdout)["deleted"], True)
        self.assertFalse(repo.exists())
        self.assertEqual(len(self.log.read_text().splitlines()), 10, out.stderr)
        self.assertEqual(self.removals(), [])
        self.assertEqual(self.receipts.read_bytes(), before)
        self.assertIn(f"T3 Code project {project} for {repo}: retained ({reason}).", out.stderr)
        self.assertNotIn("unclear", out.stderr)

    def test_changed_launcher_before_removal_reports_retention(self):
        def replace(program):
            original = program.rename(self.home / "original")
            shutil.copy(original, program)

        self.check_launch_failure(replace, "t3 executable changed")

    @unittest.skipIf(collection.WINDOWS, "Unix executable permissions")
    def test_cannot_start_removal_reports_retention(self):
        self.check_launch_failure(lambda program: program.chmod(0o600), "cannot start t3")

    def test_refused_or_unclear_removal_never_retries_or_forgets(self):
        self.check_failed_removals("subagent", "wrong", "odd", "transport")

    def test_unfinished_removal_never_retries_or_forgets(self):
        self.check_failed_removals("live", "slow")

    def check_failed_removals(self, *cases):
        repos = self.removal_checkouts(*cases)
        before = self.receipts.read_bytes()
        for case, path in zip(cases, repos):
            with self.subTest(case=case):
                self.log.write_text("")
                self.env["REPLY"] = case
                out = self.cli("delete", "team/" + case, "--yes", "--format=json")
                self.assertFalse(path.exists())
                self.assertIs(json.loads(out.stdout)["deleted"], True)
                self.assertEqual(len(self.removals()), 1)
                self.assertIn("threads" if case == "subagent" else "unclear", out.stderr)
                self.assertEqual(self.receipts.read_bytes(), before)

    def test_a_recorded_move_does_not_authorize_removal_at_the_new_path(self):
        [old] = self.removal_checkouts("old")
        [project] = self.projects
        self.git(old, "remote", "set-url", "origin", "https://github.com/team/new")
        self.cli("move", "team/old", "--no-remote-check")
        # A different project now covers the destination. Both lookups would return [].
        (self.home / "project-manual").write_text(str(old.with_name("new")))
        out = self.cli("delete", "team/new", "--yes")
        self.assertIn(project, out.stderr)
        self.assertEqual(self.removals(), [], out.stderr)

    def test_ambiguous_coverage_and_environment_retain_projects(self):
        self.check_retained_projects("ancestor", "unavailable", "different", "relative")

    def test_ambiguous_identity_retains_projects(self):
        self.check_retained_projects("replacement", "duplicate", "badid")

    def check_retained_projects(self, *cases):
        repos = self.removal_checkouts(*cases)
        for case, path in zip(cases, repos):
            with self.subTest(case=case):
                self.log.write_text("")
                parent = self.home / "project-parent"
                if case == "ancestor":
                    parent.write_text(str(path.parent))
                elif case == "replacement":
                    path.rename(self.home / "original")
                    self.repo(path, "https://github.com/team/replacement")
                elif case == "unavailable":
                    (self.home / "stopped").touch()
                elif case == "different":
                    self.descriptor.environment = "another"
                elif case == "relative":
                    self.env["T3CODE_HOME"] = "elsewhere"
                else:
                    rows = json.loads(self.receipts.read_text())
                    row = next(r for r in rows if r["path"] == str(path))
                    if case == "duplicate":
                        rows.append(row)
                    else:
                        row["project"] = "project-id"
                    self.receipts.write_text(json.dumps(rows))
                before = self.receipts.read_bytes()
                out = self.cli("delete", "team/" + case, "--yes")
                self.assertFalse(path.exists())
                self.assertEqual(self.removals(), [], out.stderr)
                self.assertEqual(self.receipts.read_bytes(), before)
                self.assertIn("T3 Code project", out.stderr)
                if case == "duplicate":
                    self.assertEqual(out.stderr.count(row["project"]), 1)
                if case in ("badid", "replacement", "relative", "duplicate"):
                    self.assertEqual(self.log.read_text(), "")
                parent.unlink(missing_ok=True)
                (self.home / "stopped").unlink(missing_ok=True)
                self.env.pop("T3CODE_HOME", None)
                self.descriptor.environment = "local-1"

    def test_cancel_dry_run_and_disabled_removal_leave_no_t3_calls(self):
        [path] = self.removal_checkouts("tool")
        side = self.root / "linked"
        self.git(path, "worktree", "add", "-qb", "topic", side)
        self.cli("wt", "remove", "topic", "--yes", cwd=path)
        self.assertFalse(side.exists())
        for args in (("delete", "team/tool"), ("cleanup",)):
            for extra in ([], ["--dry-run"]):
                self.cli(*args, *extra)
                self.assertTrue(path.exists())
        self.config.write_text('{"integrations":{"t3code":false}}')
        out = self.cli("delete", "team/tool", "--yes")
        self.assertFalse(path.exists())
        self.assertIn("disabled", out.stderr)
        self.assertEqual(self.log.read_text(), "")

    def test_manual_project_and_missing_receipt_give_no_permission_to_remove(self):
        [repo] = self.removal_checkouts("tool")
        self.receipts.unlink()
        self.cli("delete", "team/tool", "--yes")
        self.assertFalse(repo.exists())
        self.assertFalse(self.receipts.exists())
        self.assertEqual(self.log.read_text(), "")

    def test_project_removal_help_explains_how_to_opt_out(self):
        for command in ("delete", "cleanup"):
            help_text = " ".join(self.cli(command, "--help").stdout.split())
            self.assertIn("T3 Code", help_text)
            self.assertIn("integrations.t3code to false", help_text)

    def test_unavailable_or_nonempty_before_deletion_prevents_removal(self):
        one, two = self.removal_checkouts("one", "two")
        self.env["PRECHECK"] = "yes"
        for path in (one, two):
            out = self.cli("delete", "team/" + path.name, "--yes")
            self.assertFalse(path.exists())
            self.assertIn("retained", out.stderr)
        self.assertEqual(self.removals(), [])

    def test_partial_cleanup_reports_only_the_removed_main_checkout(self):
        alpha, beta, gamma = self.removal_checkouts("alpha", "beta", "gamma")
        side = self.root / "side"
        self.git(beta, "worktree", "add", "-q", "--detach", side)
        # New work in beta stops cleanup after Git removes its linked worktree.
        self.tool("git", """
if [ "$1 $2" = "worktree remove" ]; then echo work > work; fi
command -p git "$@"
""")
        out = self.cli("cleanup", "--include-worktrees", "--yes", "--format=json", code=1)
        report = json.loads(out.stdout)
        self.assertEqual(report["candidates"], [str(alpha), str(beta), str(gamma)])
        self.assertEqual(report["deleted"], [str(alpha)])
        self.assertEqual(report["removedWorktrees"], [str(side)])
        [error] = report["errors"]
        self.assertEqual(error["path"], str(beta))
        self.assertIn(f"uncommitted changes in {beta}", error["error"])
        self.assertFalse(alpha.exists())
        self.assertFalse(side.exists())
        self.assertTrue((beta / "work").is_file())
        self.assertTrue(gamma.is_dir())
        project = next(p for p, path in self.projects.items() if path == str(alpha))
        self.assertEqual(self.removals(), ["project remove " + project])
        self.assertIn(project, out.stderr)
        self.assertCountEqual([row["path"] for row in json.loads(self.receipts.read_text())],
                              [str(beta), str(gamma)], out.stderr)

    def test_damaged_receipts_warn_without_blocking_local_removal(self):
        one, two = self.removal_checkouts("one", "two")
        self.receipts.write_bytes(b"{")
        for args, path in ((("delete", "team/one"), one), (("cleanup",), two)):
            with self.subTest(command=args[0]):
                out = self.cli(*args, "--yes", "--format=json")
                report = json.loads(out.stdout)
                if args[0] == "delete":
                    self.assertIs(report["deleted"], True)
                    self.assertEqual(report["path"], str(one))
                else:
                    self.assertEqual(report["deleted"], [str(two)])
                self.assertFalse(path.exists())
                self.assertIn("damaged receipts", out.stderr)
                self.assertNotIn("T3 Code project", out.stderr)
                for project in self.projects:
                    self.assertNotIn(project, out.stderr)
                self.assert_t3_unchanged(out, b"{")

    def test_uncertain_results_never_confer_ownership(self):
        self.server()
        for name in ("ambiguous", "interrupted", "timeout", "race", "unknown"):
            slug = "team/" + name
            repo = self.repo("comGithub/" + slug, "https://github.com/" + slug)
            out = self.cli("clone", slug)
            self.assertEqual(out.stdout.strip(), str(repo))
            if name == "race":
                self.assertNotIn("T3 Code", out.stderr)
            else:
                self.assertIn(str(repo), out.stderr)
                self.assertIn("T3 Code", out.stderr)
            self.cli("clone", slug)
            self.git(repo, "remote", "set-url", "origin", "https://github.com/" + slug + "-new")
            self.assertNotIn("T3 Code", self.cli("move", slug, "--no-remote-check").stderr)
            self.assertEqual(self.adds().count(str(repo)), int(name != "unknown"))

    def test_sync_filters_and_damaged_receipts(self):
        self.server()
        selected = self.repo("comGithub/team/selected")
        self.repo("comGithub/other/skipped")
        self.cli("sync", "--filter", "team")
        self.assertEqual(self.adds(), [str(selected)])
        self.assertNotIn("skipped", self.log.read_text())
        receipts = self.home / ".local/state/forgemap/t3.json"
        receipts.write_text("{")
        self.assertIn("damaged", self.cli("sync", "--filter", "team").stderr)
        self.assertEqual(self.adds(), [str(selected)])
        self.env["T3_URL"] = "https://remote.invalid/mcp"
        self.log.write_text("")
        self.cli("sync")
        self.assertEqual(self.log.read_text().splitlines(), ["mcp url --json"])

    def test_unavailable_once_per_command(self):
        origin = self.repo("origin").as_uri()
        for name in ("one", "two"):
            self.repo("comGithub/team/" + name, origin)
        self.tool("t3", 'echo "$*" >> "$HOME/t3.log"; echo stopped; exit 1')
        for mode in ("auto", True, False):
            self.config.write_text(json.dumps({"integrations": {"t3code": mode}}))
            self.cli("sync", "--dry-run")
            out = self.cli("sync", "--format=json")
            self.assertEqual(len(json.loads(out.stdout)), 2)
            self.assertEqual(out.stderr.count("T3 Code"), int(mode is True))
            self.assertEqual(self.log.read_text().splitlines(),
                             [] if mode is False else ["mcp url --json"])
            self.log.write_text("")
            self.cli("forge", "add", "lab", "--type", "git", "--host", "git.example", "--dir", "lab")
            shown = json.loads(self.cli("config", "show").stdout)
            self.assertEqual(shown["config"]["integrations"]["t3code"], mode)

    def test_invalid_mode_names_the_setting(self):
        config = self.root / "forgemap.config.json"
        for value in ("true", "off", 1, None, {}):
            config.write_text(json.dumps({"integrations": {"t3code": value}}))
            self.assertIn("integrations.t3code", self.cli("list", code=1).stderr)


if __name__ == "__main__":
    collection.run_tests(3)
