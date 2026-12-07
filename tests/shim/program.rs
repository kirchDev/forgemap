//! Windows starts no shell scripts, so a copy of this program stands next to each tool
//! double and runs the script of the same name with the shell of Git for Windows. A copy
//! with a text behind `MARK` prints that text instead.

use std::{env, fs, process};

const MARK: &str = concat!("<<fixture", " output>>");

fn main() {
    let exe = env::current_exe().unwrap();
    let bytes = fs::read(&exe).unwrap();
    if let Some(at) = bytes
        .windows(MARK.len())
        .rposition(|part| part == MARK.as_bytes())
        .filter(|at| bytes.len() - at < 100)
    {
        println!("{}", str::from_utf8(&bytes[at + MARK.len()..]).unwrap());
        return;
    }
    let script = exe.with_extension("");
    let status = process::Command::new(env!("FIXTURE_SH"))
        .env("MSYS", "noglob")
        .arg(script.to_str().unwrap().replace('\\', "/"))
        .args(env::args_os().skip(1))
        .status()
        .unwrap();
    process::exit(status.code().unwrap_or(1));
}
