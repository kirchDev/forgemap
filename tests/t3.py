"""T3 Code integration through the public CLI and disposable local projects."""

from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import threading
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

    def server(self):
        class Descriptor(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                if self.path != "/.well-known/t3/environment":
                    self.send_error(404)
                    return
                self.send_response(200)
                self.end_headers()
                self.wfile.write(json.dumps({"environmentId": self.server.environment}).encode())

        server = HTTPServer(("127.0.0.1", 0), Descriptor)
        server.environment = "local-1"
        self.descriptor = server
        self.addCleanup(server.server_close)
        thread = threading.Thread(target=server.serve_forever, args=(0.05,))
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(server.shutdown)
        self.env["T3_URL"] = f"http://127.0.0.1:{server.server_port}/mcp"
        self.tool("t3", r"""
printf '%s\n' "$*" >> "$HOME/t3.log"
case "$*" in
    "mcp url --json") printf '{"url":"%s","connect":false}\n' "$T3_URL";;
    "thread list --json --project "*)
        case "$5" in
            *unknown) echo 'Could not load projects: No T3 Code project matches' >&2; exit 1;;
        esac
        for file in "$HOME"/project-*; do
            [ -f "$file" ] || continue
            if [ "$5" = "${file##*/}" ] || [ "$5" = "$(cat "$file")" ]; then
                echo '[]'; exit 0
            fi
        done
        echo "No T3 Code project matches '$5'. Pass a project id or a path inside a project." >&2
        exit 1;;
    "project add "*)
        id=project-$$
        printf '%s' "$3" > "$HOME/$id"
        case "$3" in
            *timeout) sleep 60;;
            *ambiguous) echo "Unexpected reply"; exit 0;;
            *interrupted) exit 2;;
            *race) echo "An active project already exists for '$3'." >&2; exit 1;;
        esac
        echo "Added project $id (example) at $3.";;
    *) echo unexpected >> "$HOME/t3.log"; exit 2;;
esac
""")
        self.addCleanup(self.check_calls)

    def check_calls(self):
        for call in self.log.read_text().splitlines():
            self.assertTrue(call.startswith(("mcp url --json", "thread list --json --project ",
                                             "project add ")), call)
            self.assertNotIn("--force", call)

    def adds(self):
        return [line.removeprefix("project add ") for line in self.log.read_text().splitlines()
                if line.startswith("project add ")]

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
    unittest.main()
