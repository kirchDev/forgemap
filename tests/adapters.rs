use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn tool(dir: &Path, name: &str, body: &str) {
    let p = dir.join(name);
    fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn multi_clone_uses_each_adapter_and_keeps_gitlab_host_local() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("forgemap.config.json");
    fs::write(&config,r#"{"root":"repos","protocol":"https","forges":{"gh":{"type":"github","host":"github.com","dir":"github"},"lab":{"type":"gitlab","host":"lab.test:8443","dir":"lab","protocol":"ssh"},"other":{"type":"git","host":"git.test","dir":"git"}}}"#).unwrap();
    for bin in ["gh", "glab", "git"] {
        tool(
            dir.path(),
            bin,
            r#"printf '%s|%s|%s\n' "${0##*/}" "$GITLAB_HOST" "$*" >> "$HOME/calls""#,
        );
    }
    let cmd = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_forgemap"));
        cmd.env_clear()
            .envs(std::env::vars_os().filter(|(k, _)| k == "LLVM_PROFILE_FILE"))
            .env("PATH", dir.path())
            .env("HOME", dir.path())
            .env("FORGEMAP_CONFIG", &config)
            .current_dir(dir.path());
        cmd
    };
    let out = cmd()
        .args(["clone", "gh:org/a", "lab:group/sub/b", "other:org/c"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
    let mut lines = calls.lines().collect::<Vec<_>>();
    lines.sort_unstable();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].starts_with("gh||repo clone https://github.com/org/a.git "));
    assert!(lines[2].starts_with("glab|lab.test:8443|repo clone git@lab.test:group/sub/b.git "));
    assert!(lines[1].starts_with("git||clone https://git.test/org/c.git "));
    fs::remove_file(dir.path().join("glab")).unwrap();
    assert_eq!(
        cmd()
            .args(["clone", "lab:group/sub/missing"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(1)
    );
    assert_eq!(fs::read_to_string(dir.path().join("calls")).unwrap(), calls);
}

#[test]
fn sync_skips_a_dirty_checkout_when_pulling() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("comGithub/org/one");
    fs::create_dir_all(repo.join(".git")).unwrap();
    tool(
        dir.path(),
        "git",
        r#"if [ "$*" = "rev-parse --show-toplevel" ]; then pwd -P; exit; fi
echo "$*" >> "$HOME/calls"
[ "$1" != status ] || echo ' M changed'"#,
    );
    let output = Command::new(env!("CARGO_BIN_EXE_forgemap"))
        .current_dir(dir.path())
        .env_clear()
        .envs(std::env::vars_os().filter(|(k, _)| k == "LLVM_PROFILE_FILE"))
        .env("PATH", dir.path())
        .env("HOME", dir.path())
        .args(["sync", "--pull", "--sequential"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        fs::read_to_string(dir.path().join("calls")).unwrap(),
        "status --porcelain --no-renames --untracked-files=normal\nconfig --local --no-includes --list -z\n"
    );
}
