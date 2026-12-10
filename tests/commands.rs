use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use forgemap::platform::native;

mod shim;

fn cli(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_forgemap"))
        .current_dir(dir)
        .env_clear()
        .envs(shim::environment())
        .env("HOME", dir)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn first_forge_creates_a_yaml_config_with_only_that_forge() {
    let dir = tempfile::tempdir().unwrap();
    let out = cli(
        dir.path(),
        &["forge", "add", "work", "--type", "gitlab", "--dir", "lab"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = cli(dir.path(), &["config", "show"]);
    let show: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(show["config"]["defaultForge"], "work");
    assert_eq!(show["config"]["forges"]["work"]["host"], "gitlab.com");
    assert_eq!(show["config"]["forges"].as_object().unwrap().len(), 1);
}

#[test]
fn piped_version_is_plain_even_when_color_is_forced() {
    let dir = tempfile::tempdir().unwrap();
    for flag in ["--version", "-V"] {
        let out = cli(dir.path(), &["--color=always", flag]);
        assert!(out.status.success());
        assert!(out.stderr.is_empty());
        assert_eq!(
            out.stdout,
            concat!("forgemap ", env!("FORGEMAP_VERSION"), "\n").as_bytes()
        );
    }
}

#[test]
fn help_and_invalid_arguments_have_distinct_exit_codes() {
    let dir = tempfile::tempdir().unwrap();
    let help = cli(dir.path(), &["help", "move"]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--agents"));
    for args in [vec!["nonsense"], vec!["cleanup", "--dryRun"]] {
        let out = cli(dir.path(), &args);
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn module_config_stops_without_execution_and_guides_migration() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("forgemap.config.mjs"),
        "throw Error('executed');",
    )
    .unwrap();
    let out = cli(dir.path(), &["list"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("config migrate"));
}

#[test]
fn clone_error_never_echoes_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let out = cli(
        dir.path(),
        &[
            "clone",
            "https://secret:private@elsewhere.test/group/repo?token=for-testing",
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stderr);
    for sensitive in ["secret", "private", "for-testing"] {
        assert!(!text.contains(sensitive));
    }
    let out = cli(
        dir.path(),
        &[
            "clone",
            "--format=json",
            "https://secret:private@elsewhere.test/group/repo?token=for-testing",
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    let failures: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(failures[0]["error"].is_string());
    let stdout = String::from_utf8(out.stdout).unwrap();
    for sensitive in ["secret", "private", "for-testing"] {
        assert!(!stdout.contains(sensitive));
    }
}

#[test]
fn json_and_yaml_describe_the_same_results() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("forgemap.config.json"), "{}").unwrap();
    for args in [
        vec!["path", "team/project"],
        vec!["list", "--worktrees"],
        vec!["status", "--no-cache"],
        vec!["config", "show"],
        vec!["info"],
        vec!["validate"],
        vec!["shell-init", "bash"],
        vec!["completion", "fish"],
        vec!["import", ".", "--no-write-config", "--no-remote-check"],
    ] {
        let formatted = |format| {
            let mut args = args.clone();
            args.extend(["--format", format]);
            cli(dir.path(), &args)
        };
        let json = formatted("json");
        let yaml = formatted("yaml");
        assert_eq!(json.status.code(), yaml.status.code(), "{args:?}");
        let expected: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
        let actual: serde_json::Value =
            serde_saphyr::from_str(std::str::from_utf8(&yaml.stdout).unwrap()).unwrap();
        assert_eq!(actual, expected, "{args:?}");
    }
}

#[test]
fn a_failed_lookup_names_the_searched_root_and_the_config() {
    let dir = shim::tempdir();
    let dir = dir.path();
    let lookups = [
        vec!["path", "absent"],
        vec!["path", "--cloned", "absent"],
        vec!["path", "--cloned", "team/absent"],
        vec!["cd", "absent", "--format", "json"],
        vec!["open", "absent"],
        vec!["pick", "absent"],
        vec!["pick", "--worktrees"],
    ];
    let check = |expected: &str| {
        for args in &lookups {
            let out = cli(dir, args);
            assert_eq!(out.status.code(), Some(1), "{args:?}");
            assert!(out.stdout.is_empty(), "{args:?}");
            assert_eq!(String::from_utf8_lossy(&out.stderr), expected, "{args:?}");
        }
    };
    let global = native(dir.join(".config/forgemap/forgemap.config.yaml"));
    check(&format!(
        "error: No matching repos in {}\nNo config file was found, so only the current directory was searched. To search the same root from anywhere, set `root` in {}\n",
        dir.display(),
        global.display()
    ));

    let root = dir.join("projects");
    fs::create_dir_all(global.parent().unwrap()).unwrap();
    fs::write(&global, "root: ~/projects\n").unwrap();
    check(&format!(
        "error: No matching repos in {} (config: {})\n",
        root.display(),
        global.display()
    ));

    fs::create_dir_all(root.join("comGithub/team/tool/.git")).unwrap();
    let found = cli(dir, &["path", "tool"]);
    assert!(found.status.success());
    let out = cli(dir, &["list", "absent"]);
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
}
