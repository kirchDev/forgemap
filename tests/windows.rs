//! What differs on Windows: places, names, paths, programs, access lists and deletion.
#![cfg(windows)]

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use forgemap::platform::native;

mod shim;

struct Fixture {
    dir: tempfile::TempDir,
    home: PathBuf,
}

impl Fixture {
    /// A configuration with one root, and a `gh` that creates what it should clone.
    fn new() -> Self {
        let dir = shim::tempdir();
        let home = dir.path().join("home");
        fs::create_dir_all(dir.path().join("tools")).unwrap();
        fs::create_dir_all(home.join(".config/forgemap")).unwrap();
        let fixture = Self { dir, home };
        fixture.config(r#"{"root":"~/code"}"#);
        fixture.tool(
            "gh",
            r#"printf '%s\n' "$@" >> "$HOME/calls"
case "$1" in api) github_repo "${2#repos/}"; exit ;; esac
git init -q "$4" && git -C "$4" remote add origin "git@github.com:$3.git""#,
        );
        fixture
    }

    fn config(&self, text: &str) {
        fs::write(self.config_file(), text).unwrap();
    }

    fn config_file(&self) -> PathBuf {
        native(self.home.join(".config/forgemap/forgemap.config.json"))
    }

    fn tool(&self, name: &str, body: &str) {
        let path = self.dir.path().join("tools").join(name);
        if name == "gh" {
            shim::github_tool(&path, body);
        } else {
            shim::tool(&path, body);
        }
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.home.join("calls")).unwrap_or_default()
    }

    fn path(&self) -> Vec<PathBuf> {
        let mut path = vec![self.dir.path().join("tools")];
        path.extend(env::split_paths(&env::var_os("PATH").unwrap()));
        path
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .envs(shim::environment())
            .env("USERPROFILE", &self.home)
            .env("PATH", env::join_paths(self.path()).unwrap())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("FORGEMAP_NO_UPDATE_CHECK", "1")
            .current_dir(self.dir.path());
        command
    }

    fn forgemap(&self) -> Command {
        self.command(env!("CARGO_BIN_EXE_forgemap"))
    }

    fn cli(&self, args: &[&str]) -> String {
        text(self.forgemap().args(args), 0).0
    }

    fn fails(&self, args: &[&str]) -> String {
        text(self.forgemap().args(args), 1).1
    }

    fn git(&self, dir: &Path, args: &[&str]) {
        let identity = ["-c", "user.name=Fixture", "-c", "user.email=f@example.test"];
        let mut git = self.command("git");
        text(git.current_dir(dir).args(identity).args(args), 0);
    }

    /// A pushed checkout in the default layout.
    fn repo(&self, slug: &str) -> PathBuf {
        let repo = native(self.home.join("code/comGithub").join(slug));
        fs::create_dir_all(&repo).unwrap();
        self.git(&repo, &["init", "-qb", "main"]);
        fs::write(repo.join("file"), "text").unwrap();
        self.git(&repo, &["add", "."]);
        self.git(&repo, &["commit", "-qm", "Fixture"]);
        let origin = format!("git@github.com:{slug}.git");
        self.git(&repo, &["remote", "add", "origin", &origin]);
        self.git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        repo
    }
}

fn text(command: &mut Command, code: i32) -> (String, String) {
    let Output {
        status,
        stdout,
        stderr,
    } = command.output().unwrap();
    let (stdout, stderr) = (
        String::from_utf8(stdout).unwrap(),
        String::from_utf8(stderr).unwrap(),
    );
    assert_eq!(status.code(), Some(code), "{command:?}: {stdout}{stderr}");
    (stdout, stderr)
}

fn line(path: &Path) -> String {
    format!("{}\n", path.display())
}

/// Let everyone change a file or directory, or take that back.
fn share(path: &Path, shared: bool) {
    let change: &[&str] = if shared {
        &["/grant", "*S-1-1-0:(M)"]
    } else {
        &["/remove:g", "*S-1-1-0"]
    };
    text(Command::new("icacls").arg(path).args(change), 0);
}

#[test]
fn the_home_directory_is_home_or_else_the_user_profile() {
    let f = Fixture::new();
    let repo = f.repo("team/tool");
    assert_eq!(f.cli(&["path", "--cloned", "team/tool"]), line(&repo));
    let show: serde_json::Value = serde_json::from_str(&f.cli(&["config", "show"])).unwrap();
    assert_eq!(show["configFile"], f.config_file().to_str().unwrap());
    f.cli(&["status"]);
    assert!(f.home.join(".cache/forgemap").is_dir());

    let other = f.dir.path().join("other");
    fs::create_dir_all(other.join(".config/forgemap")).unwrap();
    let config = other.join(".config/forgemap/forgemap.config.yaml");
    fs::write(config, "root: ~/elsewhere\n").unwrap();
    let expected = line(&native(other.join("elsewhere/comGithub/team/tool")));
    let found = text(
        f.forgemap().env("HOME", &other).args(["path", "team/tool"]),
        0,
    );
    assert_eq!(found.0, expected);
    // A relative home would let the current directory supply the configuration.
    for relative in ["other", r"\other", "C:other", ""] {
        let mut path = f.forgemap();
        path.env("HOME", relative)
            .args(["path", "--cloned", "tool"]);
        assert_eq!(text(&mut path, 0).0, line(&repo), "{relative}");
    }
    let xdg = other.join(".config");
    let found = text(
        f.forgemap()
            .env("XDG_CONFIG_HOME", xdg)
            .args(["path", "team/tool"]),
        0,
    );
    assert_eq!(
        found.0,
        line(&native(f.home.join("elsewhere/comGithub/team/tool")))
    );
}

#[test]
fn every_spelling_of_a_root_gives_the_same_plain_path() {
    let f = Fixture::new();
    let repo = f.repo("team/tool");
    let root = f.home.join("code").to_str().unwrap().to_owned();
    for spelling in [
        root.clone(),
        root.replace('\\', "/"),
        format!(r"{root}\"),
        format!(r"\\?\{root}"),
        format!("{root}/../code/."),
    ] {
        f.config(&serde_json::json!({ "root": spelling }).to_string());
        assert_eq!(f.cli(&["list"]), line(&repo), "{spelling}");
        let new = native(Path::new(&root).join("comGithub/team/new"));
        assert_eq!(f.cli(&["path", "team/new"]), line(&new), "{spelling}");
    }
    let config = f.config_file().to_str().unwrap().replace('\\', "/");
    let show = f.cli(&["config", "show", "--config", &config]);
    let show: serde_json::Value = serde_json::from_str(&show).unwrap();
    assert_eq!(show["configFile"], f.config_file().to_str().unwrap());
}

#[test]
fn another_case_names_the_same_checkout() {
    let f = Fixture::new();
    let repo = f.repo("team/tool");
    let upper = repo.to_str().unwrap().to_uppercase();
    assert_eq!(f.cli(&["path", "--cloned", &upper]), line(&repo));
    let mut here = f.forgemap();
    here.current_dir(&upper);
    assert!(
        text(here.args(["move", "--no-remote-check"]), 0)
            .0
            .contains("already where origin points")
    );
    let (added, _) = text(
        f.forgemap()
            .current_dir(&upper)
            .args(["worktree", "add", "topic", "--format=json"]),
        0,
    );
    let added: serde_json::Value = serde_json::from_str(&added).unwrap();
    let topic = native(repo.join(".worktrees/topic"));
    assert_eq!(added["path"], topic.to_str().unwrap());
    // The worktree inside counts as part of the repository.
    f.cli(&["delete", "team/tool", "--dry-run"]);

    f.config(
        r#"{"root":"~/code","forges":{
            "a":{"type":"git","host":"a.test","dir":"src"},
            "b":{"type":"git","host":"b.test","dir":"SRC","root":"~/CODE"}}}"#,
    );
    assert!(f.fails(&["list"]).contains("overlap"));
}

#[test]
fn names_that_windows_cannot_store_are_refused_before_cloning() {
    let f = Fixture::new();
    f.config(
        r#"{"root":"~/code","defaultForge":"github","forges":{
            "github":{"type":"github","host":"github.com","dir":"hub"},
            "bad":{"type":"github","host":"bad.test","dir":"a:b"}}}"#,
    );
    f.cli(&["clone", "team/fine"]);
    let calls = f.calls();
    for slug in [
        "team/con",
        "team/NUL",
        "aux/tool",
        "team/com1",
        "team/Lpt9.txt",
        "team/prn.",
        "team/dot.",
        "bad:team/tool",
    ] {
        for command in ["clone", "create"] {
            let error = f.fails(&[command, slug]);
            assert!(error.contains("Windows cannot store"), "{slug}: {error}");
        }
    }
    assert_eq!(f.calls(), calls);
    let entries = fs::read_dir(f.home.join("code")).unwrap().count();
    assert_eq!(entries, 1);

    let repo = f.repo("team/tool");
    f.config("{\"root\":\"~/code\"}");
    let add = text(
        f.forgemap()
            .current_dir(&repo)
            .args(["worktree", "add", "feature/aux"]),
        1,
    );
    assert!(add.1.contains("Windows cannot store"), "{}", add.1);
}

#[test]
fn verbatim_paths_reach_neither_git_nor_the_output() {
    let f = Fixture::new();
    let repo = f.repo("team/tool");
    f.tool(
        "git",
        r#"printf '%s\n' "$@" >> "$HOME/git-calls"
PATH=${PATH#*:} exec git "$@""#,
    );
    f.config(r#"{"root":"~/code","profiles":{"p":{"user.name":"One"}},"forges":{"github":{"type":"github","host":"github.com","dir":"comGithub","profile":"p"}}}"#);
    f.cli(&["profile", "apply", "--yes"]);
    let verbatim = format!(r"\\?\{}", repo.display());
    let mut seen = String::new();
    for args in [
        &["worktree", "add", "topic"][..],
        &["worktree", "topic"],
        &["profile", "show"],
        &["profile", "set", "p"],
        &["open", "--print"],
        &["list", "--worktrees"],
        &["clone", "team/new"],
        &["exec", "--", "git", "rev-parse", "--show-toplevel"],
        &["grep", "text"],
    ] {
        let out = text(f.forgemap().current_dir(&repo).args(args), 0);
        seen.push_str(&(out.0 + &out.1));
    }
    let found = f.cli(&["path", "--cloned", &verbatim]);
    assert_eq!(found, line(&repo));
    seen.push_str(&fs::read_to_string(f.home.join("git-calls")).unwrap());
    seen.push_str(&fs::read_to_string(f.home.join(".gitconfig")).unwrap());
    let rules = f.home.join(".config/forgemap/git/current/rules.inc");
    seen.push_str(&fs::read_to_string(rules).unwrap());
    seen.push_str(&f.calls());
    assert!(seen.contains("worktree"));
    assert!(!seen.contains(r"\\?\") && !seen.contains("//?/"), "{seen}");
}

#[test]
fn programs_come_only_from_absolute_path_entries() {
    let f = Fixture::new();
    let repo = f.repo("team/tool");
    // In the current directory, in a relative entry, and as a script in a searched folder.
    let wrong = shim::printer("wrong");
    fs::create_dir(repo.join("bin")).unwrap();
    for name in ["git.exe", "gh.exe", "helper.exe"] {
        fs::write(repo.join(name), &wrong).unwrap();
        fs::write(repo.join("bin").join(name), &wrong).unwrap();
    }
    let scripts = f.dir.path().join("scripts");
    fs::create_dir(&scripts).unwrap();
    fs::write(scripts.join("git.cmd"), "@echo wrong\r\n").unwrap();
    fs::write(scripts.join("helper.cmd"), "@echo right\r\n").unwrap();
    let mut path = vec!["bin".into(), ".".into(), "".into(), scripts];
    path.extend(f.path());
    let search = env::join_paths(&path).unwrap();
    let run = |args: &[&str]| {
        let mut command = f.forgemap();
        command.current_dir(&repo).env("PATH", &search);
        text(command.args(args), 0).0
    };
    assert!(!run(&["status", "--no-cache"]).contains("wrong"));
    assert_eq!(run(&["worktree", "main"]), line(&repo));
    assert!(run(&["exec", "--", "helper"]).ends_with("\nright\r\n"));
    // A script must not find programs in the checkout either. `exec` keeps the PATH of the
    // user, so only the current directory counts here.
    let nested = f.dir.path().join("tools/nested.cmd");
    fs::write(nested, "@helper\r\n").unwrap();
    path.drain(..3);
    let mut command = f.forgemap();
    command
        .current_dir(&repo)
        .env("PATH", env::join_paths(&path).unwrap())
        .args(["exec", "--", "nested"]);
    let (out, _) = text(&mut command, 0);
    assert!(out.ends_with("\nright\r\n"), "{out}");
}

#[test]
fn validate_needs_programs_and_not_scripts() {
    let f = Fixture::new();
    let only = f.dir.path().join("only");
    fs::create_dir(&only).unwrap();
    fs::create_dir(f.home.join("code")).unwrap();
    for name in ["git.exe", "gh.cmd"] {
        fs::write(only.join(name), shim::printer("git version 2.50.0")).unwrap();
    }
    let mut validate = f.forgemap();
    validate.env("PATH", &only).arg("validate");
    let (found, _) = text(&mut validate, 1);
    assert_eq!(found.matches("install from").count(), 1, "{found}");
    fs::rename(only.join("gh.cmd"), only.join("gh.exe")).unwrap();
    let (found, _) = text(&mut validate, 0);
    assert!(!found.contains("install from"), "{found}");
}

fn set_readonly(path: &Path) {
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(path, permissions).unwrap();
}

#[test]
fn deletion_removes_read_only_files_and_keeps_link_targets() {
    let f = Fixture::new();
    let repo = f.repo("team/tool");
    let kept = f.dir.path().join("kept");
    fs::create_dir(&kept).unwrap();
    fs::write(kept.join("file"), "keep").unwrap();
    set_readonly(&kept.join("file"));
    set_readonly(&repo.join("file"));
    set_readonly(&repo.join(".git/HEAD"));
    fs::write(repo.join(".git/info/exclude"), "junction\n").unwrap();
    shim::link_dir(&kept, &repo.join("junction"));
    // From inside the checkout, which Windows would otherwise keep.
    let mut delete = f.forgemap();
    delete.current_dir(&repo);
    text(delete.args(["delete", "team/tool", "--yes"]), 0);
    assert!(!repo.exists());
    assert_eq!(fs::read_to_string(kept.join("file")).unwrap(), "keep");
}

/// Git for Windows before 2.54 empties the target of a junction in a worktree. Later
/// versions leave the junction behind. Both report success.
#[test]
fn removing_a_worktree_deletes_junctions_and_not_their_targets() {
    let external = ["--include-worktrees", "--yes"];
    for (command, args) in [
        ("worktree", &["remove", "topic", "--yes"][..]),
        ("delete", &["team/tool", external[0], external[1]]),
        ("cleanup", &["--days", "0", external[0], external[1]]),
    ] {
        let f = Fixture::new();
        let repo = f.repo("team/tool");
        let kept = f.dir.path().join("kept");
        fs::create_dir_all(kept.join("deep")).unwrap();
        fs::write(kept.join("file"), "keep").unwrap();
        fs::write(kept.join("deep/file"), "keep").unwrap();
        fs::write(repo.join(".git/info/exclude"), "node_modules\n").unwrap();
        let tree = f.dir.path().join("external");
        let path = tree.to_str().unwrap();
        f.git(&repo, &["worktree", "add", "-qb", "topic", path]);
        let nested = tree.join(r"packages\app\node_modules\@scope");
        fs::create_dir_all(&nested).unwrap();
        shim::link_dir(&kept, &tree.join("node_modules"));
        shim::link_dir(&kept, &nested.join("linked"));
        if command != "worktree" {
            // `worktree remove` refuses a worktree in another one.
            let inner = nested.join("inner");
            let inner = inner.to_str().unwrap();
            f.git(&repo, &["worktree", "add", "-qb", "inner", inner]);
        }

        // What Git itself refuses still stops everything.
        let run = || {
            let mut run = f.forgemap();
            run.current_dir(&repo).arg(command).args(args);
            run.output().unwrap()
        };
        let refused = || {
            let out = run();
            assert!(tree.join("file").is_file() && repo.is_dir(), "{out:?}");
            assert!(tree.join("node_modules/file").is_file(), "{out:?}");
        };
        f.git(&repo, &["worktree", "lock", path]);
        refused();
        f.git(&repo, &["worktree", "unlock", path]);
        fs::write(tree.join("file"), "changed").unwrap();
        refused();
        f.git(&tree, &["checkout", "-q", "file"]);

        let out = run();
        assert!(out.status.success(), "{out:?}");
        assert!(tree.symlink_metadata().is_err(), "{command}");
        for file in ["file", "deep/file"] {
            let text = fs::read_to_string(kept.join(file));
            assert_eq!(text.unwrap(), "keep", "{command}");
        }
        if command == "worktree" {
            let mut list = f.command("git");
            list.current_dir(&repo)
                .args(["worktree", "list", "--porcelain"]);
            let (list, _) = text(&mut list, 0);
            assert_eq!(list.matches("worktree ").count(), 1, "{list}");
        } else {
            assert!(!repo.exists(), "{command}");
        }
    }
}

/// forgemap deletes the files itself, so it looks for other repositories once more after
/// its last question to the forge.
#[test]
fn a_repository_that_appears_late_keeps_its_worktree() {
    for (command, args) in [
        ("worktree", ["remove", "topic", "--yes"]),
        ("delete", ["team/tool", "--include-worktrees", "--yes"]),
    ] {
        let f = Fixture::new();
        let repo = f.repo("team/tool");
        fs::write(repo.join(".git/info/exclude"), "vendor/\n").unwrap();
        let tree = f.dir.path().join("external");
        let path = tree.to_str().unwrap();
        f.git(&repo, &["worktree", "add", "-qb", "topic", path]);
        f.tool(
            "gh",
            r#"[ ! -e "$HOME/asked" ] || git init -q --bare "$HOME/../external/vendor/tool"
touch "$HOME/asked"
github_repo "${2#repos/}""#,
        );
        let mut run = f.forgemap();
        run.current_dir(&repo).arg(command).args(args);
        let (_, error) = text(&mut run, 1);
        assert!(error.contains("another repository or checkout"), "{error}");
        assert!(tree.join("vendor/tool/HEAD").is_file() && tree.join("file").is_file());
        assert!(repo.is_dir());
    }
}

#[test]
fn an_incomplete_deletion_says_how_to_finish_it() {
    let f = Fixture::new();
    let repo = f.repo("team/tool");
    fs::write(repo.join(".git/info/exclude"), "vendor/\n").unwrap();
    let tree = f.dir.path().join("external");
    let path = tree.to_str().unwrap();
    f.git(&repo, &["worktree", "add", "-qb", "topic", path]);
    for (command, args, folder) in [
        ("worktree", &["remove", "topic", "--yes"][..], &tree),
        ("delete", &["team/tool", "--yes"], &repo),
    ] {
        // Nobody may delete this file.
        let vendor = folder.join("vendor");
        fs::create_dir(&vendor).unwrap();
        fs::write(vendor.join("file"), "").unwrap();
        let locked = [(vendor.join("file"), "(DE)"), (vendor, "(DC)")];
        for (path, right) in &locked {
            let deny = format!("*S-1-1-0:{right}");
            text(Command::new("icacls").arg(path).args(["/deny", &deny]), 0);
        }
        let mut run = f.forgemap();
        run.current_dir(f.dir.path()).arg(command).args(args);
        if command == "worktree" {
            run.current_dir(&repo);
        }
        let (_, error) = text(&mut run, 1);
        let message = format!(
            "Cannot delete all of {}. Delete the rest of the folder yourself",
            folder.display()
        );
        assert!(error.contains(&message), "{error}");
        for (path, _) in &locked {
            let allow = ["/remove:d", "*S-1-1-0"];
            text(Command::new("icacls").arg(path).args(allow), 0);
        }
        fs::remove_dir_all(folder).unwrap();
        if command == "worktree" {
            let prune = format!("run `git worktree prune` in {}", repo.display());
            assert!(error.contains(&prune), "{error}");
            f.git(&repo, &["worktree", "prune"]);
            assert!(!repo.join(".git/worktrees/external").exists());
        }
    }
}

#[test]
fn a_checkout_in_use_is_not_deleted_in_part() {
    let f = Fixture::new();
    let repo = f.repo("team/tool");
    let external = f.dir.path().join("external");
    let tree = external.to_str().unwrap();
    f.git(&repo, &["worktree", "add", "-qb", "topic", tree]);
    let open = fs::File::open(repo.join("file")).unwrap();
    let error = f.fails(&["delete", "team/tool", "--include-worktrees", "--yes"]);
    assert!(error.contains("Nothing was deleted"), "{error}");
    assert!(repo.join(".git/HEAD").is_file() && external.join("file").is_file());
    let parent = fs::read_dir(repo.parent().unwrap()).unwrap().count();
    assert_eq!(parent, 1);
    drop(open);
    f.cli(&["delete", "team/tool", "--include-worktrees", "--yes"]);
    assert!(!repo.exists() && !external.exists());
}

#[test]
fn move_works_from_inside_the_checkout() {
    let f = Fixture::new();
    let repo = f.repo("team/old");
    f.git(
        &repo,
        &["remote", "set-url", "origin", "git@github.com:team/New.git"],
    );
    let state = f.home.join(".claude.json");
    let new = repo.with_file_name("New");
    let slashed = |path: &Path| path.to_str().unwrap().replace('\\', "/");
    let lower = repo.to_str().unwrap().to_lowercase();
    let projects = serde_json::json!({"projects": {slashed(&repo): 1, format!(r"{lower}\sub"): 2}});
    fs::write(&state, projects.to_string()).unwrap();
    let codex = f.home.join(".codex");
    fs::create_dir(&codex).unwrap();
    let toml = format!("[projects.'{lower}']\ntrust_level = \"trusted\"\n");
    fs::write(codex.join("config.toml"), toml).unwrap();
    let mut command = f.forgemap();
    command.current_dir(&repo);
    text(command.args(["move", "--agents", "--no-remote-check"]), 0);
    assert!(new.join(".git").is_dir() && !repo.exists());
    let moved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(state).unwrap()).unwrap();
    let expected = serde_json::json!({slashed(&new): 1, format!(r"{}\sub", new.display()): 2});
    assert_eq!(moved["projects"], expected);
    let toml = fs::read_to_string(codex.join("config.toml")).unwrap();
    assert!(
        toml.starts_with(&format!("[projects.{:?}]\n", new.to_str().unwrap())),
        "{toml}"
    );

    // Only the case changes.
    f.git(
        &new,
        &["remote", "set-url", "origin", "git@github.com:team/NEW.git"],
    );
    f.cli(&["move", "team/New", "--no-remote-check"]);
    assert_eq!(f.cli(&["list"]), line(&repo.with_file_name("NEW")));
}

#[test]
fn open_starts_explorer_and_the_editor() {
    let f = Fixture::new();
    let repo = f.repo("team/a,b c");
    let opened = f.home.join("opened");
    let wait = || {
        for _ in 0..200 {
            if let Ok(text) = fs::read_to_string(&opened)
                && text.ends_with('\n')
            {
                fs::remove_file(&opened).unwrap();
                return text;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("nothing was opened");
    };
    f.tool(
        "explorer",
        r#"printf '%s|' "$@" > "$HOME/opened"; echo >> "$HOME/opened""#,
    );
    let mut open = f.forgemap();
    f.git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:team/tool.git",
        ],
    );
    text(open.current_dir(&repo).arg("open"), 0);
    assert_eq!(wait(), format!("{}|\n", repo.display()));
    f.cli(&["open", "--web", "team/tool"]);
    assert_eq!(wait(), "https://github.com/team/tool|\n");

    // Editors such as VS Code install a script. Its path has spaces and backslashes.
    let tools = f.dir.path().join("my tools");
    fs::create_dir(&tools).unwrap();
    // The program that the script starts also lies in the checkout, which is not trusted.
    let script = "@call fixture-helper %1 %2\r\n";
    let helper = "@echo %1 %~2> \"%USERPROFILE%\\opened\"\r\n";
    fs::write(tools.join("fixture-helper.cmd"), helper).unwrap();
    let planted = "@echo planted> \"%USERPROFILE%\\opened\"\r\n";
    fs::write(repo.join("fixture-helper.cmd"), planted).unwrap();
    fs::write(tools.join("fixture-edit.cmd"), script).unwrap();
    let quoted = format!("\"{}\" --wait", tools.join("fixture-edit").display());
    for editor in [quoted.as_str(), "fixture-edit --wait"] {
        let mut path = f.path();
        path.push(tools.clone());
        let mut command = f.forgemap();
        command
            .current_dir(&repo)
            .env("PATH", env::join_paths(path).unwrap())
            .env("EDITOR", editor);
        text(command.args(["open", "--editor"]), 0);
        assert_eq!(wait(), format!("--wait {}\r\n", repo.display()));
    }
}

#[test]
fn hooks_run_only_from_a_config_that_others_cannot_change() {
    let f = Fixture::new();
    f.tool("note", r#"echo ran >> "$HOME/noted""#);
    f.config(r#"{"root":"~/code","hooks":[{"host":"github.com","run":["note"]}]}"#);
    let noted = f.home.join("noted");
    f.cli(&["clone", "team/one"]);
    assert!(noted.exists());
    fs::remove_file(&noted).unwrap();
    let file = f.config_file();
    for (i, shared) in [file.as_path(), file.parent().unwrap()].iter().enumerate() {
        share(shared, true);
        let mut clone = f.forgemap();
        let (_, error) = text(clone.args(["clone", &format!("team/shared{i}")]), 0);
        assert!(error.contains("Other users can write"), "{error}");
        assert!(error.contains("icacls"), "{error}");
        assert!(!noted.exists());
        share(shared, false);
    }
    f.cli(&["clone", "team/two"]);
    assert!(noted.exists());
}

#[test]
fn profiles_are_not_written_where_others_can_change_them() {
    let f = Fixture::new();
    let config = |name: &str| {
        f.config(&format!(
            r#"{{"root":"~/code","profiles":{{"{name}":{{"user.name":"{name}"}}}},"forges":{{"github":{{"type":"github","host":"github.com","dir":"comGithub","profile":"{name}"}}}}}}"#
        ));
    };
    config("One");
    let repo = f.repo("team/tool");
    let base = f.config_file().parent().unwrap().to_owned();
    share(&base, true);
    let error = f.fails(&["profile", "apply", "--yes"]);
    assert!(error.contains("is writable by other users"), "{error}");
    assert!(!base.join("git").exists() && !f.home.join(".gitconfig").exists());
    share(&base, false);
    let name = || {
        text(
            f.command("git")
                .current_dir(&repo)
                .args(["config", "user.name"]),
            0,
        )
        .0
    };
    for profile in ["One", "Two"] {
        config(profile);
        f.cli(&["profile", "apply", "--yes"]);
        assert_eq!(name(), format!("{profile}\n"));
        let files = fs::read_dir(base.join("git/current/profiles")).unwrap();
        assert_eq!(files.count(), 1);
        assert!(!text(f.forgemap().arg("list"), 0).1.contains("stale"));
    }
    share(&base.join("git"), true);
    config("Three");
    let error = f.fails(&["profile", "apply", "--yes"]);
    assert!(error.contains("is writable by other users"), "{error}");
    assert_eq!(name(), "Two\n");
}

/// The path of a folder through the share of its drive.
fn through_share(path: &Path) -> String {
    let path = native(path.to_owned());
    let path = path.to_str().unwrap();
    let share = format!(r"\\localhost\{}$\{}", &path[..1], &path[3..]);
    assert!(Path::new(&share).is_dir(), "{share}");
    share
}

/// A junction cannot lead to a network path, and Git ignores an include that is missing.
#[test]
fn profiles_stay_as_they_are_if_a_junction_does_not_work() {
    let f = Fixture::new();
    let repo = f.repo("team/tool");
    let config = |name: &str| {
        f.config(&format!(
            r#"{{"root":"~/code","profiles":{{"work":{{"user.name":"{name}"}}}},"forges":{{"github":{{"type":"github","host":"github.com","dir":"comGithub","profile":"work"}}}}}}"#
        ));
    };
    let remote = || {
        let mut apply = f.forgemap();
        apply.env("XDG_CONFIG_HOME", through_share(&f.home.join(".config")));
        let (_, error) = text(apply.args(["profile", "apply", "--yes"]), 1);
        assert!(
            error.contains("The active profiles did not change"),
            "{error}"
        );
    };
    let git = f.config_file().with_file_name("git");
    config("One");
    remote();
    assert!(git.join("current").symlink_metadata().is_err());
    assert!(!f.home.join(".gitconfig").exists());

    f.cli(&["profile", "apply", "--yes"]);
    let active = fs::read_link(git.join("current")).unwrap();
    let include = fs::read(f.home.join(".gitconfig")).unwrap();
    config("Two");
    remote();
    assert_eq!(fs::read_link(git.join("current")).unwrap(), active);
    assert_eq!(fs::read(f.home.join(".gitconfig")).unwrap(), include);
    let mut name = f.command("git");
    name.current_dir(&repo).args(["config", "user.name"]);
    assert_eq!(text(&mut name, 0).0, "One\n");
}

#[test]
fn parallel_clones_warn_once_if_ssh_has_no_timeout() {
    let f = Fixture::new();
    f.tool(
        "gh",
        r#"case "$1" in config) echo "$PROTOCOL"; exit ;; esac
git init -q "$4" && git -C "$4" remote add origin "git@github.com:team/${4##*[/\\]}.git""#,
    );
    let temp = f.dir.path().join("temp");
    fs::create_dir(&temp).unwrap();
    let mut number = 0;
    let mut warnings = |protocol: &str, setting: &str, env: &[(&str, &str)]| {
        number += 1;
        f.config(&format!(r#"{{"root":"~/code"{setting}}}"#));
        let mut clone = f.forgemap();
        clone.env("TEMP", &temp).env("TMP", &temp);
        clone.env("PROTOCOL", protocol).envs(env.iter().copied());
        let slugs = ["a", "b"].map(|name| format!("team/{name}{number}"));
        let (_, error) = text(clone.args(["--color=always", "clone"]).args(slugs), 0);
        let warning = "⚠ Warning:\x1b[0m parallel SSH clones have no connect timeout";
        error.matches(warning).count()
    };
    let ssh = r#","protocol":"ssh""#;
    let https = r#","protocol":"https""#;
    assert_eq!(warnings("ssh", ssh, &[]), 0);
    share(&temp, true);
    assert_eq!(warnings("https", ssh, &[]), 1);
    assert_eq!(warnings("ssh", "", &[]), 1);
    assert_eq!(warnings("https", "", &[]), 0);
    assert_eq!(warnings("ssh", https, &[]), 0);
    for name in ["GIT_SSH_COMMAND", "GIT_SSH"] {
        assert_eq!(warnings("ssh", ssh, &[(name, "ssh")]), 0, "{name}");
    }
    // A repository in the temporary folder has no influence.
    let other = temp.join("forgemap-no-repository");
    f.git(&temp, &["init", "-q", "--bare", "forgemap-no-repository"]);
    f.git(&other, &["config", "core.sshCommand", "ssh -4"]);
    assert_eq!(warnings("https", ssh, &[]), 1);
    // Git can replace the address.
    let git_config = f.home.join(".gitconfig");
    for (text, protocol, expected) in [
        (
            "[url \"git@github.com:\"]\ninsteadOf = https://github.com/\n",
            https,
            1,
        ),
        (
            "[url \"https://github.com/\"]\ninsteadOf = git@github.com:\n",
            ssh,
            0,
        ),
        ("[core]\nsshCommand = ssh -4\n", ssh, 0),
        ("[includeIf \"gitdir/i:~/code/\"]\npath = own\n", ssh, 0),
    ] {
        fs::write(f.home.join("own"), "[core]\nsshCommand = ssh -4\n").unwrap();
        fs::write(&git_config, text).unwrap();
        assert_eq!(warnings("https", protocol, &[]), expected, "{text}");
    }
}

#[test]
fn parallel_gitea_clones_warn_only_if_they_use_ssh() {
    let f = Fixture::new();
    f.tool(
        "gt",
        r#"case "$*" in
--version) printf 'gt version 2.1.0\nbuilt with go1.27.4\n' ;;
*"config get git_protocol"*) echo "{\"git_protocol\":\"$PROTOCOL\"}" ;;
*"repo view"*) echo "{\"full_name\":\"$6\",\"clone_url\":\"https://git.example/$6.git\",\"ssh_url\":\"ssh://git@git.example:2222/$6.git\",\"empty\":false}" ;;
*"repo clone"*) git init -q "$6" && git -C "$6" remote add origin "https://git.example/team/${6##*[/\\]}.git" ;;
*) exit 9 ;;
esac"#,
    );
    let temp = f.dir.path().join("temp");
    fs::create_dir(&temp).unwrap();
    share(&temp, true);
    let mut number = 0;
    let mut warnings = |protocol: &str, setting: &str| {
        number += 1;
        f.config(&format!(
            r#"{{"root":"~/code"{setting},"defaultForge":"tea","forges":{{"tea":{{"type":"gitea","host":"git.example","dir":"tea","aliases":["work"]}}}}}}"#
        ));
        let mut clone = f.forgemap();
        clone.env("TEMP", &temp).env("TMP", &temp);
        clone.env("PROTOCOL", protocol);
        let slugs = ["a", "b"].map(|name| format!("team/{name}{number}"));
        let (_, error) = text(clone.arg("clone").args(slugs), 0);
        error.matches("SSH clones have no connect timeout").count()
    };
    assert_eq!(warnings("ssh", ""), 1);
    assert_eq!(warnings("https", ""), 0);
    assert_eq!(warnings("https", r#","protocol":"ssh""#), 1);
    assert_eq!(warnings("ssh", r#","protocol":"https""#), 0);
    let replace = "[url \"git@work:\"]\ninsteadOf = https://git.example/\n";
    fs::write(f.home.join(".gitconfig"), replace).unwrap();
    assert_eq!(warnings("https", ""), 1);
}

#[test]
fn profiles_that_would_share_a_file_are_refused() {
    let f = Fixture::new();
    for (profiles, message) in [
        (
            r#""Work":{"user.name":"a"},"work":{"user.name":"b"}"#,
            "differ only in case",
        ),
        (r#""nul":{"user.name":"a"}"#, "Invalid profile name nul"),
        (r#""Con.x":{"user.name":"a"}"#, "Invalid profile name Con.x"),
    ] {
        f.config(&format!(r#"{{"root":"~/code","profiles":{{{profiles}}}}}"#));
        let error = f.fails(&["profile", "apply", "--yes"]);
        assert!(error.contains(message), "{error}");
        assert!(!f.config_file().with_file_name("git").exists());
        assert!(!f.home.join(".gitconfig").exists());
    }
}

/// Git compares the folder of a checkout without regard to case here.
#[test]
fn profile_show_agrees_with_git_about_the_case_of_a_namespace() {
    let f = Fixture::new();
    f.config(
        r#"{"root":"~/code","profiles":{"One":{"user.name":"One"},"Two":{"user.name":"Two"}},"forges":{"github":{"type":"github","host":"github.com","dir":"ComGithub","profile":"One","namespaces":{"Team":{"profile":"Two"}}}}}"#,
    );
    let repo = f.repo("team/tool");
    f.cli(&["profile", "apply", "--yes"]);
    let mut name = f.command("git");
    name.current_dir(&repo).args(["config", "user.name"]);
    assert_eq!(text(&mut name, 0).0, "Two\n");
    let show = text(f.forgemap().current_dir(&repo).args(["profile", "show"]), 0);
    assert!(show.0.starts_with("Profile Two\n"), "{show:?}");
    assert!(!show.0.contains("Profile One"), "{show:?}");

    // An exception follows the active files too.
    let mut set = f.forgemap();
    text(
        set.current_dir(&repo)
            .args(["profile", "set", "One", "team/tool"]),
        0,
    );
    assert_eq!(text(&mut name, 0).0, "One\n");
    let config = fs::read_to_string(f.config_file()).unwrap();
    f.config(&config.replace(r#""user.name":"One""#, r#""user.name":"Changed""#));
    f.cli(&["profile", "apply", "--yes"]);
    assert_eq!(text(&mut name, 0).0, "Changed\n");
}

/// The server accepts the connection and never says anything.
#[test]
fn a_silent_ssh_server_does_not_hang_parallel_clones() {
    let f = Fixture::new();
    f.config(
        r#"{"root":"~/code","defaultForge":"plain","forges":{"plain":{"type":"git","host":"git.example","dir":"plain"}}}"#,
    );
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    f.tool(
        "ssh",
        &format!(
            r#"exec /usr/bin/ssh -F /dev/null -oHostName=127.0.0.1 -p {port} "$@" 2>> "$HOME/ssh-errors""#
        ),
    );
    // The shell of Git starts the script itself, and only with this line.
    let ssh = f.dir.path().join("tools/ssh");
    let script = fs::read_to_string(&ssh).unwrap();
    fs::write(&ssh, format!("#!/bin/sh\n{script}")).unwrap();
    // `cmd/git.exe` would put its own ssh in front.
    let core = text(f.command("git").arg("--exec-path"), 0).0;
    let system = Path::new(core.trim()).ancestors().nth(2).unwrap();
    let mut path = vec![f.dir.path().join("tools"), native(system.join("bin"))];
    path.push(native(system.parent().unwrap().join("usr/bin")));
    let start = std::time::Instant::now();
    let mut clone = f.forgemap();
    clone
        .env("PATH", env::join_paths(path).unwrap())
        .env("HOME", &f.home)
        .env("MSYSTEM", system.file_name().unwrap().to_ascii_uppercase())
        .args(["clone", "team/a", "team/b"]);
    let mut child = clone.spawn().unwrap();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed().as_secs() > 60 {
            // Ends the ssh processes as well.
            drop(server);
            let _ = child.kill();
            panic!("The clones still wait");
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    assert_eq!(child.wait().unwrap().code(), Some(1));
    let errors = fs::read_to_string(f.home.join("ssh-errors")).unwrap();
    let timeouts = errors.matches("timed out during banner exchange").count();
    assert_eq!(timeouts, 2, "{errors}");
}

/// Write a config that is found by walking up from `dir`.
fn project_config(dir: &Path, root: &str) -> PathBuf {
    let root = serde_json::to_string(root).unwrap();
    let text = format!(
        r#"{{"root":{root},"forges":{{"github":{{"type":"github","host":"github.com","dir":"hub"}}}}}}"#
    );
    let file = dir.join("forgemap.config.json");
    fs::write(&file, text).unwrap();
    file
}

/// Run a PowerShell command. It gets `value` as `$env:VALUE`.
fn powershell(script: &str, value: &str) -> String {
    let mut shell = Command::new("powershell");
    shell.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    let out = text(shell.env("VALUE", value), 0).0;
    out.trim_end().to_owned()
}

/// Moves the Documents folder of the user, as OneDrive does, and moves it back at the end.
struct MovedDocuments(String);

impl MovedDocuments {
    const KEY: &str =
        r"HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders";

    fn new(target: &Path) -> Self {
        let read = format!(
            "(Get-Item '{}').GetValue('Personal', '', 'DoNotExpandEnvironmentNames')",
            Self::KEY
        );
        let moved = Self(powershell(&read, ""));
        assert!(!moved.0.is_empty());
        Self::set(target.to_str().unwrap());
        // The place from which PowerShell loads its profiles.
        let found = powershell(
            "[Environment]::GetFolderPath('MyDocuments', 'DoNotVerify')",
            "",
        );
        assert_eq!(Path::new(&found), target);
        moved
    }

    fn set(value: &str) {
        let key = Self::KEY;
        powershell(
            &format!("Set-ItemProperty '{key}' Personal $env:VALUE -Type ExpandString"),
            value,
        );
    }
}

impl Drop for MovedDocuments {
    fn drop(&mut self) {
        Self::set(&self.0);
    }
}

/// PowerShell runs the profile scripts in these folders.
#[test]
fn project_configs_keep_checkouts_out_of_powershell_folders() {
    let f = Fixture::new();
    let project = native(f.home.join("work"));
    let documents = native(f.home.join("Documents"));
    let elsewhere = native(f.dir.path().join("elsewhere/Documents"));
    for dir in [&project, &documents, &elsewhere] {
        fs::create_dir_all(dir).unwrap();
    }
    shim::link_dir(&documents, &project.join("link"));
    let clone = |dir: &Path, code: i32| {
        let mut clone = f.forgemap();
        text(clone.current_dir(dir).args(["clone", "team/api"]), code)
    };
    let refused = |dir: &Path, root: &str| {
        project_config(dir, root);
        let (_, error) = clone(dir, 1);
        assert!(error.contains("the PowerShell folders"), "{root}: {error}");
    };
    let share = through_share(&documents);
    for name in [
        "PowerShell",
        "WindowsPowerShell",
        "powershell",
        "PowerShell/Modules",
    ] {
        for root in ["~/Documents", "../documents", "link", "new/../link", &share] {
            refused(&project, &format!("{root}/{name}"));
        }
        // A config in Documents does not cover these folders.
        refused(&documents, &format!("./{name}"));
        fs::remove_file(documents.join("forgemap.config.json")).unwrap();
    }
    // A linked folder is protected at both places.
    let dotfiles = f.home.join("dotfiles");
    fs::create_dir(&dotfiles).unwrap();
    shim::link_dir(&dotfiles, &documents.join("PowerShell"));
    refused(&project, "~/Documents/PowerShell");
    refused(&project, "~/dotfiles");
    // A hidden folder with its own config stays usable as the target.
    shim::unlink_dir(&documents.join("PowerShell"));
    let hidden = native(f.home.join(".src"));
    let inner = hidden.join("shell");
    fs::create_dir_all(&inner).unwrap();
    for (target, place) in [(&hidden, "whole"), (&inner, "part")] {
        shim::link_dir(target, &documents.join("PowerShell"));
        project_config(&hidden, &format!("./{place}"));
        clone(&hidden, 0);
        assert!(hidden.join(place).join("hub/team/api/.git").is_dir());
        refused(&project, "~/Documents/PowerShell");
        shim::unlink_dir(&documents.join("PowerShell"));
    }
    // A link protects its target before that exists.
    shim::link_dir(&dotfiles, &documents.join("PowerShell"));
    fs::remove_dir(&dotfiles).unwrap();
    refused(&project, "~/dotfiles");
    assert!(!dotfiles.exists());
    shim::unlink_dir(&documents.join("PowerShell"));
    // So is the place of a missing Documents folder.
    fs::remove_dir(&documents).unwrap();
    let text_of =
        r#"{"root":"~/..","forges":{"github":{"type":"github","host":"github.com","dir":"."}}}"#;
    fs::write(project.join("forgemap.config.json"), text_of).unwrap();
    let mut whole = f.forgemap();
    whole
        .current_dir(&project)
        .args(["clone", "home/Documents"]);
    let (_, error) = text(&mut whole, 1);
    assert!(error.contains("the PowerShell folders"), "{error}");
    fs::create_dir(&documents).unwrap();

    // This changes a setting of the user, so it runs only on a machine that GitHub discards.
    if env::var_os("GITHUB_ACTIONS").is_some()
        && env::var_os("RUNNER_ENVIRONMENT").is_some_and(|kind| kind == "github-hosted")
    {
        let _moved = MovedDocuments::new(&elsewhere);
        let share = through_share(&elsewhere);
        for name in ["PowerShell", "WindowsPowerShell"] {
            refused(&project, &format!("{}/{name}", elsewhere.display()));
            refused(&project, &format!("{share}/{name}"));
            refused(&elsewhere, &format!("./{name}"));
            fs::remove_file(elsewhere.join("forgemap.config.json")).unwrap();
            // Other programs can still use the default place.
            refused(&project, &format!("~/Documents/{name}"));
        }
        project_config(&project, &format!("{}/code", elsewhere.display()));
        clone(&project, 0);
        assert!(elsewhere.join("code/hub/team/api/.git").is_dir());
    }
    assert!(!documents.join("PowerShell").exists());

    // The rest of Documents stays usable, and a config of the user can use every folder.
    for (dir, root, place) in [
        (&project, "~/Documents/code", "code"),
        (&project, "~/Documents/PowerShell-tools", "PowerShell-tools"),
        (&documents, "./repos", "repos"),
    ] {
        project_config(dir, root);
        clone(dir, 0);
        assert!(documents.join(place).join("hub/team/api/.git").is_dir());
    }
    for name in ["PowerShell", "WindowsPowerShell"] {
        let file = project_config(&project, &format!("~/Documents/{name}"));
        let mut own = f.forgemap();
        own.args(["clone", "team/api", "--config"]).arg(file);
        text(&mut own, 0);
        assert!(documents.join(name).join("hub/team/api/.git").is_dir());
    }
}

/// Programs also read settings from AppData and from the profile of the user.
#[test]
fn project_configs_keep_checkouts_out_of_settings_folders() {
    let f = Fixture::new();
    let project = native(f.home.join("work"));
    let moved = native(f.dir.path().join("moved"));
    let deep = f.dir.path().join("a/b/c");
    for dir in [&project, &moved, &deep, &f.home.join("AppData/Roaming")] {
        fs::create_dir_all(dir).unwrap();
    }
    shim::link_dir(&f.home.join("AppData"), &project.join("settings"));
    shim::link_dir(&deep, &project.join("deep"));
    let write = project_config;
    let clone = |dir: &Path, code: i32| {
        let mut clone = f.forgemap();
        clone.current_dir(dir).env("APPDATA", &moved);
        text(clone.args(["clone", "team/api"]), code)
    };
    let home = native(f.home.clone());
    let home = home.to_str().unwrap();
    let share = through_share(&f.home);
    for root in [
        "~/AppData/Local/tool",
        r"~\appdata\Roaming",
        "../AppData",
        "settings/Roaming",
        // Windows removes `..` before it follows the link.
        "deep/../../.tool",
        moved.to_str().unwrap(),
        &format!(r"{share}\.tool"),
        &format!(r"{share}\AppData\Roaming"),
    ] {
        write(&project, root);
        let (_, error) = clone(&project, 1);
        assert!(
            error.contains("cannot use hidden folders"),
            "{root}: {error}"
        );
    }
    // Git can have another home directory than other programs.
    let other = f.dir.path().join("other");
    fs::create_dir(&other).unwrap();
    for root in [".tool", "AppData/Local"] {
        write(&project, &format!("{home}/{root}"));
        let mut clone = f.forgemap();
        clone.current_dir(&project).env("HOME", &other);
        let (_, error) = text(clone.args(["clone", "team/api"]), 1);
        assert!(
            error.contains("cannot use hidden folders"),
            "{root}: {error}"
        );
    }
    assert_eq!(f.calls(), "");

    // A config in a temporary folder can use that folder, also with another case.
    let temp = native(f.home.join("AppData/Local/Temp/job"));
    fs::create_dir_all(&temp).unwrap();
    for root in ["./repos", "~/appdata/local/TEMP/JOB/more"] {
        write(&temp, root);
        let path = clone(&temp, 0).0;
        assert!(Path::new(path.trim_end()).join(".git").is_dir(), "{path}");
        let path = forgemap::platform::canonicalize(Path::new(path.trim_end())).unwrap();
        assert!(path.starts_with(&temp), "{path:?}");
    }
    write(&temp, "../beside");
    clone(&temp, 1);
    // The configs of the user can use every folder.
    let file = write(&project, "~/AppData/Local/code");
    let mut own = f.forgemap();
    own.args(["clone", "team/api", "--config"]).arg(file);
    text(&mut own, 0);
    assert!(f.home.join("AppData/Local/code/hub/team/api/.git").is_dir());
}

#[test]
fn exec_does_not_wait_for_a_background_process() {
    let f = Fixture::new();
    f.repo("team/tool");
    let start = std::time::Instant::now();
    let script = "echo first & start /b ping -n 30 127.0.0.1 & echo last";
    let out = f.cli(&["exec", "--", "cmd", "/c", script]);
    assert!(out.contains("first") && out.contains("last"), "{out}");
    assert!(start.elapsed().as_secs() < 20);
}

#[test]
fn pwsh_enters_a_checkout_with_any_name() {
    check_checkout_names("pwsh");
}

#[test]
fn powershell_enters_a_checkout_with_any_name() {
    check_checkout_names("powershell");
}

fn check_checkout_names(shell: &str) {
    let f = Fixture::new();
    let repo = f.repo("team/Größe-データ");
    let mut path = f.path();
    let binary = Path::new(env!("CARGO_BIN_EXE_forgemap"));
    path.insert(0, binary.parent().unwrap().into());
    for (options, cd) in [
        (["--name", "fm"].as_slice(), "fm cd"),
        (&["--aliases"], "fcd"),
    ] {
        let wrapper = f.cli(&[&["shell-init", "powershell"], options].concat());
        let script = f.dir.path().join("check.ps1");
        // The code page of an English or German console.
        let check = format!(
            "\n[Console]::OutputEncoding = [Text.Encoding]::GetEncoding(850)\n\
            $found = (TabExpansion2 '{cd} team/Gr' {}).CompletionMatches[0].ListItemText\n\
            {cd} $found.Substring(5)\n\
            [IO.File]::WriteAllText(\"$env:USERPROFILE\\entered\", (Get-Location).Path)\n",
            cd.len() + " team/Gr".len()
        );
        // Without its cache, Windows PowerShell analyzes every installed module to find
        // the commands of these two. That takes 20 seconds and more.
        let modules =
            "Import-Module Microsoft.PowerShell.Management, Microsoft.PowerShell.Utility\n";
        fs::write(&script, [modules, &wrapper, &check].concat()).unwrap();
        let mut command = f.command(shell);
        command.env("PATH", env::join_paths(&path).unwrap()).args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ]);
        let out = command.arg(&script).output().unwrap();
        let entered = fs::read_to_string(f.home.join("entered"));
        assert_eq!(
            entered.unwrap(),
            repo.to_str().unwrap(),
            "{shell} {cd}: {out:?}"
        );
        fs::remove_file(f.home.join("entered")).unwrap();
    }
}
