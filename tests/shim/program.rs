//! Windows starts no shell scripts, so a copy of this program stands next to each tool
//! double and runs the script of the same name with the shell of Git for Windows. A copy
//! with a text behind `MARK` prints that text instead.

use std::{env, ffi::OsString, fs, process};

const MARK: &str = concat!("<<fixture", " output>>");

/// The form of a path that `cygpath -m` prints.
fn slashes(path: impl Into<OsString>) -> String {
    path.into().into_string().unwrap().replace('\\', "/")
}

fn main() {
    let exe = env::current_exe().unwrap();
    let bytes = fs::read(&exe).unwrap();
    let end = &bytes[bytes.len().saturating_sub(100)..];
    if let Some(at) = end
        .windows(MARK.len())
        .rposition(|part| part == MARK.as_bytes())
    {
        println!("{}", str::from_utf8(&end[at + MARK.len()..]).unwrap());
        return;
    }
    let script = exe.with_extension("");
    let mut shell = process::Command::new(env!("FIXTURE_SH"));
    // The script would need two more processes to ask for these paths.
    match env::var_os("HOME") {
        Some(home) => shell.env("FIXTURE_HOME", slashes(home)),
        None => shell.env_remove("FIXTURE_HOME"),
    };
    let status = shell
        .env("FIXTURE_PWD", slashes(env::current_dir().unwrap()))
        .env("MSYS", "noglob")
        .arg(slashes(script))
        .args(env::args_os().skip(1))
        .status()
        .unwrap();
    process::exit(status.code().unwrap_or(1));
}
