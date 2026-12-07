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

const INCLUDE_ALL: [&str; 4] = [
    "--include-worktrees",
    "--include-dirty",
    "--include-unpushed",
    "--include-stashed",
];

impl Fixture {
    /// Both commands keep the only repository, tools/parent, and say why.
    fn assert_kept(&self, reason: &str, flags: &[&str]) {
        let repo = self.dir.path().join("comGithub/tools/parent");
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
        self.git(repo, &["commit", "-qm", "Update"]);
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
        "{} contains nested checkout {}",
        root.display(),
        checkout.display()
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
fn nested_checkouts_block_deletion_but_registered_worktrees_do_not() {
    let f = Fixture::new();
    let repo = f.repo("parent");
    fs::write(repo.join(".gitignore"), "/.worktrees/\nvendor/\n").unwrap();
    f.publish(&repo);
    let topic = repo.join(".worktrees/topic");
    let external = f.dir.path().join("external");
    for tree in [&topic, &external] {
        let path = tree.to_str().unwrap();
        f.git(&repo, &["worktree", "add", "-q", "--detach", path]);
    }
    for root in [&repo, &external] {
        let clone = root.join("vendor/deep/tool");
        f.local_checkout(&clone);
        f.assert_kept(&nested(root, &clone), &INCLUDE_ALL);
        fs::remove_dir_all(root.join("vendor")).unwrap();
    }
    let clone = topic.join("vendor/tool");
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
echo "${2#repos/}""#,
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
    fs::set_permissions(&private, fs::Permissions::from_mode(0o000)).unwrap();
    // Root can read every folder.
    if fs::read_dir(&private).is_err() {
        f.assert_kept(
            &format!("Cannot inspect {} for nested checkouts", private.display()),
            &INCLUDE_ALL,
        );
    }
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
}
