//! Programs that stand in for Git, the forge clients and package managers.
#![allow(dead_code, reason = "not every test file needs all of this")]

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use forgemap::platform::canonicalize;

pub fn github_tool(path: &Path, body: &str) {
    const REPLY: &str = r#"github_repo() { printf 'HTTP/2.0 200 OK\r\n\r\n{"full_name":"%s"}' "$1"; }
"#;
    tool(path, &format!("{REPLY}{body}"));
}

/// Write a shell script that can be started by its name.
#[cfg(unix)]
pub fn tool(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Write a shell script and the program that starts it. The script sees the paths that
/// forgemap sees, not those of the shell. It only asks for them if a shell starts it.
#[cfg(windows)]
pub fn tool(path: &Path, body: &str) {
    const PATHS: &str = r#"[ -z "$HOME" ] || HOME=${FIXTURE_HOME:-$(/usr/bin/cygpath -m "$HOME")}
pwd() { builtin pwd -W; }
PWD=${FIXTURE_PWD:-$(pwd)}
unset FIXTURE_HOME FIXTURE_PWD"#;
    fs::write(path, format!("{PATHS}\n{body}\n")).unwrap();
    fs::write(path.with_added_extension("exe"), launcher()).unwrap();
}

/// Keep temporary paths and coverage output when a fixture clears its environment.
/// Windows also needs the system root and executable suffixes.
pub fn environment() -> impl Iterator<Item = (OsString, OsString)> {
    const KEPT: [&str; 6] = [
        "LLVM_PROFILE_FILE",
        "TMPDIR",
        "SystemRoot",
        "TEMP",
        "TMP",
        "PATHEXT",
    ];
    let kept = if cfg!(windows) { &KEPT } else { &KEPT[..2] };
    std::env::vars_os().filter(move |(key, _)| kept.iter().any(|k| key.eq_ignore_ascii_case(k)))
}

/// A program which prints one line.
#[cfg(unix)]
pub fn printer(line: &str) -> Vec<u8> {
    format!("#!/bin/sh\necho '{line}'\n").into_bytes()
}
#[cfg(windows)]
pub fn printer(line: &str) -> Vec<u8> {
    [launcher(), b"<<fixture output>>", line.as_bytes()].concat()
}

#[cfg(windows)]
pub fn launcher() -> &'static [u8] {
    use std::{process::Command, sync::OnceLock};
    static PROGRAM: OnceLock<Vec<u8>> = OnceLock::new();
    PROGRAM.get_or_init(|| {
        if std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
            && let Some(path) = std::env::var_os("FORGEMAP_TEST_SHIM")
        {
            return fs::read(path).unwrap();
        }
        // <install>/<system>/libexec/git-core
        let core = git_core();
        let install = core.ancestors().nth(3).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("launcher.exe");
        let source = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/shim/program.rs");
        let status = Command::new("rustc")
            .args(["--edition=2024", "-Ctarget-feature=+crt-static", "-o"])
            .args([exe.as_path(), source.as_ref()])
            .env("FIXTURE_SH", install.join("usr/bin/sh.exe"))
            .status()
            .unwrap();
        assert!(status.success());
        fs::read(exe).unwrap()
    })
}

/// The folder of Git itself. The `git.exe` that PATH finds first on Windows only starts
/// this one, which doubles the processes. tests/windows.rs keeps using it.
pub fn git_directory() -> Option<PathBuf> {
    #[cfg(unix)]
    return None;
    #[cfg(windows)]
    {
        static DIRECTORY: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        // <install>/<system>/libexec/git-core
        let find = || git_core().ancestors().nth(2).unwrap().join("bin");
        Some(DIRECTORY.get_or_init(find).clone())
    }
}

#[cfg(windows)]
fn git_core() -> PathBuf {
    let git = std::process::Command::new("git")
        .arg("--exec-path")
        .output()
        .unwrap();
    PathBuf::from(String::from_utf8(git.stdout).unwrap().trim())
}

/// Link to a folder. On Windows this is a junction.
pub fn link_dir(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let mut mklink = std::process::Command::new("cmd");
        mklink.args(["/c", "mklink", "/J"]);
        for path in [link, target] {
            mklink.arg(forgemap::platform::native(path.to_owned()));
        }
        let out = mklink.output().unwrap();
        assert!(out.status.success(), "{out:?}");
    }
}

pub fn unlink_dir(link: &Path) {
    #[cfg(unix)]
    fs::remove_file(link).unwrap();
    #[cfg(windows)]
    fs::remove_dir(link).unwrap();
}

/// A temporary directory under its physical path, which is the one forgemap prints.
pub fn tempdir() -> tempfile::TempDir {
    let parent = canonicalize(&std::env::temp_dir()).unwrap();
    tempfile::tempdir_in(parent).unwrap()
}

/// Take away the right to list a directory, or give it back.
pub fn set_listable(dir: &Path, listable: bool) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if listable { 0o700 } else { 0o000 };
        fs::set_permissions(dir, fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(windows)]
    {
        let change: &[&str] = if listable {
            &["/remove:d", "*S-1-1-0"]
        } else {
            &["/deny", "*S-1-1-0:(RD)"]
        };
        let icacls = std::process::Command::new("icacls")
            .arg(dir)
            .args(change)
            .output()
            .unwrap();
        assert!(icacls.status.success());
    }
}
