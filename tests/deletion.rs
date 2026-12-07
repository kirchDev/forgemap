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
        fixture.tool("gh", "echo \"${2#repos/}\"");
        fixture
    }

    fn tool(&self, name: &str, body: &str) {
        shim::tool(&self.dir.path().join(name), body);
    }

    fn command(&self, program: &str) -> Command {
        let home = self.dir.path();
        let mut path = vec![home.to_owned()];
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
fn nested_checkouts_block_deletion_but_registered_worktrees_do_not() {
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
    for root in [&repo, &external] {
        let clone = native(root.join("vendor/deep/tool"));
        f.local_checkout(&clone);
        f.assert_kept(&nested(root, &clone), &INCLUDE_ALL);
        fs::remove_dir_all(root.join("vendor")).unwrap();
    }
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

#[test]
fn bare_repositories_block_deletion_and_cleanup() {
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
    for (root, dir) in [
        (&repo, repo.join("vendor/deep/tool.git")),
        (&repo, repo.join("vendor")),
        (&repo, topic.join("vendor/tool")),
        (&external, external.join("vendor/tool")),
        (&repo, repo.join(".git/backup/tool.git")),
    ] {
        f.git(&repo, &["init", "-q", "--bare", dir.to_str().unwrap()]);
        f.assert_kept(&nested(root, &dir), &INCLUDE_ALL);
        fs::remove_dir_all(&dir).unwrap();
    }
    let hidden = repo.join(".git/backup/tool");
    f.local_checkout(&hidden);
    f.assert_kept(&nested(&repo, &hidden), &INCLUDE_ALL);
    fs::remove_dir_all(hidden).unwrap();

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
fn a_worktree_in_another_one_is_removed_first() {
    for command in [&["delete", "github:tools/parent"][..], &["cleanup"]] {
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
