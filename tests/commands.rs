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

// Exercise the Windows main-thread stack budget on Unix too. A large
// clap derive frame can overflow before even the first argument is read.
#[cfg(unix)]
#[test]
fn nested_help_fits_a_one_mib_stack() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new("sh")
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", dir.path())
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("FORGEMAP_NO_UPDATE_CHECK", "1")
        .args([
            "-c",
            r#"ulimit -c 0 && ulimit -s 1024 && exec "$0" config migrate --help"#,
        ])
        .arg(env!("CARGO_BIN_EXE_forgemap"))
        .output()
        .unwrap();
    assert!(out.status.success(), "stack-limited CLI returned {out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("--apply"));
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
fn path_accepts_a_leading_slash_in_a_repository_lookup() {
    let dir = shim::tempdir();
    let repo = native(dir.path().join("comGithub/team/infra"));
    fs::create_dir_all(repo.join(".git")).unwrap();

    let out = cli(dir.path(), &["path", "/infra"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim_end(),
        repo.to_str().unwrap()
    );
}

#[test]
fn cd_and_cloned_path_fall_back_to_a_slash_prefixed_lookup() {
    let dir = shim::tempdir();
    let repo = native(dir.path().join("comGithub/team/infra"));
    fs::create_dir_all(repo.join(".git")).unwrap();
    let lookup = "/infra";

    for args in [
        ["path", "--cloned", lookup],
        ["cd", "--format=json", lookup],
    ] {
        let out = cli(dir.path(), &args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        if args[0] == "cd" {
            let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(result["path"], repo.to_str().unwrap());
        } else {
            assert_eq!(
                String::from_utf8(out.stdout).unwrap().trim_end(),
                repo.to_str().unwrap()
            );
        }
    }
}

#[test]
fn named_lookups_trim_one_outer_slash_and_keep_the_lookup_rules() {
    let dir = shim::tempdir();
    fs::create_dir_all(dir.path().join("comGithub/team/infra/.git")).unwrap();
    fs::create_dir_all(dir.path().join("comGithub/infra-team/infra-tools/.git")).unwrap();
    let repo = native(dir.path().join("comGithub/team/infra"));
    let other = native(dir.path().join("comGithub/infra-team/infra-tools"));
    for (query, expected) in [
        ("infra/", &repo),
        ("/team/infra/", &repo),
        ("/github:team/infra/", &repo),
        ("/infra-t/", &other),
    ] {
        let out = cli(dir.path(), &["path", query]);
        assert!(
            out.status.success(),
            "{query}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8(out.stdout).unwrap().trim_end(),
            expected.to_str().unwrap(),
            "{query}"
        );
    }

    fs::create_dir_all(dir.path().join("comGithub/other/infra/.git")).unwrap();
    let out = cli(dir.path(), &["path", "/infra/"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Multiple matching repos"));
}

#[test]
fn malformed_repository_lookups_name_the_supported_forms() {
    let dir = shim::tempdir();
    fs::create_dir_all(dir.path().join("comGithub/team/infra/.git")).unwrap();
    for query in [
        "/",
        "//",
        "//infra",
        "infra//",
        "/./",
        "/../",
        "/team//infra/",
        "/github:team/sub/infra/",
        "/https://github.com/team/infra",
        "/git@github.com:team/infra",
    ] {
        let out = cli(dir.path(), &["path", query]);
        assert_eq!(out.status.code(), Some(1), "{query}");
        assert!(out.stdout.is_empty(), "{query}");
        let error = String::from_utf8_lossy(&out.stderr);
        for form in ["`repo`", "`owner/repo`", "`forge:owner/repo`"] {
            assert!(error.contains(form), "{query}: {error}");
        }
    }
}

#[test]
fn cloned_path_keeps_existing_absolute_paths_outside_the_layout_as_errors() {
    let dir = shim::tempdir();
    let outside = dir.path().join("infra");
    fs::create_dir(&outside).unwrap();
    fs::create_dir_all(dir.path().join("comGithub/team/infra/.git")).unwrap();

    let out = cli(dir.path(), &["path", "--cloned", outside.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Path is not a configured checkout"));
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
