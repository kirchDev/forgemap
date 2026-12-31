use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use forgemap::platform::native;

mod shim;

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = shim::tempdir();
        let fixture = Self { dir };
        fixture.tool("gh", "github_repo \"${2#repos/}\"");
        fixture
    }

    fn tool(&self, name: &str, body: &str) {
        let path = self.dir.path().join(name);
        if name == "gh" {
            shim::github_tool(&path, body);
        } else {
            shim::tool(&path, body);
        }
    }

    fn command(&self, program: &str) -> Command {
        let home = self.dir.path();
        let mut path = vec![home.to_owned()];
        path.extend(shim::git_directory());
        path.extend(env::split_paths(&env::var_os("PATH").unwrap()));
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .envs(shim::environment())
            .env("HOME", home)
            .env("PATH", env::join_paths(path).unwrap())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(home);
        cmd
    }

    fn git(&self, repo: &Path, args: &[&str]) {
        let out = self
            .command("git")
            .current_dir(repo)
            .env("GIT_AUTHOR_DATE", "2018-01-02T03:04:05Z")
            .env("GIT_COMMITTER_DATE", "2018-01-02T03:04:05Z")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn repo(&self, name: &str) -> PathBuf {
        let repo = native(self.dir.path().join("comGithub/tools").join(name));
        fs::create_dir_all(&repo).unwrap();
        self.git(&repo, &["init", "-q", "-b", "main"]);
        self.git(&repo, &["commit", "--allow-empty", "-qm", "Fixture"]);
        self.git(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                &format!("git@github.com:tools/{name}.git"),
            ],
        );
        self.git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        repo
    }

    fn cli(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_forgemap"))
            .args(args)
            .output()
            .unwrap()
    }
}

#[test]
fn delete_reports_a_dirty_checkout_refusal() {
    let f = Fixture::new();
    let repo = f.repo("dirty");
    f.git(&repo, &["commit", "--allow-empty", "-qm", "Unpushed work"]);
    fs::write(repo.join("work"), "uncommitted").unwrap();

    let reason = format!("uncommitted changes in {}", repo.display());
    for mode in ["--yes", "--dry-run"] {
        let out = f.cli(&["delete", "github:tools/dirty", mode, "--format", "json"]);
        assert_eq!(out.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&format!("Refusing to delete — {reason}.")),
            "{stderr}"
        );
        assert!(repo.join("work").is_file());

        let report: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|error| panic!("expected a refusal report: {error}"));
        assert_eq!(
            report,
            serde_json::json!({"path":repo.to_str().unwrap(),"details":["unpushed commits on main"],"deleted":false,"error":reason})
        );
    }
}

#[test]
fn delete_reports_a_missing_checkout_in_yaml() {
    let f = Fixture::new();
    let repo = native(f.dir.path().join("comGithub/tools/missing"));
    let out = f.cli(&["delete", "github:tools/missing", "--format", "yaml"]);
    let message = format!("No local repo at {}", repo.display());
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains(&format!("error: {message}")));
    let report: serde_json::Value =
        serde_saphyr::from_str(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
    assert_eq!(
        report,
        serde_json::json!({"path":repo.to_str().unwrap(),"details":[],"deleted":false,"error":message})
    );

    let out = f.cli(&["delete", "missing-namespace", "--format", "yaml"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
}

#[test]
fn delete_reports_a_refusal_on_recheck() {
    let f = Fixture::new();
    let repo = f.parent();
    f.while_asked(2, "comGithub/tools/parent", r#"echo work > "$R/work""#);

    let out = f.cli(&[REMOVALS[0], &["--format", "json"]].concat());
    assert_eq!(out.status.code(), Some(1));
    f.assert_asked_twice();
    assert!(repo.join("work").is_file());
    let reason = format!("uncommitted changes in {}", repo.display());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&format!("Kept {}: {reason}", repo.display())),
        "{stderr}"
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        report,
        serde_json::json!({"path":repo.to_str().unwrap(),"details":[],"deleted":false,"error":reason})
    );
}

#[test]
fn delete_reports_inspection_failures() {
    let f = Fixture::new();
    let broken = f.repo("broken");
    let no_origin = f.repo("no-origin");
    f.git(&no_origin, &["remote", "remove", "origin"]);
    f.tool(
        "git",
        r#"if [ "$1" = stash ]; then exit 1; fi
PATH=${PATH#*:} exec git "$@""#,
    );

    for (name, path, diagnostic) in [
        ("broken", broken, "git stash failed"),
        (
            "no-origin",
            no_origin,
            "Refusing to delete a repository without an origin",
        ),
    ] {
        let out = f.cli(&[
            "delete",
            &format!("github:tools/{name}"),
            "--format",
            "json",
        ]);
        assert_eq!(out.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&out.stderr);
        let message = stderr.trim_end().strip_prefix("error: ").unwrap();
        assert!(message.starts_with(diagnostic), "{stderr}");
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            report,
            serde_json::json!({"path":path.to_str().unwrap(),"details":[],"deleted":false,"error":message})
        );
        assert!(path.is_dir());
    }
}

#[test]
fn locked_offline_worktree_blocks_deletion_and_cleanup_continues() {
    let f = Fixture::new();
    let repo = f.repo("offline");
    let clean = f.repo("clean");
    let offline = f.dir.path().join("external");
    let path = offline.to_str().unwrap();
    f.git(&repo, &["worktree", "add", "-q", "--detach", path]);
    f.git(
        &repo,
        &[
            "worktree",
            "lock",
            "--reason",
            "on an unmounted drive",
            path,
        ],
    );
    fs::remove_dir_all(&offline).unwrap();

    let reason = format!(
        "locked external worktree: {path}. Unlock with git worktree unlock before removing it"
    );
    let delete = f.cli(&[
        "delete",
        "github:tools/offline",
        "--dry-run",
        "--include-worktrees",
    ]);
    assert_eq!(delete.status.code(), Some(1));
    let err = String::from_utf8_lossy(&delete.stderr);
    assert!(
        err.contains(&format!("Refusing to delete — {reason}.")),
        "{err}"
    );

    let cleanup = f.cli(&["cleanup", "--no-cache", "--dry-run"]);
    assert!(
        cleanup.status.success(),
        "{}",
        String::from_utf8_lossy(&cleanup.stderr)
    );
    let stdout = String::from_utf8(cleanup.stdout).unwrap();
    let (eligible, kept) = stdout.split_once("1 idle repo(s) kept").unwrap();
    assert!(eligible.contains("1 repo(s) eligible") && eligible.contains("github:tools/clean"));
    assert!(kept.contains("github:tools/offline") && kept.contains(&reason));
    assert!(
        kept.contains(&format!("cannot inspect worktree {path}")),
        "{kept}"
    );
    assert!(clean.is_dir() && repo.is_dir());
}

#[test]
fn cleanup_removes_in_layout_worktree_sorted_before_its_repository() {
    cleanup_removes_in_layout_worktree("aa-app");
}

#[test]
fn cleanup_removes_in_layout_worktree_sorted_after_its_repository() {
    cleanup_removes_in_layout_worktree("zz-app");
}

fn cleanup_removes_in_layout_worktree(name: &str) {
    let f = Fixture::new();
    let repo = f.repo("app");
    let other = f.repo("zzz-other");
    let worktree = repo.with_file_name(name);
    f.git(
        &repo,
        &[
            "worktree",
            "add",
            "-qb",
            "topic",
            worktree.to_str().unwrap(),
        ],
    );

    let preview = f.cli(&[
        "cleanup",
        "--no-cache",
        "--include-worktrees",
        "--dry-run",
        "--format=json",
    ]);
    let err = String::from_utf8_lossy(&preview.stderr);
    assert!(preview.status.success(), "{err}");
    assert_eq!(
        err.matches(&worktree.display().to_string()).count(),
        1,
        "{err}"
    );
    let repositories = serde_json::json!([repo, other]);
    let report: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(report["candidates"], repositories);
    assert!(repo.is_dir() && worktree.is_dir() && other.is_dir());

    let cleanup = f.cli(&[
        "cleanup",
        "--no-cache",
        "--include-worktrees",
        "--yes",
        "--format=json",
    ]);
    let err = String::from_utf8_lossy(&cleanup.stderr);
    assert!(cleanup.status.success(), "{err}");
    let report: serde_json::Value = serde_json::from_slice(&cleanup.stdout).unwrap();
    assert_eq!(report["candidates"], repositories);
    assert_eq!(report["deleted"], repositories);
    assert!(!repo.exists() && !worktree.exists() && !other.exists());
}

#[test]
fn cleanup_without_opt_in_keeps_in_layout_worktrees_and_removes_independent_clones() {
    let f = Fixture::new();
    let repo = f.repo("app");
    let clone = f.repo("app.worktrees/independent");
    f.git(
        &clone,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:tools/app.git",
        ],
    );
    let worktree = repo.with_file_name("app-topic");
    f.git(
        &repo,
        &[
            "worktree",
            "add",
            "-qb",
            "topic",
            worktree.to_str().unwrap(),
        ],
    );

    let cleanup = f.cli(&["cleanup", "--no-cache", "--yes", "--format=json"]);
    let err = String::from_utf8_lossy(&cleanup.stderr);
    assert!(cleanup.status.success(), "{err}");
    let report: serde_json::Value = serde_json::from_slice(&cleanup.stdout).unwrap();
    assert_eq!(report["deleted"], serde_json::json!([clone]));
    assert!(repo.is_dir() && worktree.is_dir() && !clone.exists());
}

#[test]
fn cleanup_still_lists_worktrees_whose_main_checkout_is_outside_the_layout() {
    let f = Fixture::new();
    let repo = f.repo("app");
    let outside = native(f.dir.path().join("outside"));
    fs::rename(&repo, &outside).unwrap();
    let worktree = repo.with_file_name("app-topic");
    f.git(
        &outside,
        &[
            "worktree",
            "add",
            "-qb",
            "topic",
            worktree.to_str().unwrap(),
        ],
    );

    let cleanup = f.cli(&["cleanup", "--no-cache", "--dry-run", "--format=json"]);
    let err = String::from_utf8_lossy(&cleanup.stderr);
    assert!(cleanup.status.success(), "{err}");
    let report: serde_json::Value = serde_json::from_slice(&cleanup.stdout).unwrap();
    assert_eq!(report["candidates"], serde_json::json!([worktree]));
}

#[test]
fn cleanup_keeps_a_repo_with_an_evaluation_error_and_lists_other_candidates() {
    let f = Fixture::new();
    let broken = f.repo("broken");
    let clean = f.repo("clean");
    f.tool(
        "git",
        r#"
if [ "$PWD" = "$HOME/comGithub/tools/broken" ] && [ "$1" = stash ]; then exit 1; fi
PATH=${PATH#*:} exec git "$@""#,
    );

    let cleanup = f.cli(&["cleanup", "--no-cache", "--dry-run"]);
    assert!(
        cleanup.status.success(),
        "{}",
        String::from_utf8_lossy(&cleanup.stderr)
    );
    let stdout = String::from_utf8(cleanup.stdout).unwrap();
    let (eligible, kept) = stdout.split_once("1 repo(s) kept").unwrap();
    assert!(eligible.contains("1 repo(s) eligible") && eligible.contains("github:tools/clean"));
    assert!(kept.contains("github:tools/broken") && kept.contains("git stash failed"));
    assert!(broken.is_dir() && clean.is_dir());
}

#[test]
fn incomplete_worktree_inspections_cannot_be_overridden() {
    let f = Fixture::new();
    let repo = f.repo("offline");
    let external = f.dir.path().join("external");
    f.git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            external.to_str().unwrap(),
        ],
    );

    for fault in [
        r#"[ "$PWD" = "$HOME/external" ] && [ "$1" = rev-parse ] && exit 1"#,
        r#"[ "$PWD" = "$HOME/external" ] && [ "$1" = status ] && exit 1"#,
        r#"[ "$PWD" = "$HOME/external" ] && [ "$3" = --git-common-dir ] && { echo "$HOME/other/.git"; exit 0; }"#,
        r#"[ "$1 $2" = "worktree list" ] && { printf 'worktree %s\0branch refs/heads/main\0\0worktree %s\0HEAD abc\0\0' "$PWD" "$HOME/external"; exit 0; }"#,
    ] {
        f.tool(
            "git",
            &format!("{fault}\nPATH=${{PATH#*:}} exec git \"$@\""),
        );
        let delete = f.cli(&[
            "delete",
            "github:tools/offline",
            "--dry-run",
            "--include-worktrees",
            "--include-dirty",
            "--include-unpushed",
            "--include-stashed",
        ]);
        assert_eq!(delete.status.code(), Some(1), "{fault}");
        let err = String::from_utf8_lossy(&delete.stderr);
        assert!(
            err.contains(&format!(
                "Refusing to delete — cannot inspect worktree: {}.",
                external.display()
            )),
            "{fault}: {err}"
        );
        assert!(!String::from_utf8_lossy(&delete.stdout).contains("cannot inspect worktree"));
    }
}

const INCLUDE_ALL: [&str; 4] = [
    "--include-worktrees",
    "--include-dirty",
    "--include-unpushed",
    "--include-stashed",
];

impl Fixture {
    /// Both commands keep the only repository, tools/parent, and say why.
    fn assert_kept(&self, reason: &str, flags: &[&str]) {
        let repo = native(self.dir.path().join("comGithub/tools/parent"));
        for mode in ["--dry-run", "--yes"] {
            let delete = self.cli(&[&["delete", "github:tools/parent", mode], flags].concat());
            assert_eq!(delete.status.code(), Some(1));
            let err = String::from_utf8_lossy(&delete.stderr);
            assert!(
                err.contains(&format!("Refusing to delete — {reason}")),
                "{err}"
            );
            let cleanup = self.cli(&[&["cleanup", "--no-cache", mode], flags].concat());
            assert!(cleanup.status.success());
            let out = String::from_utf8_lossy(&cleanup.stdout);
            assert!(
                out.contains("1 idle repo(s) kept") && out.contains(reason),
                "{out}"
            );
            assert!(repo.is_dir());
        }
    }

    /// Record everything in the working tree as a pushed commit.
    fn publish(&self, repo: &Path) {
        self.git(repo, &["add", "."]);
        // Git records a junction as a folder, so adding one can change nothing.
        self.git(repo, &["commit", "--allow-empty", "-qm", "Update"]);
        self.git(repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    }

    /// A checkout with its own .git directory and a commit that exists nowhere else.
    fn local_checkout(&self, path: &Path) {
        fs::create_dir_all(path).unwrap();
        self.git(path, &["init", "-q", "-b", "main"]);
        self.git(path, &["commit", "--allow-empty", "-qm", "Local only"]);
    }
}

fn nested(root: &Path, checkout: &Path) -> String {
    format!(
        "{} contains another repository or checkout at {}. Move or delete it first",
        root.display(),
        native(checkout.to_owned()).display()
    )
}

#[test]
fn submodule_data_blocks_deletion_and_cleanup_until_it_is_gone() {
    let f = Fixture::new();
    let repo = f.repo("parent");
    let data = |owner: &Path| format!("submodule data in {}", owner.display());

    let lib = repo.join("lib");
    f.local_checkout(&lib);
    fs::write(
        repo.join(".gitmodules"),
        "[submodule \"lib\"]\npath = lib\nurl = https://github.com/tools/lib.git\n",
    )
    .unwrap();
    f.publish(&repo);
    f.assert_kept(&nested(&repo, &lib), &INCLUDE_ALL);

    f.git(&repo, &["submodule", "--quiet", "init"]);
    f.git(&repo, &["submodule", "--quiet", "absorbgitdirs"]);
    assert!(lib.join(".git").is_file());
    f.assert_kept(&data(&repo), &INCLUDE_ALL);

    f.git(&repo, &["submodule", "--quiet", "deinit", "lib"]);
    assert!(!lib.join(".git").exists());
    f.assert_kept(&data(&repo), &INCLUDE_ALL);

    // A linked worktree has submodule data of its own.
    let external = f.dir.path().join("external");
    let path = external.to_str().unwrap();
    f.git(&repo, &["worktree", "add", "-q", "--detach", path]);
    let linked = repo.join(".git/worktrees/external/modules");
    fs::rename(repo.join(".git/modules"), &linked).unwrap();
    f.assert_kept(&data(&external), &INCLUDE_ALL);

    // Empty folders left after removing the data hold no work.
    fs::remove_dir_all(linked.join("lib")).unwrap();
    fs::remove_dir(&linked).unwrap();
    fs::create_dir_all(repo.join(".git/modules/nested")).unwrap();
    let delete = f.cli(&[
        "delete",
        "github:tools/parent",
        "--yes",
        "--include-worktrees",
    ]);
    assert!(
        delete.status.success(),
        "{}",
        String::from_utf8_lossy(&delete.stderr)
    );
    assert!(!repo.exists());
}

#[test]
fn a_submodule_of_another_branch_blocks_deletion_and_cleanup() {
    let f = Fixture::new();
    let repo = f.repo("parent");
    f.git(&repo, &["switch", "-qc", "feature"]);
    let lib = repo.join("lib");
    f.local_checkout(&lib);
    f.git(
        &repo,
        &[
            "submodule",
            "--quiet",
            "add",
            "https://github.com/tools/lib.git",
            "lib",
        ],
    );
    f.git(&repo, &["commit", "-qm", "Add lib"]);
    f.git(
        &repo,
        &["update-ref", "refs/remotes/origin/feature", "HEAD"],
    );
    f.git(&repo, &["switch", "-q", "main"]);
    assert!(lib.join(".git").is_dir() && !repo.join(".git/modules").exists());
    f.assert_kept(&nested(&repo, &lib), &["--include-dirty"]);

    fs::write(repo.join(".gitignore"), "/lib/\n").unwrap();
    f.publish(&repo);
    f.assert_kept(&nested(&repo, &lib), &[]);
}

#[test]
fn nested_checkouts_block_deletion_and_cleanup() {
    let (f, repo, _, external) = worktrees_for_nested_repositories();
    for root in [&repo, &external] {
        let clone = native(root.join("vendor/deep/tool"));
        f.local_checkout(&clone);
        f.assert_kept(&nested(root, &clone), &INCLUDE_ALL);
        fs::remove_dir_all(root.join("vendor")).unwrap();
    }
}

#[test]
fn checkouts_in_registered_worktrees_block_deletion_but_the_worktrees_do_not() {
    let (f, repo, topic, external) = worktrees_for_nested_repositories();
    let clone = native(topic.join("vendor/tool"));
    f.local_checkout(&clone);
    f.assert_kept(&nested(&repo, &clone), &INCLUDE_ALL);
    fs::remove_dir_all(topic.join("vendor")).unwrap();

    let delete = f.cli(&[
        "delete",
        "github:tools/parent",
        "--yes",
        "--include-worktrees",
    ]);
    assert!(
        delete.status.success(),
        "{}",
        String::from_utf8_lossy(&delete.stderr)
    );
    assert!(!repo.exists() && !external.exists());
}

fn worktrees_for_nested_repositories() -> (Fixture, PathBuf, PathBuf, PathBuf) {
    let f = Fixture::new();
    let repo = f.repo("parent");
    fs::write(repo.join(".gitignore"), "/.worktrees/\nvendor/\n").unwrap();
    f.publish(&repo);
    let topic = native(repo.join(".worktrees/topic"));
    let external = f.dir.path().join("external");
    for tree in [&topic, &external] {
        let path = tree.to_str().unwrap();
        f.git(&repo, &["worktree", "add", "-q", "--detach", path]);
    }
    (f, repo, topic, external)
}

#[test]
fn bare_repositories_block_deletion_and_cleanup() {
    let (f, repo, _, _) = worktrees_for_nested_repositories();
    for dir in [repo.join("vendor/deep/tool.git"), repo.join("vendor")] {
        f.git(&repo, &["init", "-q", "--bare", dir.to_str().unwrap()]);
        f.assert_kept(&nested(&repo, &dir), &INCLUDE_ALL);
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn bare_repositories_in_linked_worktrees_are_kept() {
    let (f, repo, topic, external) = worktrees_for_nested_repositories();
    for (root, dir) in [
        (&repo, topic.join("vendor/tool")),
        (&external, external.join("vendor/tool")),
    ] {
        f.git(&repo, &["init", "-q", "--bare", dir.to_str().unwrap()]);
        f.assert_kept(&nested(root, &dir), &INCLUDE_ALL);
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn repositories_in_git_backups_are_kept() {
    let (f, repo, _, _) = worktrees_for_nested_repositories();
    let dir = repo.join(".git/backup/tool.git");
    f.git(&repo, &["init", "-q", "--bare", dir.to_str().unwrap()]);
    f.assert_kept(&nested(&repo, &dir), &INCLUDE_ALL);
    fs::remove_dir_all(&dir).unwrap();
    let hidden = repo.join(".git/backup/tool");
    f.local_checkout(&hidden);
    f.assert_kept(&nested(&repo, &hidden), &INCLUDE_ALL);
    fs::remove_dir_all(hidden).unwrap();
}

#[test]
fn bare_repositories_with_linked_objects_are_kept() {
    let (f, repo, _, _) = worktrees_for_nested_repositories();
    // Git accepts symbolic links for the folders of a repository.
    let linked = repo.join("vendor/linked");
    let store = f.dir.path().join("store");
    f.git(&repo, &["init", "-q", "--bare", linked.to_str().unwrap()]);
    fs::rename(linked.join("objects"), &store).unwrap();
    shim::link_dir(&store, &linked.join("objects"));
    f.assert_kept(&nested(&repo, &linked), &INCLUDE_ALL);
}

#[test]
fn removing_a_worktree_keeps_a_bare_repository_inside_it() {
    let f = Fixture::new();
    let repo = f.repo("parent");
    fs::write(repo.join(".gitignore"), "vendor/\n").unwrap();
    f.publish(&repo);
    let external = f.dir.path().join("external");
    let path = external.to_str().unwrap();
    f.git(&repo, &["worktree", "add", "-q", "--detach", path]);
    let bare = external.join("vendor/tool");
    f.git(&repo, &["init", "-q", "--bare", bare.to_str().unwrap()]);
    fs::write(f.dir.path().join("forgemap.config.json"), "{}").unwrap();
    let remove = || {
        f.command(env!("CARGO_BIN_EXE_forgemap"))
            .args(["worktree", "remove", path, "--yes"])
            .current_dir(&repo)
            .output()
            .unwrap()
    };
    let out = remove();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(&nested(&external, &bare)), "{err}");
    assert!(bare.is_dir());
    fs::remove_dir_all(bare).unwrap();
    let out = remove();
    assert!(
        out.status.success() && !external.exists(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn committed_bare_repositories_block_only_with_local_changes() {
    let f = Fixture::new();
    let repo = f.repo("parent");
    fs::write(repo.join(".gitignore"), "*.local\n").unwrap();
    let data = repo.join("tests/[data]/sample.git");
    f.git(&repo, &["init", "-q", "--bare", data.to_str().unwrap()]);
    for dir in ["objects", "refs"] {
        fs::write(data.join(dir).join("keep"), "").unwrap();
    }
    f.publish(&repo);

    let local = data.join("objects/pack.local");
    fs::write(&local, "").unwrap();
    f.assert_kept(&nested(&repo, &data), &INCLUDE_ALL);
    fs::remove_file(local).unwrap();
    let head = fs::read(data.join("HEAD")).unwrap();
    fs::write(data.join("HEAD"), "ref: refs/heads/other\n").unwrap();
    f.assert_kept(&nested(&repo, &data), &INCLUDE_ALL);
    fs::write(data.join("HEAD"), head).unwrap();

    let delete = f.cli(&["delete", "github:tools/parent", "--yes"]);
    let err = String::from_utf8_lossy(&delete.stderr);
    assert!(delete.status.success() && !repo.exists(), "{err}");
}

#[test]
fn committed_links_do_not_cover_the_data_of_a_bare_repository() {
    let f = Fixture::new();
    let repo = f.repo("parent");
    fs::write(repo.join(".gitignore"), "/cache/\n").unwrap();
    let data = repo.join("data/sample");
    f.git(&repo, &["init", "-q", "--bare", data.to_str().unwrap()]);
    for dir in ["objects/pack", "refs/heads"] {
        fs::write(data.join(dir).join("keep"), "").unwrap();
    }
    let cache = repo.join("cache");
    fs::create_dir(&cache).unwrap();
    for part in ["objects", "refs", "objects/pack", "refs/heads"] {
        let store = cache.join("store");
        fs::rename(data.join(part), &store).unwrap();
        shim::link_dir(&store, &data.join(part));
        f.publish(&repo);
        f.assert_kept(&nested(&repo, &data), &INCLUDE_ALL);
        shim::unlink_dir(&data.join(part));
        fs::rename(&store, data.join(part)).unwrap();
    }
}

#[test]
fn a_bare_repository_in_the_root_of_a_checkout_blocks_deletion() {
    let f = Fixture::new();
    let repo = f.repo("parent");
    fs::write(
        repo.join(".gitignore"),
        "/.worktrees/\n/.gitignore\n/HEAD\n/config\n/objects/\n/refs/\n",
    )
    .unwrap();
    let topic = native(repo.join(".worktrees/topic"));
    let path = topic.to_str().unwrap();
    f.git(&repo, &["worktree", "add", "-qb", "topic", path]);
    fs::copy(repo.join(".gitignore"), topic.join(".gitignore")).unwrap();
    for root in [&topic, &repo] {
        let fresh = f.dir.path().join("fresh");
        f.git(&repo, &["init", "-q", "--bare", fresh.to_str().unwrap()]);
        for part in ["HEAD", "config", "objects", "refs"] {
            fs::rename(fresh.join(part), root.join(part)).unwrap();
        }
        fs::remove_dir_all(fresh).unwrap();
        let reason = format!(
            "{} also contains the files of a bare repository (HEAD, objects, refs and others). Move them out first",
            root.display()
        );
        f.assert_kept(&reason, &INCLUDE_ALL);
        for part in ["objects", "refs"] {
            fs::remove_dir_all(root.join(part)).unwrap();
        }
    }

    // Committed files with these names do not block, whatever else is ignored.
    fs::write(repo.join(".gitignore"), "/.worktrees/\n/cache/\n").unwrap();
    fs::create_dir(repo.join("cache")).unwrap();
    fs::write(repo.join("cache/file"), "").unwrap();
    for dir in ["objects", "refs"] {
        fs::create_dir(repo.join(dir)).unwrap();
        fs::write(repo.join(dir).join("keep"), "").unwrap();
    }
    f.publish(&repo);
    let delete = f.cli(&["delete", "github:tools/parent", "--yes"]);
    let err = String::from_utf8_lossy(&delete.stderr);
    assert!(delete.status.success() && !repo.exists(), "{err}");
}

#[test]
fn delete_first_removes_a_worktree_in_another_one() {
    check_worktree_in_another_one(&["delete", "github:tools/parent"]);
}

#[test]
fn cleanup_first_removes_a_worktree_in_another_one() {
    check_worktree_in_another_one(&["cleanup"]);
}

fn check_worktree_in_another_one(command: &[&str]) {
    let f = Fixture::new();
    let repo = f.repo("parent");
    fs::write(repo.join(".gitignore"), "/inner/\n").unwrap();
    f.publish(&repo);
    let outer = f.dir.path().join("outer");
    for tree in [&outer, &outer.join("inner")] {
        let path = tree.to_str().unwrap();
        f.git(&repo, &["worktree", "add", "-q", "--detach", path]);
    }
    // Like Git for Windows 2.45, which needs the folder around a worktree.
    f.tool(
        "git",
        r#"if [ "$1 $2" = "worktree remove" ]; then
  for last; do :; done
  echo removed >> "$HOME/removed"
  [ -d "${last%[/\\]*}" ] || exit 1
fi
PATH=${PATH#*:} exec git "$@""#,
    );
    let out = f.cli(&[command, &["--include-worktrees", "--yes"]].concat());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{command:?}: {err}");
    assert!(!repo.exists() && !outer.exists(), "{command:?}: {err}");
    let removed = fs::read_to_string(f.dir.path().join("removed")).unwrap();
    assert_eq!(removed.lines().count(), 2);
}

#[test]
fn the_data_of_a_repository_never_blocks_its_own_deletion() {
    let f = Fixture::new();
    let repo = f.repo("parent");
    fs::write(repo.join(".gitignore"), "/cache/\n/.worktrees/\n").unwrap();
    f.publish(&repo);
    // Branches can be named like the parts of a repository.
    for name in ["HEAD", "objects/a", "refs/a"] {
        let name = format!("topic/{name}");
        f.git(&repo, &["branch", &name]);
        f.git(
            &repo,
            &["update-ref", &format!("refs/remotes/origin/{name}"), "main"],
        );
    }
    let topic = native(repo.join(".worktrees/topic"));
    let path = topic.to_str().unwrap();
    f.git(&repo, &["worktree", "add", "-q", "--detach", path]);
    f.git(&topic, &["update-ref", "refs/worktree/mark", "HEAD"]);
    // These are parts of a repository, but none is complete.
    fs::create_dir_all(repo.join("cache/a/objects")).unwrap();
    fs::create_dir_all(repo.join("cache/a/refs")).unwrap();
    fs::create_dir_all(repo.join("cache/b/objects")).unwrap();
    fs::write(repo.join("cache/b/HEAD"), "").unwrap();
    fs::write(repo.join("cache/b/refs"), "").unwrap();

    let delete = f.cli(&["delete", "github:tools/parent", "--yes"]);
    let err = String::from_utf8_lossy(&delete.stderr);
    assert!(delete.status.success() && !repo.exists(), "{err}");
}

#[test]
fn a_checkout_that_appears_before_removal_blocks_it() {
    let f = Fixture::new();
    let repo = f.repo("parent");
    fs::write(repo.join(".gitignore"), "/late/\n").unwrap();
    f.publish(&repo);
    // The second remote lookup belongs to the check right before the removal.
    f.tool(
        "gh",
        r#"[ ! -e "$HOME/asked" ] || mkdir -p "$HOME/comGithub/tools/parent/late/.git"
touch "$HOME/asked"
github_repo "${2#repos/}""#,
    );
    let delete = f.cli(&["delete", "github:tools/parent", "--yes"]);
    assert_eq!(delete.status.code(), Some(1));
    let err = String::from_utf8_lossy(&delete.stderr);
    assert!(err.contains(&nested(&repo, &repo.join("late"))), "{err}");
    assert!(repo.join("late/.git").is_dir());
}

#[test]
fn an_unreadable_folder_blocks_deletion_and_cleanup() {
    let f = Fixture::new();
    let repo = f.repo("parent");
    fs::write(repo.join(".gitignore"), "/private/\n").unwrap();
    f.publish(&repo);
    let private = repo.join("private");
    fs::create_dir(&private).unwrap();
    shim::set_listable(&private, false);
    // Root can read every folder.
    if fs::read_dir(&private).is_err() {
        f.assert_kept(
            &format!("Cannot inspect {} for nested checkouts", private.display()),
            &INCLUDE_ALL,
        );
    }
    shim::set_listable(&private, true);
}

const REMOVALS: [&[&str]; 2] = [
    &["delete", "github:tools/parent", "--yes"],
    &["cleanup", "--no-cache", "--yes"],
];

/// What can happen in the checkout `$R` while the forge answers, why that keeps it, and the
/// option that allows it.
type Change = (&'static str, &'static str, Option<&'static str>);
const DIRTY: Change = (
    r#"echo work > "$R/work""#,
    "uncommitted changes in",
    Some("--include-dirty"),
);
const UNPUSHED: Change = (
    r#"commit --allow-empty -qm Work"#,
    "unpushed commits",
    Some("--include-unpushed"),
);
const STASHED: Change = (
    r#"echo work > "$R/work"; commit --allow-empty -qm Base; git -C "$R" update-ref refs/remotes/origin/x HEAD
run stash push -qu"#,
    "stashed work (1 stash)",
    Some("--include-stashed"),
);
const SUBMODULE: Change = (
    r#"M=$(git -C "$R" rev-parse --path-format=absolute --git-path modules)
mkdir -p "$M/lib"; echo work > "$M/lib/HEAD""#,
    "submodule data in",
    None,
);
const CHECKOUT: Change = (
    r#"git init -q "$R/ignored/tool""#,
    "another repository or checkout",
    None,
);
const BARE: Change = (
    r#"git init -q --bare "$R/ignored/tool""#,
    "another repository or checkout",
    None,
);
const WORKTREE: Change = (
    r#"git -C "$R" worktree add -q --detach "$R/ignored/tree""#,
    "ignored",
    None,
);
const ORIGIN: Change = (
    r#"git -C "$R" remote set-url origin git@github.com:tools/other.git"#,
    "its origin changed",
    None,
);
const REPLACED: Change = ("replace", "another repository is there now", None);

impl Fixture {
    /// Make `change` happen while the forge answers for the given time.
    fn while_asked(&self, round: usize, checkout: &str, change: &str) {
        let _ = fs::remove_file(self.dir.path().join("asked"));
        self.tool(
            "gh",
            &format!(
                r#"R="$HOME/{checkout}"
run() {{ git -C "$R" -c user.name=Fixture -c user.email=fixture@example.invalid "$@"; }}
commit() {{ run commit "$@"; }}
replace() {{
  if [ -d "$R/.git" ]; then
    mv "$R" "$HOME/before" && cp -R "$HOME/before" "$R"
  else
    main="$HOME/comGithub/tools/parent"
    git -C "$main" worktree remove "$R" && git -C "$main" worktree add -q "$R" topic
  fi
}}
export GIT_AUTHOR_DATE=2018-01-02T03:04:05Z GIT_COMMITTER_DATE=2018-01-02T03:04:05Z
echo asked >> "$HOME/asked"
if [ "$(wc -l < "$HOME/asked")" -eq {round} ]; then
{{ {change}
}} >&2
fi
github_repo "${{2#repos/}}""#
            ),
        );
    }

    fn parent(&self) -> PathBuf {
        let repo = self.repo("parent");
        fs::write(repo.join(".gitignore"), "/ignored/\n").unwrap();
        self.publish(&repo);
        repo
    }

    /// The forge answers once for the report and once before the removal.
    fn assert_asked_twice(&self) {
        let asked = fs::read_to_string(self.dir.path().join("asked")).unwrap();
        assert_eq!(asked.lines().count(), 2);
    }
}

// Keep each kind of late change independent. On Windows the combined loop
// took longer than the entire intended CI budget.
#[test]
fn delete_rechecks_uncommitted_changes() {
    check_late_change(REMOVALS[0], DIRTY);
}

#[test]
fn cleanup_rechecks_uncommitted_changes() {
    check_late_change(REMOVALS[1], DIRTY);
}

#[test]
fn delete_rechecks_unpushed_commits() {
    check_late_change(REMOVALS[0], UNPUSHED);
}

#[test]
fn cleanup_rechecks_unpushed_commits() {
    check_late_change(REMOVALS[1], UNPUSHED);
}

#[test]
fn delete_rechecks_stashed_work() {
    check_late_change(REMOVALS[0], STASHED);
}

#[test]
fn cleanup_rechecks_stashed_work() {
    check_late_change(REMOVALS[1], STASHED);
}

#[test]
fn delete_rechecks_submodule_data() {
    check_late_change(REMOVALS[0], SUBMODULE);
}

#[test]
fn cleanup_rechecks_submodule_data() {
    check_late_change(REMOVALS[1], SUBMODULE);
}

#[test]
fn delete_rechecks_nested_checkouts() {
    check_late_change(REMOVALS[0], CHECKOUT);
}

#[test]
fn cleanup_rechecks_nested_checkouts() {
    check_late_change(REMOVALS[1], CHECKOUT);
}

#[test]
fn delete_rechecks_nested_bare_repositories() {
    check_late_change(REMOVALS[0], BARE);
}

#[test]
fn cleanup_rechecks_nested_bare_repositories() {
    check_late_change(REMOVALS[1], BARE);
}

#[test]
fn delete_rechecks_nested_worktrees() {
    check_late_change(REMOVALS[0], WORKTREE);
}

#[test]
fn cleanup_rechecks_nested_worktrees() {
    check_late_change(REMOVALS[1], WORKTREE);
}

#[test]
fn delete_rechecks_the_origin() {
    check_late_change(REMOVALS[0], ORIGIN);
}

#[test]
fn cleanup_rechecks_the_origin() {
    check_late_change(REMOVALS[1], ORIGIN);
}

#[test]
fn delete_rechecks_for_another_repository() {
    check_late_change(REMOVALS[0], REPLACED);
}

#[test]
fn cleanup_rechecks_for_another_repository() {
    check_late_change(REMOVALS[1], REPLACED);
}

fn check_late_change(command: &[&str], (change, reason, option): Change) {
    let mut others = INCLUDE_ALL.to_vec();
    others.retain(|other| Some(*other) != option);
    for (round, flags) in [(1, &[][..]), (2, &[]), (2, &others)] {
        let f = Fixture::new();
        let repo = f.parent();
        f.while_asked(round, "comGithub/tools/parent", change);
        let out = f.cli(&[command, flags].concat());
        let all = [out.stdout, out.stderr].concat();
        let all = String::from_utf8_lossy(&all);
        let case = format!("{command:?} {flags:?} {round} {change}: {all}");
        assert!(all.contains(reason), "{case}");
        assert!(repo.join(".gitignore").is_file(), "{case}");
        // The report of a cleanup can already say why it keeps the repository.
        if round == 2 {
            assert_eq!(out.status.code(), Some(1), "{case}");
            f.assert_asked_twice();
        }
    }
    if let Some(option) = option {
        let f = Fixture::new();
        let repo = f.parent();
        f.while_asked(2, "comGithub/tools/parent", change);
        let out = f.cli(&[command, &[option]].concat());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !repo.exists(), "{change}: {err}");
        f.assert_asked_twice();
    }
}

#[test]
fn worktree_removal_rechecks_uncommitted_changes() {
    check_late_worktree_change(DIRTY);
}

#[test]
fn worktree_removal_rechecks_unpushed_commits() {
    check_late_worktree_change(UNPUSHED);
}

#[test]
fn worktree_removal_rechecks_stashed_work() {
    check_late_worktree_change(STASHED);
}

#[test]
fn worktree_removal_rechecks_submodule_data() {
    check_late_worktree_change(SUBMODULE);
}

#[test]
fn worktree_removal_rechecks_nested_checkouts() {
    check_late_worktree_change(CHECKOUT);
}

#[test]
fn worktree_removal_rechecks_nested_bare_repositories() {
    check_late_worktree_change(BARE);
}

#[test]
fn worktree_removal_rechecks_nested_worktrees() {
    check_late_worktree_change(WORKTREE);
}

#[test]
fn worktree_removal_rechecks_the_origin() {
    check_late_worktree_change(ORIGIN);
}

#[test]
fn worktree_removal_rechecks_for_another_repository() {
    check_late_worktree_change(REPLACED);
}

fn check_late_worktree_change((change, reason, option): Change) {
    let all = &INCLUDE_ALL[1..];
    // A new commit is another state than the one that the user selected.
    let moved = change.contains("commit");
    let option = option.filter(|_| !moved);
    for flags in [&[][..], option.as_slice(), all] {
        let f = Fixture::new();
        let repo = f.parent();
        let tree = f.dir.path().join("topic");
        let path = tree.to_str().unwrap();
        f.git(&repo, &["worktree", "add", "-qb", "topic", path]);
        fs::write(f.dir.path().join("forgemap.config.json"), "{}").unwrap();
        f.while_asked(2, "topic", change);
        let remove = [&["worktree", "remove", "topic", "--yes"], flags].concat();
        let mut command = f.command(env!("CARGO_BIN_EXE_forgemap"));
        let out = command.current_dir(&repo).args(&remove).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        let allowed = option.is_some_and(|option| flags.contains(&option));
        assert_eq!(out.status.success(), allowed, "{remove:?} {change}: {err}");
        assert_eq!(tree.join(".gitignore").is_file(), !allowed, "{change}");
        if !allowed {
            let reason = if moved { "Worktree changed" } else { reason };
            assert!(err.contains(reason), "{remove:?} {change}: {err}");
        }
        assert!(repo.is_dir());
        f.assert_asked_twice();
    }
}

#[test]
fn delete_rechecks_external_worktrees() {
    check_external_worktrees(REMOVALS[0]);
}

#[test]
fn cleanup_rechecks_external_worktrees() {
    check_external_worktrees(REMOVALS[1]);
}

fn check_external_worktrees(command: &[&str]) {
    let run = |f: &Fixture, reason: &str| {
        let out = f.cli(&[command, &["--include-worktrees"]].concat());
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{command:?}: {err}");
        assert!(err.contains(reason), "{command:?}: {err}");
    };
    let add = |f: &Fixture, repo: &Path| {
        let tree = f.dir.path().join("side");
        let path = tree.to_str().unwrap();
        f.git(repo, &["worktree", "add", "-q", "--detach", path]);
        tree
    };
    // In the worktree.
    let f = Fixture::new();
    let repo = f.parent();
    let tree = add(&f, &repo);
    f.while_asked(2, "side", r#"echo work > "$R/work""#);
    run(&f, "uncommitted changes in");
    assert!(tree.join("work").is_file() && repo.is_dir());

    // A worktree that was not there before.
    let f = Fixture::new();
    let repo = f.parent();
    f.while_asked(
        2,
        "comGithub/tools/parent",
        r#"git -C "$R" worktree add -q --detach "$HOME/side""#,
    );
    run(&f, "its worktrees changed");
    assert!(f.dir.path().join("side").is_dir() && repo.is_dir());

    // In the repository, while Git removes the worktree.
    let f = Fixture::new();
    let repo = f.parent();
    let tree = add(&f, &repo);
    f.tool(
        "git",
        r#"[ "$1 $2" != "worktree remove" ] || echo work > "$HOME/comGithub/tools/parent/work"
    PATH=${PATH#*:} exec git "$@""#,
    );
    run(&f, "uncommitted changes in");
    assert!(!tree.exists() && repo.join("work").is_file());
}

// The first answer comes after the local part of the report.
#[test]
fn delete_keeps_worktrees_that_change_during_the_report() {
    check_reported_worktrees(REMOVALS[0], 1);
}

#[test]
fn cleanup_keeps_worktrees_that_change_during_the_report() {
    check_reported_worktrees(REMOVALS[1], 1);
}

#[test]
fn delete_only_removes_the_reported_worktrees() {
    check_reported_worktrees(REMOVALS[0], 2);
}

#[test]
fn cleanup_only_removes_the_reported_worktrees() {
    check_reported_worktrees(REMOVALS[1], 2);
}

fn check_reported_worktrees(command: &[&str], round: usize) {
    for change in [
        r#"git -C "$R" worktree add -q "$HOME/new" other"#,
        r#"git -C "$R" worktree move "$HOME/side" "$HOME/new"; git -C "$R" worktree add -q "$HOME/side" other"#,
        r#"git -C "$R" worktree remove "$HOME/side"; git -C "$R" worktree add -q "$HOME/side" topic"#,
        r#"git -C "$HOME/side" checkout -q other"#,
        r#"git -C "$HOME/side" checkout -q --detach"#,
    ] {
        let f = Fixture::new();
        let repo = f.parent();
        f.git(&repo, &["branch", "other"]);
        let side = f.dir.path().join("side");
        let path = side.to_str().unwrap();
        f.git(&repo, &["worktree", "add", "-qb", "topic", path]);
        f.while_asked(round, "comGithub/tools/parent", change);
        let out = f.cli(&[command, &INCLUDE_ALL].concat());
        let err = String::from_utf8_lossy(&out.stderr);
        let case = format!("{command:?} {round} {change}: {err}");
        assert_eq!(out.status.code(), Some(1), "{case}");
        assert!(err.contains("its worktrees changed"), "{case}");
        assert!(repo.is_dir() && side.is_dir(), "{case}");
        assert_eq!(f.dir.path().join("new").is_dir(), change.contains("/new"));
    }
}

/// What happens while Git removes the first worktree, and why that stops the removal.
const LATE_EDIT: (&str, &str) = ("echo work > work", "uncommitted changes in");
const FREEZE: (&str, &str) = ("git config forgemap.frozen true", "frozen");
/// Git removes the worktree and fails then.
const FAILURE: (&str, &str) = (r#"git "$@"; exit 1"#, "git worktree failed");

#[test]
fn delete_reports_removed_worktrees_after_a_late_edit() {
    check_stopped_removal(REMOVALS[0], LATE_EDIT, false);
}

#[test]
fn delete_reports_removed_worktrees_after_a_late_edit_as_json() {
    check_stopped_removal(REMOVALS[0], LATE_EDIT, true);
}

#[test]
fn cleanup_reports_removed_worktrees_after_a_late_edit() {
    check_stopped_removal(REMOVALS[1], LATE_EDIT, false);
}

#[test]
fn cleanup_reports_removed_worktrees_after_a_late_edit_as_json() {
    check_stopped_removal(REMOVALS[1], LATE_EDIT, true);
}

#[test]
fn cleanup_reports_removed_worktrees_after_a_freeze() {
    check_stopped_removal(REMOVALS[1], FREEZE, false);
}

#[test]
fn cleanup_reports_removed_worktrees_after_a_freeze_as_json() {
    check_stopped_removal(REMOVALS[1], FREEZE, true);
}

#[test]
fn delete_reports_removed_worktrees_after_git_fails() {
    check_stopped_removal(REMOVALS[0], FAILURE, false);
}

#[test]
fn delete_reports_removed_worktrees_after_git_fails_as_json() {
    check_stopped_removal(REMOVALS[0], FAILURE, true);
}

fn check_stopped_removal(command: &[&str], (change, reason): (&str, &str), json: bool) {
    let f = Fixture::new();
    let repo = f.parent();
    let trees = ["one", "two"].map(|name| native(f.dir.path().join(name)));
    for tree in &trees {
        let path = tree.to_str().unwrap();
        f.git(&repo, &["worktree", "add", "-q", "--detach", path]);
    }
    f.tool(
        "git",
        &format!(
            r#"PATH=${{PATH#*:}}
[ "$1 $2" != "worktree remove" ] || {{ {change}; }}
exec git "$@""#
        ),
    );
    let format: &[&str] = if json { &["--format=json"] } else { &[] };
    let out = f.cli(&[command, &["--include-worktrees"], format].concat());
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{command:?} {change}: {err}");
    assert!(repo.is_dir() && !trees[0].exists() && trees[1].is_dir());
    let gone = format!("Already removed: {}\n", trees[0].display());
    assert!(err.contains(reason) && err.contains(&gone), "{err}");
    if json {
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let gone = serde_json::json!([trees[0].to_str().unwrap()]);
        assert_eq!(report["removedWorktrees"], gone);
        let error = match command[0] {
            "delete" => {
                assert_eq!(report["deleted"], false);
                &report["error"]
            }
            _ => {
                assert_eq!(report["deleted"], serde_json::json!([]));
                &report["errors"][0]["error"]
            }
        };
        assert!(error.as_str().unwrap().contains(reason), "{report}");
    }
}

/// A repository, and for `worktree` a linked worktree, with `content` in the folder of a
/// submodule that is not checked out.
fn unused_submodule(content: &str) -> (Fixture, PathBuf, PathBuf) {
    let f = Fixture::new();
    let repo = f.parent();
    let id = "1111111111111111111111111111111111111111";
    let link = format!("160000,{id},lib ä/tool");
    f.git(&repo, &["update-index", "--add", "--cacheinfo", &link]);
    f.git(&repo, &["commit", "-qm", "Submodule"]);
    f.git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    fs::write(f.dir.path().join("forgemap.config.json"), "{}").unwrap();
    let topic = native(f.dir.path().join("topic"));
    let path = topic.to_str().unwrap();
    if content == "worktree" {
        f.git(&repo, &["worktree", "add", "-qb", "topic", path]);
    }
    for tree in [&repo, &topic] {
        if tree.is_dir() {
            let lib = tree.join("lib ä/tool");
            fs::create_dir_all(lib.join("empty")).unwrap();
            match content {
                "nothing" => {}
                "bare" => f.git(&lib, &["init", "-q", "--bare", "."]),
                "nested bare" => f.git(&lib, &["init", "-q", "--bare", "tool"]),
                "nested" => f.local_checkout(&lib.join("tool")),
                _ => fs::write(lib.join("notes"), "work").unwrap(),
            }
        }
    }
    (f, repo, topic)
}

fn submodule_files(tree: &Path) -> String {
    let lib = native(tree.join("lib ä/tool"));
    let lib = lib.display();
    format!("uncommitted changes in {lib} (a submodule that is not checked out)")
}

#[test]
fn files_in_the_folder_of_an_unused_submodule_count_as_changes() {
    let (f, repo, _) = unused_submodule("notes");
    f.assert_kept(&submodule_files(&repo), &[]);
    f.assert_kept(
        &submodule_files(&repo),
        &[
            "--include-unpushed",
            "--include-stashed",
            "--include-worktrees",
        ],
    );
}

#[test]
fn an_unused_submodule_allows_removal_without_files_or_with_the_option() {
    for command in REMOVALS {
        for (content, option) in [("nothing", &[][..]), ("notes", &["--include-dirty"])] {
            let (f, repo, _) = unused_submodule(content);
            let out = f.cli(&[command, option].concat());
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success() && !repo.exists(), "{content}: {err}");
        }
    }

    let (f, repo, topic) = unused_submodule("worktree");
    for (option, code) in [(&[][..], 1), (&["--include-dirty"], 0)] {
        let mut remove = f.command(env!("CARGO_BIN_EXE_forgemap"));
        remove.args(["worktree", "remove", "topic", "--yes"]);
        let out = remove.args(option).current_dir(&repo).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{err}");
        assert_eq!(topic.is_dir(), code == 1);
        assert_eq!(err.contains(&submodule_files(&topic)), code == 1, "{err}");
    }
}

#[test]
fn repositories_in_the_folder_of_an_unused_submodule_are_kept() {
    for content in ["bare", "nested bare", "nested"] {
        let (f, repo, _) = unused_submodule(content);
        let dir = repo.join("lib ä/tool");
        let dir = if content == "bare" {
            dir
        } else {
            dir.join("tool")
        };
        f.assert_kept(&nested(&repo, &native(dir)), &INCLUDE_ALL);
    }
}
