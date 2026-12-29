"""Move disposable Claude Code and Codex state through the public CLI."""

import contextlib
import json
import os
import re
import sqlite3
import unittest

import collection


CODEX_PATCHES = ("0.144.1", "0.144.2", "0.144.3", "0.144.4", "0.144.5", "0.144.6",
                 "0.146.1", "0.149.1", "0.150.1")


class AgentMoves(collection.Fixture):
    def setUp(self):
        super().setUp()
        self.old = self.repo("comGithub/team/original", "git@github.com:team/new.git")
        self.new = self.old.with_name("new")
        self.codex = self.home / "codex-fixture"
        self.env["CODEX_HOME"] = str(self.codex)
        self.sessions = self.codex / "sessions/2026/12/01"
        self.sessions.mkdir(parents=True)
        self.config = self.codex / "config.toml"
        self.config.write_text(f'[projects.{json.dumps(str(self.old))}]\ntrust_level = "untrusted"\n')
        self.index = self.codex / "state_5.sqlite"

    def move(self, *args):
        return self.cli("move", "team/original", "--agents", "--no-remote-check", *args)

    def test_agents_help_explains_migration_limits(self):
        for command in ("move", "validate"):
            for flag in ("-h", "--help"):
                with self.subTest(command=command, flag=flag):
                    help_text = " ".join(self.cli(command, flag).stdout.split())
                    self.assertIn("--agents Try to migrate supported Claude Code and Codex session state", help_text)
                    self.assertNotIn("resume keeps working", help_text)
                    if flag == "--help":
                        self.assertIn("ownership is unclear", help_text)
                        self.assertIn("paginated Codex history", help_text)
                        self.assertIn("warns", help_text)

    def transcript(self, *entries, name="rollout-local.jsonl"):
        path = self.sessions / name
        path.write_text("".join(json.dumps(entry) + "\n" for entry in entries))
        return path

    def thread(self, path, mode="legacy", cwd=None):
        with contextlib.closing(sqlite3.connect(self.index)) as db, db:
            db.execute("CREATE TABLE IF NOT EXISTS threads (id TEXT, rollout_path TEXT, cwd TEXT, "
                       "history_mode TEXT, sandbox_policy TEXT)")
            db.execute("INSERT INTO threads VALUES (?, ?, ?, ?, ?)",
                       ("local", str(path), str(cwd or self.old), mode, '{"type":"read-only"}'))

    def assert_skipped(self, reason, *files, details=()):
        before = {path: path.read_bytes() for path in (self.config, *files)}
        for args in (("--dry-run",), ()):
            out = self.move(*args)
            self.assertIn(reason, out.stdout)
            for detail in details:
                self.assertIn(detail, out.stdout)
            self.assertEqual(self.old.exists(), bool(args))
            self.assertEqual(self.new.exists(), not args)
            for path, content in before.items():
                self.assertEqual(path.read_bytes(), content, path)

    def test_paginated_history_and_its_index_stay_together(self):
        rollout = self.transcript(
            {"type": "session_meta", "payload": {"id": "local", "cwd": str(self.old), "history_mode": "paginated"}},
            {"type": "event_msg", "ordinal": 1, "payload": {"type": "user_message", "message": "keep"}},
        )
        self.thread(rollout, mode="paginated")
        history = self.codex / "thread_history_1.sqlite"
        with contextlib.closing(sqlite3.connect(history)) as db, db:
            db.execute("CREATE TABLE thread_history_projection_state (thread_id TEXT, next_rollout_byte_offset INTEGER)")
            db.execute("INSERT INTO thread_history_projection_state VALUES ('local', ?)", (rollout.stat().st_size,))
        self.assert_skipped("paginated", rollout, self.index, history)

    def test_compressed_session_keeps_the_other_files_for_this_checkout(self):
        legacy = self.transcript({"type": "session_meta", "payload": {"cwd": str(self.old)}})
        archive = self.codex / "archived_sessions/rollout-cold.jsonl.zst"
        archive.parent.mkdir()
        archive.write_bytes(b"opaque compressed history")
        self.thread(archive.with_suffix(""))
        self.assert_skipped("compressed", legacy, archive, self.index)

    def test_paginated_index_prevents_a_partial_move_even_with_a_legacy_header(self):
        rollout = self.transcript({"type": "session_meta", "payload": {"id": "local", "cwd": str(self.old)}})
        self.thread(rollout, mode="paginated")
        self.assert_skipped("paginated", rollout, self.index)

    def test_histories_of_other_checkouts_do_not_block_a_legacy_session(self):
        other = self.old.with_name("original-other")
        paginated = self.transcript(
            {"type": "session_meta", "payload": {"cwd": str(other), "history_mode": "paginated"}},
            name="rollout-other.jsonl",
        )
        cold = self.sessions / "rollout-cold.jsonl.zst"
        cold.write_bytes(b"opaque")
        self.thread(cold.with_suffix(""), cwd=other)
        previous = [p.read_bytes() for p in (paginated, self.index, cold)]
        legacy = self.transcript({"type": "session_meta", "payload": {"cwd": str(self.old)}})
        out = self.move()
        self.assertIn("1 session transcript", out.stdout)
        self.assertEqual(json.loads(legacy.read_text())["payload"]["cwd"], str(self.new))
        self.assertEqual([p.read_bytes() for p in (paginated, self.index, cold)], previous)

    def test_legacy_resume_follows_only_the_threads_own_settings(self):
        old, new = str(self.old), str(self.new)
        sibling = old + "-other"
        settings = {"cwd": old, "runtime_workspace_roots": [str(self.old / "src"), sibling],
                    "permission_profile": {"type": "disabled"}, "instructions": old}
        foreign = {"type": "event_msg", "payload": {"type": "thread_settings_applied",
                   "thread_id": "parent", "thread_settings": settings}}
        message = {"type": "event_msg", "payload": {"type": "user_message", "message": old}}
        path = self.transcript(
            {"type": "session_meta", "payload": {"cwd": old, "history_mode": "legacy", "id": "local",
                                                 "runtime_workspace_roots": [old], "base_instructions": {"text": old}}},
            {"type": "turn_context", "payload": {"cwd": old, "user_instructions": old,
                                                  "sandbox_policy": {"writable_roots": [old, sibling]}}},
            foreign,
            {"type": "event_msg", "payload": {"type": "thread_settings_applied",
                                              "thread_id": "local", "thread_settings": settings}},
            message,
        )
        self.thread(path)
        before = [f.read_bytes() for f in (path, self.index, self.config)]
        modified = path.stat().st_mtime_ns
        out = self.move("--dry-run", "--format", "json")
        self.assertTrue(json.loads(out.stdout)["dryRun"])
        self.assertIn("1 session transcript", out.stderr)
        self.assertIn("managed sqlite_home", out.stderr)
        self.assertEqual([f.read_bytes() for f in (path, self.index, self.config)], before)
        self.move()
        meta, turn, copied, own, last = map(json.loads, path.read_text().splitlines())
        self.assertEqual(own["payload"]["thread_settings"], {
            **settings, "cwd": new, "runtime_workspace_roots": [str(self.new / "src"), sibling],
        })
        self.assertEqual((copied, last), (foreign, message))
        self.assertEqual(meta["payload"]["base_instructions"]["text"], old)
        self.assertEqual(meta["payload"]["runtime_workspace_roots"], [new])
        self.assertEqual(turn["payload"]["user_instructions"], old)
        self.assertEqual(turn["payload"]["sandbox_policy"]["writable_roots"], [new, sibling])
        self.assertEqual(path.stat().st_mtime_ns, modified)
        self.assertEqual(self.config.read_text(), f'[projects.{json.dumps(new)}]\ntrust_level = "untrusted"\n')
        with contextlib.closing(sqlite3.connect(self.index)) as db:
            self.assertEqual(db.execute("SELECT cwd, sandbox_policy FROM threads").fetchall(),
                             [(new, '{"type":"read-only"}')])

    def legacy_root(self, **fields):
        return {"type": "session_meta", "payload": {
            "id": "local", "session_id": "local", "source": "cli", "history_mode": "legacy",
            "cli_version": "0.151.0", "cwd": str(self.old), **fields,
        }}

    def legacy_snapshot(self, **fields):
        return {"type": "event_msg", "payload": {
            "type": "thread_settings_applied", "thread_settings": {
                "cwd": str(self.old), "approval_policy": "on-request", "approvals_reviewer": "user",
                "permission_profile": {"type": "managed", "network": "restricted",
                                       "file_system": {"type": "restricted", "entries": []}},
            }, **fields,
        }}

    def test_legacy_root_keeps_settings_without_inventing_a_thread_id(self):
        head = self.legacy_root(thread_source="user")
        snapshot = self.legacy_snapshot()
        permissions = snapshot["payload"]["thread_settings"]["permission_profile"]
        permissions["file_system"]["entries"].append({
            "path": {"type": "path", "path": str(self.old / "special")}, "access": "write",
        })
        owned = self.legacy_snapshot(thread_id="local")
        path = self.transcript(head, snapshot, head, owned)
        self.thread(path)
        before = [f.read_bytes() for f in (path, self.index, self.config)]
        self.assertIn("1 session transcript", self.move("--dry-run").stdout)
        self.assertEqual([f.read_bytes() for f in (path, self.index, self.config)], before)
        self.move()
        head["payload"]["cwd"] = str(self.new)
        snapshot["payload"]["thread_settings"]["cwd"] = str(self.new)
        owned["payload"]["thread_settings"]["cwd"] = str(self.new)
        self.assertEqual(list(map(json.loads, path.read_text().splitlines())), [head, snapshot, head, owned])
        self.assertEqual(self.config.read_text(), f'[projects.{json.dumps(str(self.new))}]\ntrust_level = "untrusted"\n')
        with contextlib.closing(sqlite3.connect(self.index)) as db:
            self.assertEqual(db.execute("SELECT cwd, sandbox_policy FROM threads").fetchall(),
                             [(str(self.new), '{"type":"read-only"}')])

    def test_first_persisted_settings_without_an_owner_follow_a_legacy_root(self):
        path = self.transcript(self.legacy_root(cli_version="0.144.0"), self.legacy_snapshot())
        self.assertIn("1 session transcript", self.move().stdout)
        head, snapshot = map(json.loads, path.read_text().splitlines())
        self.assertEqual(head["payload"]["cwd"], str(self.new))
        self.assertEqual(snapshot["payload"]["thread_settings"]["cwd"], str(self.new))
        self.assertNotIn("thread_id", snapshot["payload"])

    def test_published_codex_patches_preview_settings_without_a_thread_id(self):
        for version in CODEX_PATCHES:
            with self.subTest(version=version):
                path = self.transcript(self.legacy_root(cli_version=version), self.legacy_snapshot())
                original = path.read_bytes()
                self.assertIn("1 session transcript", self.move("--dry-run").stdout)
                self.assertEqual(path.read_bytes(), original)

    def test_stable_codex_releases_move_together_without_inventing_owners(self):
        sessions = {}
        for version in (*CODEX_PATCHES, *(f"0.{minor}.0" for minor in range(144, 152))):
            head = self.legacy_root(id=version, session_id=version, cli_version=version)
            sessions[version] = self.transcript(head, self.legacy_snapshot(), name=f"rollout-{version}.jsonl")
        self.assertIn("17 session transcript", self.move().stdout)
        for version, path in sessions.items():
            with self.subTest(version=version):
                head, snapshot = map(json.loads, path.read_text().splitlines())
                self.assertEqual(head["payload"]["cwd"], str(self.new))
                self.assertEqual(head["payload"]["cli_version"], version)
                expected = self.legacy_snapshot()
                expected["payload"]["thread_settings"]["cwd"] = str(self.new)
                self.assertEqual(snapshot, expected)

    def test_unpublished_and_preview_versions_cannot_claim_unattributed_settings(self):
        for version in ("0.144.7", "0.145.1", "0.146.2", "0.147.1", "0.148.1", "0.149.2", "0.150.2", "0.151.1",
                        "0.145.0-alpha.1", "0.149.1-rc.1", "0.144.1+local", "v0.144.1", "0.144.01"):
            with self.subTest(version=version):
                path = self.transcript(self.legacy_root(cli_version=version), self.legacy_snapshot())
                original = path.read_bytes()
                self.assertIn("without thread_id", self.move("--dry-run").stdout)
                self.assertEqual(path.read_bytes(), original)

    def test_legacy_fork_can_have_its_own_session_id_and_copied_settings(self):
        head = self.legacy_root(forked_from_id="parent")
        path = self.transcript(head, self.legacy_snapshot(), self.legacy_snapshot())
        self.thread(path)
        self.assert_skipped("without thread_id", path, self.index, details=(path.name, "thread_settings_applied"))

    def test_later_foreign_metadata_rules_out_an_unattributed_snapshot(self):
        parent = self.legacy_root(id="parent", session_id="parent")
        path = self.transcript(self.legacy_root(), self.legacy_snapshot(), parent, self.legacy_root())
        self.assert_skipped("without thread_id", path, details=(path.name,))

    def test_later_fork_metadata_for_the_same_id_invalidates_earlier_settings(self):
        path = self.transcript(self.legacy_root(), self.legacy_snapshot(), self.legacy_root(forked_from_id="parent"))
        self.assert_skipped("without thread_id", path, details=(path.name,))

    def test_later_foreign_settings_rule_out_an_unattributed_snapshot_even_after_resume(self):
        path = self.transcript(self.legacy_root(), self.legacy_snapshot(), self.legacy_snapshot(thread_id="parent"),
                               self.legacy_snapshot(thread_id="local"))
        self.assert_skipped("without thread_id", path, details=(path.name,))

    def test_unattributed_snapshot_requires_a_known_legacy_root_and_directory(self):
        for fields in ({"cli_version": "0.143.0"}, {"cli_version": "0.152.0"}, {"session_id": "parent"},
                       {"source": {"subagent": "review"}}, {"thread_source": "subagent"}, {"parent_thread_id": "parent"},
                       {"forked_from_ordinal_exclusive": 3}, {"agent_path": "/root/worker"}):
            with self.subTest(fields=fields):
                path = self.transcript(self.legacy_root(**fields), self.legacy_snapshot())
                original = path.read_bytes()
                self.assertIn("without thread_id", self.move("--dry-run").stdout)
                self.assertEqual(path.read_bytes(), original)
        snapshot = self.legacy_snapshot()
        snapshot["payload"]["thread_settings"]["cwd"] = str(self.old / "other")
        path = self.transcript(self.legacy_root(), snapshot)
        self.assert_skipped("without thread_id", path, details=(path.name,))

    def test_null_thread_id_is_not_an_old_snapshot(self):
        path = self.transcript(self.legacy_root(), self.legacy_snapshot(thread_id=None))
        self.assert_skipped("invalid thread_id", path, details=(path.name, "thread_settings_applied"))

    def test_last_foreign_snapshot_can_reset_the_index_even_after_a_turn_context(self):
        head = self.legacy_root(cli_version="0.180.0", forked_from_id="parent")
        path = self.transcript(head, self.legacy_snapshot(thread_id="local"), self.legacy_snapshot(thread_id="parent"),
                               {"type": "turn_context", "payload": {"cwd": str(self.old)}})
        self.thread(path)
        self.assert_skipped("last thread_settings_applied", path, self.index, details=(path.name, "another thread"))

    def test_unattributed_snapshot_in_a_later_file_skips_the_whole_codex_move(self):
        head = {"type": "session_meta", "payload": {"id": "local", "cwd": str(self.old)}}
        first = self.transcript(head)
        self.thread(first)
        last = self.transcript(
            {"type": "session_meta", "payload": {"id": "another", "cwd": str(self.old)}},
            {"type": "event_msg", "payload": {"type": "thread_settings_applied",
                                              "thread_settings": {"cwd": str(self.old)}}},
            name="rollout-z.jsonl",
        )
        self.assert_skipped("ambiguous", first, last, self.index,
                            details=(last.name, "thread_settings_applied", "without thread_id"))

    def test_legacy_metadata_updates_follow_the_owner_and_leave_parent_records_alone(self):
        old, new = str(self.old), str(self.new)
        head = {"type": "session_meta", "payload": {"id": "local", "cwd": old, "history_mode": "legacy"}}
        parent = {"type": "session_meta", "payload": {"id": "parent", "cwd": old, "memory_mode": "disabled"}}
        updated = {"type": "session_meta", "payload": {
            "id": "local", "cwd": old, "memory_mode": "enabled", "git": {"branch": "topic"},
            "runtime_workspace_roots": [str(self.old / "src")],
        }}
        path = self.transcript(head, parent, updated)
        self.thread(path)
        original = path.read_bytes()
        self.assertIn("1 session transcript", self.move("--dry-run").stdout)
        self.assertEqual(path.read_bytes(), original)
        self.move()
        lines = path.read_bytes().splitlines()
        self.assertEqual(lines[1], original.splitlines()[1])
        self.assertEqual(json.loads(lines[0])["payload"]["cwd"], new)
        self.assertEqual(json.loads(lines[2])["payload"], {
            **updated["payload"], "cwd": new, "runtime_workspace_roots": [str(self.new / "src")],
        })

    def test_ordinal_without_a_history_mode_is_not_legacy(self):
        path = self.transcript({"type": "session_meta", "payload": {"cwd": str(self.old)}},
                               {"type": "turn_context", "ordinal": 9, "payload": {"cwd": str(self.old)}})
        self.assert_skipped("paginated", path)

    def test_a_fork_cutoff_prevents_changing_rollout_offsets(self):
        path = self.transcript({"type": "session_meta", "payload": {
            "id": "child", "cwd": str(self.old), "history_base": {"end_byte_offset": 900},
        }})
        self.assert_skipped("paginated", path)

    def test_an_index_with_a_missing_rollout_link_is_ambiguous(self):
        path = self.transcript({"type": "session_meta", "payload": {"id": "local", "cwd": str(self.old)}})
        self.thread(path)
        with contextlib.closing(sqlite3.connect(self.index)) as db, db:
            db.execute("UPDATE threads SET rollout_path = NULL")
        self.assert_skipped("ambiguous", path, self.index)

    def project_roots(self, *paths):
        with contextlib.closing(sqlite3.connect(self.index)) as db, db:
            db.execute("CREATE TABLE project_roots (project_id TEXT NOT NULL, position INTEGER NOT NULL, "
                       "path TEXT NOT NULL, PRIMARY KEY (project_id, position))")
            db.executemany("INSERT INTO project_roots VALUES ('local', ?, ?)",
                           [(i, str(path)) for i, path in enumerate(paths)])

    def test_codex_projects_keep_their_order_and_unrelated_paths(self):
        path = self.transcript({"type": "session_meta", "payload": {"id": "local", "cwd": str(self.old)}})
        self.thread(path)
        sibling = self.old.with_name("original-other")
        self.project_roots(self.old / "src", sibling, self.old)
        before = self.index.read_bytes()
        self.assertIn("2 project root", self.move("--dry-run").stdout)
        self.assertEqual(self.index.read_bytes(), before)
        self.assertIn("2 project root", self.move().stdout)
        with contextlib.closing(sqlite3.connect(self.index)) as db:
            self.assertEqual(db.execute("SELECT * FROM project_roots ORDER BY position").fetchall(), [
                ("local", 0, str(self.new / "src")), ("local", 1, str(sibling)), ("local", 2, str(self.new)),
            ])
            self.assertEqual(db.execute("SELECT cwd FROM threads").fetchall(), [(str(self.new),)])

    def test_codex_duplicate_project_roots_leave_the_whole_index_in_place(self):
        path = self.transcript({"type": "session_meta", "payload": {"id": "local", "cwd": str(self.old)}})
        self.thread(path)
        self.project_roots(self.old, self.new)
        self.assert_skipped("duplicate project root", path, self.index)

    def test_a_different_project_roots_schema_blocks_the_agent_move(self):
        path = self.transcript({"type": "session_meta", "payload": {"id": "local", "cwd": str(self.old)}})
        self.thread(path)
        with contextlib.closing(sqlite3.connect(self.index)) as db, db:
            db.execute("CREATE TABLE project_roots (path TEXT)")
            db.execute("INSERT INTO project_roots VALUES (?)", (str(self.old),))
        self.assert_skipped("unknown project_roots", path, self.index)

    def test_a_later_unowned_metadata_record_cannot_be_relocated(self):
        path = self.transcript(
            {"type": "session_meta", "payload": {"id": "local", "cwd": str(self.old)}},
            {"type": "session_meta", "payload": {"cwd": str(self.old)}},
        )
        self.thread(path)
        self.assert_skipped("ambiguous", path, self.index)

    def test_an_index_with_a_missing_checkout_cannot_own_a_legacy_file(self):
        path = self.transcript({"type": "session_meta", "payload": {"id": "local", "cwd": str(self.old)}})
        self.thread(path)
        with contextlib.closing(sqlite3.connect(self.index)) as db, db:
            db.execute("UPDATE threads SET cwd = NULL")
        self.assert_skipped("disagree", path, self.index)

    def test_conflicting_rollouts_with_the_same_thread_id_are_ambiguous(self):
        header = {"type": "session_meta", "payload": {"id": "local", "cwd": str(self.old)}}
        first = self.transcript(header)
        second = self.transcript(header, name="rollout-also-local.jsonl")
        self.thread(first)
        self.assert_skipped("ambiguous", first, second, self.index)

    def test_a_partial_last_line_prevents_a_move_also_in_dry_run(self):
        path = self.transcript({"type": "session_meta", "payload": {"cwd": str(self.old)}})
        with path.open("ab") as file:
            file.write(b'{"type":')
        self.assert_skipped("unreadable", path)

    def test_a_nested_link_in_the_sessions_tree_cannot_redirect_a_move(self):
        outside = self.root / "outside"
        outside.mkdir()
        path = outside / "rollout-local.jsonl"
        path.write_text(json.dumps({"type": "session_meta", "payload": {"cwd": str(self.old)}}))
        collection.link_dir(self.sessions / "linked", outside)
        self.assert_skipped("link", path)

    def test_a_late_index_commit_error_restores_the_files_and_both_indexes(self):
        path = self.transcript({"type": "session_meta", "payload": {"cwd": str(self.old)}})
        old_index = self.codex / "state_1.sqlite"
        with contextlib.closing(sqlite3.connect(old_index)) as db, db:
            db.execute("CREATE TABLE threads (cwd TEXT)")
            db.execute("INSERT INTO threads VALUES (?)", (str(self.old),))
        with contextlib.closing(sqlite3.connect(self.index)) as db, db:
            db.execute("CREATE TABLE roots (path TEXT PRIMARY KEY)")
            db.execute("INSERT INTO roots VALUES (?)", (str(self.old),))
            db.execute("CREATE TABLE threads (cwd TEXT REFERENCES roots(path) DEFERRABLE INITIALLY DEFERRED)")
            db.execute("INSERT INTO threads VALUES (?)", (str(self.old),))
        self.project_roots(self.old)
        before = (path.read_bytes(), self.config.read_bytes())
        out = self.move()
        self.assertIn("!", out.stdout)
        self.assertNotIn("session transcript(s)", out.stdout)
        self.assertEqual((path.read_bytes(), self.config.read_bytes()), before)
        for index in (old_index, self.index):
            with contextlib.closing(sqlite3.connect(index)) as db:
                self.assertEqual(db.execute("SELECT cwd FROM threads").fetchall(), [(str(self.old),)])
        with contextlib.closing(sqlite3.connect(self.index)) as db:
            self.assertEqual(db.execute("SELECT path FROM project_roots").fetchall(), [(str(self.old),)])

    def test_dry_run_does_not_create_wal_sidecars(self):
        path = self.transcript({"type": "session_meta", "payload": {"id": "local", "cwd": str(self.old)}})
        self.thread(path)
        with contextlib.closing(sqlite3.connect(self.index)) as db:
            db.execute("PRAGMA journal_mode = WAL").fetchone()
        before = set(self.codex.iterdir())
        self.assertIn("1 session transcript", self.move("--dry-run").stdout)
        self.assertEqual(set(self.codex.iterdir()), before)

    def test_an_active_journal_is_never_ignored_in_a_preview_or_a_move(self):
        path = self.transcript({"type": "session_meta", "payload": {"id": "local", "cwd": str(self.old)}})
        self.thread(path)
        with contextlib.closing(sqlite3.connect(self.index)) as db:
            db.execute("PRAGMA journal_mode = WAL").fetchone()
            db.execute("UPDATE threads SET history_mode = 'paginated'")
            db.commit()
            self.assert_skipped("journal", path, self.index, self.index.with_suffix(".sqlite-wal"))

    def test_external_sqlite_home_is_never_followed(self):
        path = self.transcript({"type": "session_meta", "payload": {"cwd": str(self.old)}})
        outside = self.root / "external"
        outside.mkdir()
        self.index = outside / self.index.name
        self.thread(path)
        self.env["CODEX_SQLITE_HOME"] = str(outside)
        self.assert_skipped("sqlite_home", path, self.index)

    def test_configured_external_sqlite_home_takes_priority_over_environment(self):
        path = self.transcript({"type": "session_meta", "payload": {"cwd": str(self.old)}})
        self.thread(path)
        self.env["CODEX_SQLITE_HOME"] = str(self.codex)
        outside = self.root / "not in codex"
        self.config.write_text(f'sqlite_home = {json.dumps(str(outside))}\n' + self.config.read_text())
        self.assert_skipped("sqlite_home", path, self.index)
        self.assertFalse(outside.exists())

    def test_external_sqlite_home_after_multiline_instructions_keeps_the_session_together(self):
        path = self.transcript(self.legacy_root())
        outside = self.root / "external"
        outside.mkdir()
        self.index = outside / self.index.name
        self.thread(path)
        self.env["CODEX_SQLITE_HOME"] = str(self.codex)
        self.config.write_text('developer_instructions = """\n[review]\n"""\n'
                               f'sqlite_home = {json.dumps(str(outside))}\n' + self.config.read_text())
        self.assert_skipped("sqlite_home must be", path, self.index)

    def assert_sqlite_subdirectory_selected(self, config, environment):
        path = self.transcript(self.legacy_root())
        self.thread(path)
        unused = self.index
        self.index = self.codex / "sqlite" / unused.name
        self.index.parent.mkdir()
        self.thread(path)
        self.env["CODEX_SQLITE_HOME"] = environment
        self.config.write_text(config + self.config.read_text())
        before = {p: p.read_bytes() for p in (unused, self.index, self.config, path)}
        self.assertIn("1 thread(s)", self.move("--dry-run").stdout)
        for p, contents in before.items():
            self.assertEqual(p.read_bytes(), contents)
        self.assertIn("1 thread(s)", self.move().stdout)
        self.assertEqual(unused.read_bytes(), before[unused])
        self.assertEqual(json.loads(path.read_text())["payload"]["cwd"], str(self.new))
        with contextlib.closing(sqlite3.connect(self.index)) as db:
            self.assertEqual(db.execute("SELECT cwd FROM threads").fetchall(), [(str(self.new),)])

    def test_escaped_sqlite_home_resolves_relative_to_the_config(self):
        self.assert_sqlite_subdirectory_selected(
            'developer_instructions = """\n[review]\nsqlite_home = "external"\n"""\n'
            '"sqlite\\u005fhome" = "prior/../sqlite" # local\n', "home/codex-fixture")

    def test_sqlite_home_expands_the_home_directory(self):
        self.assert_sqlite_subdirectory_selected("sqlite_home = '~/codex-fixture/sqlite'\n", str(self.codex))

    def test_only_top_level_sqlite_home_overrides_the_trimmed_absolute_environment(self):
        self.assert_sqlite_subdirectory_selected(
            "instructions = '''\nsqlite_home = 'external'\n'''\n[profile]\nsqlite_home = 'other'\n",
            f"  {self.codex / 'sqlite'}  ")

    def test_sqlite_home_environment_expands_the_home_directory(self):
        self.assert_sqlite_subdirectory_selected("", "  ~//codex-fixture/sqlite  ")

    def test_mixed_separators_after_tilde_do_not_select_a_local_index(self):
        path = self.transcript(self.legacy_root())
        self.thread(path)
        self.config.write_text("sqlite_home = '~/\\codex-fixture/sqlite'\n" + self.config.read_text())
        self.assert_skipped("sqlite_home must be", path, self.index)

    def assert_relative_sqlite_home_skipped(self, local_index):
        path = self.transcript(self.legacy_root())
        relative = "home/codex-fixture"
        self.env["CODEX_SQLITE_HOME"] = f"  {relative}  "
        files = [path, self.config]
        if local_index:
            self.thread(path)
            files.append(self.index)
        self.index = self.old / relative / self.index.name
        self.index.parent.mkdir(parents=True)
        self.thread(path)
        before = [p.read_bytes() for p in (*files, self.index)]
        for args in (("--dry-run",), ()):
            with self.subTest(args=args):
                out = self.move(*args)
                checkout = self.old if args else self.new
                index = checkout / relative / self.index.name
                self.assertEqual([p.read_bytes() for p in (*files, index)], before)
                self.assertIn("relative CODEX_SQLITE_HOME", out.stdout)
                self.assertNotIn("session transcript(s)", out.stdout)

    def test_relative_sqlite_home_environment_cannot_identify_the_session_index(self):
        self.assert_relative_sqlite_home_skipped(local_index=False)

    def test_relative_sqlite_home_environment_cannot_select_an_unrelated_local_index(self):
        self.assert_relative_sqlite_home_skipped(local_index=True)

    def test_default_sqlite_home_leaves_an_unused_subdirectory_index_alone(self):
        path = self.transcript(self.legacy_root())
        self.thread(path)
        unused = self.codex / "sqlite" / self.index.name
        unused.parent.mkdir()
        unused.write_bytes(self.index.read_bytes())
        before = unused.read_bytes()
        self.env["CODEX_SQLITE_HOME"] = "   "
        self.assertEqual(self.move("--dry-run").stdout.count("1 thread(s)"), 1)
        self.assertEqual(self.move().stdout.count("1 thread(s)"), 1)
        self.assertEqual(unused.read_bytes(), before)
        with contextlib.closing(sqlite3.connect(self.index)) as db:
            self.assertEqual(db.execute("SELECT cwd FROM threads").fetchall(), [(str(self.new),)])

    def test_invalid_toml_keeps_all_codex_state_in_place(self):
        path = self.transcript(self.legacy_root())
        self.thread(path)
        self.config.write_text(self.config.read_text() + 'trust_level = "trusted"\n')
        self.assert_skipped("cannot parse config.toml", path, self.index)

    def test_non_string_sqlite_home_blocks_codex_even_with_a_local_environment(self):
        path = self.transcript(self.legacy_root())
        self.thread(path)
        self.env["CODEX_SQLITE_HOME"] = str(self.codex)
        self.config.write_text("sqlite_home = [1]\n" + self.config.read_text())
        self.assert_skipped("cannot determine sqlite_home", path, self.index)

    def test_a_stale_local_index_cannot_confirm_the_checkout_thread(self):
        path = self.transcript({"type": "session_meta", "payload": {"id": "missing", "cwd": str(self.old)}})
        other = self.old.with_name("another")
        known = self.transcript(
            {"type": "session_meta", "payload": {"id": "local", "cwd": str(other)}},
            name="rollout-other.jsonl",
        )
        self.thread(known, cwd=other)
        self.assert_skipped("sqlite_home", path, self.index, known)

    def test_explicit_sqlite_subdirectory_does_not_update_an_old_index_in_the_parent(self):
        path = self.transcript({"type": "session_meta", "payload": {"cwd": str(self.old)}})
        self.thread(path)
        unused = self.index
        previous = unused.read_bytes()
        directory = self.codex / "sqlite"
        directory.mkdir()
        self.index = directory / unused.name
        self.thread(path)
        self.env["CODEX_SQLITE_HOME"] = str(self.root / "external")
        self.config.write_text(f"sqlite_home = '{directory}'\n" + self.config.read_text())
        self.move()
        self.assertEqual(unused.read_bytes(), previous)
        with contextlib.closing(sqlite3.connect(self.index)) as db:
            self.assertEqual(db.execute("SELECT cwd FROM threads").fetchall(), [(str(self.new),)])

    def test_linked_sqlite_directory_never_extends_the_move(self):
        path = self.transcript({"type": "session_meta", "payload": {"cwd": str(self.old)}})
        outside = self.root / "external"
        outside.mkdir()
        self.index = outside / self.index.name
        self.thread(path)
        collection.link_dir(self.codex / "sqlite", outside)
        self.assert_skipped("directory", path, self.index)

    def test_existing_untrusted_destination_with_a_comment_is_preserved(self):
        before = (f'[projects.{json.dumps(str(self.old))}]\ntrust_level = "trusted"\n'
                  f'[projects.{json.dumps(str(self.new))}] # existing\ntrust_level = "untrusted"\n')
        self.config.write_text(before)
        self.assertIn("exists", self.move().stdout)
        self.assertEqual(self.config.read_text(), before)

    def test_inline_destination_under_projects_keeps_both_trust_settings(self):
        self.config.write_text(
            f'[projects]\n{json.dumps(str(self.new))} = {{ trust_level = "untrusted" }}\n'
            f'[projects.{json.dumps(str(self.old))}] # personal\ntrust_level = "trusted"\n'
        )
        self.assert_skipped("exists too")

    def test_dotted_destination_without_a_trust_level_keeps_its_settings(self):
        self.config.write_text(
            f'"pro\\u006aects" . {json.dumps(str(self.new))} . details.name = "keep"\n'
            f'[projects.{json.dumps(str(self.old))}]\ntrust_level = "trusted"\n'
        )
        self.assert_skipped("exists too")

    def test_empty_destination_in_an_inline_projects_table_is_preserved(self):
        self.config.write_text(
            f"projects = {{ '{self.old}' = {{trust_level='trusted'}}, '{self.new}' = {{}} }}\n"
        )
        self.assert_skipped("exists too")

    def test_equivalent_source_keys_do_not_compete_for_a_single_destination(self):
        self.config.write_text(
            f"[projects.'{self.old}']\ntrust_level = 'untrusted'\n"
            f"[projects.'{self.old}/.']\ntrust_level = 'trusted'\n"
        )
        self.assert_skipped("ambiguous project path")

    def test_unsupported_project_entry_keeps_the_transcript_and_index_in_place(self):
        path = self.transcript(self.legacy_root())
        self.thread(path)
        self.config.write_text(f"projects.'{self.old}' = 'trusted'\n")
        self.assert_skipped("unsupported projects", path, self.index)

    def test_project_header_inside_instructions_does_not_trigger_a_config_edit(self):
        self.config.write_text("instructions = '''\n" + self.config.read_text() + "'''\n")
        self.assert_skipped("no agent state recorded")

    def assert_project_edit(self, original, expected):
        self.config.write_bytes(original.encode())
        self.config.chmod(0o600)
        mode = self.config.stat().st_mode
        self.assertIn("config.toml [projects.", self.move("--dry-run").stdout)
        self.assertEqual(self.config.read_bytes(), original.encode())
        self.assertIn("config.toml [projects.", self.move().stdout)
        self.assertEqual(self.config.read_bytes(), expected.encode())
        self.assertEqual(self.config.stat().st_mode, mode)

    def test_dotted_project_keys_move_without_rewriting_instructions_or_other_tables(self):
        old, new = json.dumps(str(self.old)), json.dumps(str(self.new))
        prefix = (f"\ufeffinstructions = '''\r\n[projects.{old}]\r\n[projects.{new}]\r\n'''\r\n"
                  f"# [projects.{old}]\r\n")
        suffix = f"\r\n[profile.projects.{old}]\r\ntrust_level='trusted'"

        def settings(first, second):
            return (f'"pro\\u006aects" . {first} . trust_level = "untrusted"  # keep\r\n'
                    f"projects.{second}.note = {old}")

        self.assert_project_edit(prefix + settings(f"'{self.old}'", old) + suffix,
                                 prefix + settings(new, new) + suffix)

    def test_project_header_and_subtable_move_together(self):
        def config(path):
            key = json.dumps(str(path))
            return (f'[projects.{key}.details] # child\nlabel = "retain"\n'
                    f'[projects.{key}] # root\ntrust_level = "untrusted"\n')
        self.assert_project_edit(config(self.old), config(self.new))

    def test_inline_project_can_move_alongside_a_conflicting_subdirectory(self):
        def config(path):
            return (f"projects = {{ {json.dumps(str(path))} = {{ trust_level = 'untrusted' }}, "
                    f"'{self.old}/docs' = {{trust_level = 'trusted'}}, '{self.new}/docs' = {{}} }}\n")
        self.assert_project_edit(config(self.old), config(self.new))

    def test_escaped_control_character_in_a_project_key_stays_escaped(self):
        def config(path):
            return f'[projects.{json.dumps(str(path) + "/del" + chr(127))}]\ntrust_level = "untrusted"\n'
        self.assert_project_edit(config(self.old), config(self.new))

    def test_equivalent_quoted_project_table_cannot_override_the_destinations_trust(self):
        before = (f'[projects.{json.dumps(str(self.old))}]\ntrust_level = "trusted"\n'
                  f'["projects" . {json.dumps(str(self.new))}]\ntrust_level = "untrusted"\n')
        self.config.write_text(before)
        self.assertIn("exists", self.move().stdout)
        self.assertEqual(self.config.read_text(), before)

    def claude_folder(self, path):
        return self.home / ".claude/projects" / re.sub("[^a-zA-Z0-9]", "-", str(path))

    def claude_session(self, path, *entries, name="session.jsonl"):
        folder = self.claude_folder(path)
        folder.mkdir(parents=True, exist_ok=True)
        session = folder / name
        session.write_text("\n".join(map(json.dumps, entries)))
        return session

    def test_claude_uses_the_last_relocation_and_supports_a_second_move(self):
        old = self.old / ".worktrees/topic"
        previous = str(self.root / "elsewhere")
        session = self.claude_session(
            old,
            {"type": "user", "cwd": previous, "message": {"content": str(self.old)}},
            {"type": "relocated", "relocatedCwd": previous},
            *[{"type": "notification"}] * 55,
            {"type": "relocated", "relocatedCwd": str(old)},
            {"type": "assistant", "input": {"type": "relocated", "relocatedCwd": previous}},
        )
        original = session.read_bytes()
        sibling = self.old.with_name("original-other")
        other = self.claude_session(sibling, {"cwd": str(sibling)})
        untouched = other.read_bytes()
        self.assertIn("projects/", self.move("--dry-run").stdout)
        self.assertEqual(session.read_bytes(), original)
        self.move()
        moved = self.new / ".worktrees/topic"
        current = self.claude_folder(moved) / session.name
        self.assertTrue(current.read_bytes().startswith(original + b"\n"))
        self.assertEqual(json.loads(current.read_text().splitlines()[-1])["relocatedCwd"], str(moved))
        self.git(self.new, "remote", "set-url", "origin", "git@github.com:team/final.git")
        self.cli("move", "team/new", "--agents", "--no-remote-check")
        final = self.old.with_name("final") / ".worktrees/topic"
        current = self.claude_folder(final) / session.name
        self.assertTrue(current.read_bytes().startswith(original + b"\n"))
        self.assertEqual(json.loads(current.read_text().splitlines()[-1]),
                         {"type": "relocated", "relocatedCwd": str(final)})
        self.assertEqual(other.read_bytes(), untouched)

    def test_claude_rejects_mixed_project_ownership_before_moving_any_file(self):
        state = self.home / ".claude.json"
        state.write_text(json.dumps({"projects": {str(self.old): {"hasTrustDialogAccepted": False}}}))
        main = self.claude_session(self.old, {"cwd": str(self.old)})
        nested = self.old / "other"
        sibling = self.old.with_name("original-other")
        a = self.claude_session(nested, {"cwd": str(nested)}, name="a.jsonl")
        b = self.claude_session(sibling, {"cwd": str(sibling)}, name="b.jsonl")
        self.assertEqual(a.parent, b.parent)
        before = [f.read_bytes() for f in (state, main, a, b)]
        for args in (("--dry-run",), ()):
            self.assertIn("ambiguous", self.move(*args).stdout)
            self.assertEqual([f.read_bytes() for f in (state, main, a, b)], before)

    def test_claude_session_without_a_directory_blocks_only_the_claude_move(self):
        state = self.home / ".claude.json"
        state.write_text(json.dumps({"projects": {str(self.old): {"hasTrustDialogAccepted": False}}}))
        known = self.claude_session(self.old, {"cwd": str(self.old)}, name="a.jsonl")
        unknown = self.claude_session(self.old, {"type": "notification"}, name="b.jsonl")
        self.assertEqual(known.parent, unknown.parent)
        rollout = self.transcript(self.legacy_root())
        self.thread(rollout)
        claude = (known, unknown, state)
        before = {path: path.read_bytes() for path in (*claude, rollout, self.index, self.config)}
        for args in (("--dry-run",), ()):
            self.assertIn("! Claude Code state left in place: ambiguous session", self.move(*args).stdout)
            self.assertEqual(self.old.exists(), bool(args))
            self.assertEqual(self.new.exists(), not args)
            self.assertFalse(self.claude_folder(self.new).exists())
            for path in (before if args else claude):
                self.assertEqual(path.read_bytes(), before[path], path)
        self.assertEqual(json.loads(rollout.read_text())["payload"]["cwd"], str(self.new))
        self.assertEqual(self.config.read_text(), f'[projects.{json.dumps(str(self.new))}]\ntrust_level = "untrusted"\n')
        with contextlib.closing(sqlite3.connect(self.index)) as db:
            self.assertEqual(db.execute("SELECT cwd FROM threads").fetchall(), [(str(self.new),)])

    def test_an_unreadable_sibling_does_not_block_an_identified_claude_project(self):
        current = self.claude_session(self.old, {"cwd": str(self.old)})
        state = self.home / ".claude.json"
        state.write_text(json.dumps({"projects": {str(self.old): {"hasTrustDialogAccepted": False}}}))
        sibling = self.old.with_name("original-other")
        broken = self.claude_session(sibling, {"cwd": str(sibling)})
        with broken.open("ab") as file:
            file.write(b'\n{"type":')
        extra = self.claude_session(sibling, {"type": "notification"}, name="extra.jsonl")
        before = {f: f.read_bytes() for f in (current, state, broken, extra)}
        for args in (("--dry-run",), ()):
            self.assertIn("projects[", self.move(*args).stdout)
            for f in (before if args else (broken, extra)):
                self.assertEqual(f.read_bytes(), before[f])
        self.assertTrue((self.claude_folder(self.new) / current.name).exists())
        self.assertEqual(json.loads(state.read_text())["projects"], {
            str(self.new): {"hasTrustDialogAccepted": False},
        })

    def test_a_damaged_owned_claude_subdirectory_keeps_the_project_entry_in_place(self):
        nested = self.old / "sub"
        session = self.claude_session(nested, {"cwd": str(nested)})
        with session.open("ab") as file:
            file.write(b'\n{"type":')
        state = self.home / ".claude.json"
        state.write_text(json.dumps({"projects": {str(nested): {"hasTrustDialogAccepted": False}}}))
        before = (session.read_bytes(), state.read_bytes())
        for args in (("--dry-run",), ()):
            self.assertIn("ambiguous", self.move(*args).stdout)
            self.assertEqual((session.read_bytes(), state.read_bytes()), before)

    def test_an_unreadable_directory_named_in_claude_config_is_not_an_unrelated_sibling(self):
        nested = self.old / "sub"
        session = self.claude_session(nested, {"type": "notification"})
        state = self.home / ".claude.json"
        state.write_text(json.dumps({"projects": {str(nested): {}}}))
        before = (session.read_bytes(), state.read_bytes())
        for args in (("--dry-run",), ()):
            self.assertIn("ambiguous", self.move(*args).stdout)
            self.assertEqual((session.read_bytes(), state.read_bytes()), before)

    def test_claude_leaves_an_explicit_project_directory_name_fixed(self):
        session = self.claude_session(self.old, {"cwd": str(self.old)})
        self.env["CLAUDE_CONFIG_DIR"] = str(self.home / ".claude")
        self.env["CLAUDE_CODE_PROJECT_DIR_NAME"] = session.parent.name
        before = session.read_bytes()
        self.move()
        self.assertEqual(session.read_bytes(), before)
        self.assertFalse(self.claude_folder(self.new).exists())

    def test_claude_reports_unchanged_prompt_history_and_connector_files(self):
        source = self.claude_session(self.old, {"cwd": str(self.old)})
        history = self.home / ".claude/history.jsonl"
        history.write_text(json.dumps({"project": str(self.old), "display": "example prompt"}))
        downloads = source.parent.with_name(source.parent.name + ".abc123") / "connector-downloads"
        downloads.mkdir(parents=True)
        document = downloads / "report.txt"
        document.write_bytes(b"example")
        before = (history.read_bytes(), document.read_bytes())
        for args in (("--dry-run",), ()):
            out = self.move(*args)
            self.assertIn("history.jsonl", out.stdout)
            self.assertIn("connector-downloads", out.stdout)
            self.assertNotIn("example prompt", out.stdout)
            self.assertEqual((history.read_bytes(), document.read_bytes()), before)
        self.assertTrue((self.claude_folder(self.new) / source.name).exists())

    @unittest.skipIf(collection.WINDOWS, "requires POSIX directory modes")
    def test_claude_merge_failure_restores_earlier_renames_and_all_original_files(self):
        first = self.claude_session(self.old, {"cwd": str(self.old)})
        second = self.claude_session(self.old / "sub", {"cwd": str(self.old / "sub")})
        state = self.home / ".claude.json"
        state.write_text(json.dumps({"projects": {str(self.old): {"hasTrustDialogAccepted": False}}}))
        before = {f: f.read_bytes() for f in (first, second, state)}
        target = self.claude_folder(self.new / "sub")
        target.mkdir()
        target.chmod(0o500)
        self.addCleanup(target.chmod, 0o700)
        if os.access(target, os.W_OK):
            self.skipTest("directory modes do not restrict writes")
        out = self.move()
        self.assertIn("Cannot move", out.stdout)
        self.assertFalse(self.claude_folder(self.new).exists())
        self.assertEqual(list(target.iterdir()), [])
        for file, data in before.items():
            self.assertEqual(file.read_bytes(), data)

    def test_claude_does_not_move_a_session_that_has_left_the_project(self):
        session = self.claude_session(
            self.old, {"cwd": str(self.old)}, {"type": "relocated", "relocatedCwd": str(self.root / "other")},
        )
        before = session.read_bytes()
        self.move()
        self.assertEqual(session.read_bytes(), before)
        self.assertFalse(self.claude_folder(self.new).exists())

    def test_claude_session_collision_keeps_the_entire_project_in_place(self):
        original = self.claude_session(self.old, {"cwd": str(self.old)})
        existing = self.claude_session(self.new, {"cwd": str(self.new)})
        another = self.claude_session(self.old, {"cwd": str(self.old)}, name="another.jsonl")
        state = self.home / ".claude.json"
        state.write_text(json.dumps({"projects": {str(self.old): {"hasTrustDialogAccepted": False}}}))
        before = {f: f.read_bytes() for f in (original, existing, another, state)}
        for args in (("--dry-run",), ()):
            self.assertIn("exists", self.move(*args).stdout)
            for file, data in before.items():
                self.assertEqual(file.read_bytes(), data)

    def test_claude_does_not_merge_with_an_unrelated_destination(self):
        source = self.claude_session(self.old / "other", {"cwd": str(self.old / "other")})
        sibling = self.new.with_name("new-other")
        other = self.claude_session(sibling, {"cwd": str(sibling)}, name="other.jsonl")
        self.assertEqual(self.claude_folder(self.new / "other"), other.parent)
        before = (source.read_bytes(), other.read_bytes())
        for args in (("--dry-run",), ()):
            self.assertIn("ambiguous", self.move(*args).stdout)
            self.assertEqual((source.read_bytes(), other.read_bytes()), before)

    def test_a_broken_claude_config_stops_only_the_claude_move(self):
        session = self.claude_session(self.old, {"cwd": str(self.old)})
        state = self.home / ".claude.json"
        state.write_bytes(b'{"projects":')
        before = (session.read_bytes(), state.read_bytes())
        for args in (("--dry-run",), ()):
            out = self.move(*args)
            self.assertIn("!", out.stdout)
            self.assertNotIn("projects/", out.stdout)
            self.assertEqual((session.read_bytes(), state.read_bytes()), before)
            self.assertFalse(self.claude_folder(self.new).exists())
        self.assertIn(json.dumps(str(self.new)), self.config.read_text())

    def test_claude_never_merges_into_a_linked_destination(self):
        session = self.claude_session(self.old, {"cwd": str(self.old)})
        before = session.read_bytes()
        outside = self.root / "outside"
        outside.mkdir()
        collection.link_dir(self.claude_folder(self.new), outside)
        for args in (("--dry-run",), ()):
            self.assertIn("directory", self.move(*args).stdout)
            self.assertEqual(session.read_bytes(), before)
            self.assertEqual(list(outside.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
