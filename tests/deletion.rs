use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fixture = Self { dir };
        fixture.tool("gh", "echo \"${2#repos/}\"");
        fixture
    }

    fn tool(&self, name: &str, body: &str) {
        let path = self.dir.path().join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command(&self, program: &str) -> Command {
        let home = self.dir.path();
        let mut path = vec![home.to_owned()];
        path.extend(env::split_paths(&env::var_os("PATH").unwrap()));
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .envs(std::env::vars_os().filter(|(k, _)| k == "LLVM_PROFILE_FILE"))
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
        let repo = self.dir.path().join("comGithub/tools").join(name);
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

#[test]
fn submodule_data_blocks_deletion_and_cleanup_until_it_is_gone() {
    let f = Fixture::new();
    let repo = f.repo("parent");
    let refused = |owner: &Path| {
        let reason = format!("submodule data in {}", owner.display());
        let delete = f.cli(&[
            "delete",
            "github:tools/parent",
            "--yes",
            "--include-worktrees",
            "--include-dirty",
            "--include-unpushed",
            "--include-stashed",
        ]);
        assert_eq!(delete.status.code(), Some(1));
        let err = String::from_utf8_lossy(&delete.stderr);
        assert!(
            err.contains(&format!("Refusing to delete — {reason}")),
            "{err}"
        );
        let cleanup = f.cli(&["cleanup", "--no-cache", "--yes", "--include-worktrees"]);
        assert!(cleanup.status.success());
        let out = String::from_utf8_lossy(&cleanup.stdout);
        assert!(
            out.contains("1 idle repo(s) kept") && out.contains(&reason),
            "{out}"
        );
        assert!(repo.is_dir());
    };

    // The submodule keeps its own .git directory, so the parent's .git has no data.
    let lib = repo.join("lib");
    fs::create_dir(&lib).unwrap();
    f.git(&lib, &["init", "-q", "-b", "main"]);
    f.git(&lib, &["commit", "--allow-empty", "-qm", "Local only"]);
    fs::write(
        repo.join(".gitmodules"),
        "[submodule \"lib\"]\npath = lib\nurl = https://github.com/tools/lib.git\n",
    )
    .unwrap();
    f.git(&repo, &["add", "."]);
    f.git(&repo, &["commit", "-qm", "Add lib"]);
    f.git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    refused(&repo);

    f.git(&repo, &["submodule", "--quiet", "init"]);
    f.git(&repo, &["submodule", "--quiet", "absorbgitdirs"]);
    assert!(lib.join(".git").is_file());
    refused(&repo);

    f.git(&repo, &["submodule", "--quiet", "deinit", "lib"]);
    assert!(!lib.join(".git").exists());
    refused(&repo);

    // A linked worktree has submodule data of its own.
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
    let linked = repo.join(".git/worktrees/external/modules");
    fs::rename(repo.join(".git/modules"), &linked).unwrap();
    refused(&external);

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
