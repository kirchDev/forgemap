use std::{path::Path, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn version(base: &str) -> Option<String> {
    let root = git(&["rev-parse", "--show-toplevel"])?;
    if Path::new(&root) != std::env::current_dir().ok()? {
        return None;
    }
    for file in ["HEAD", "packed-refs", "refs/tags"] {
        let path = git(&["rev-parse", "--git-path", file])?;
        println!("cargo:rerun-if-changed={path}");
    }
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]) {
        println!(
            "cargo:rerun-if-changed={}",
            git(&["rev-parse", "--git-path", &branch])?
        );
    }
    if git(&[
        "describe",
        "--tags",
        "--exact-match",
        "--match",
        base,
        "--match",
        &format!("v{base}"),
    ])
    .is_some()
    {
        return Some(base.into());
    }
    Some(format!(
        "{base}-dev.{}+{}",
        git(&["rev-list", "--count", "HEAD"])?,
        git(&["rev-parse", "--short", "HEAD"])?
    ))
}

fn main() {
    let base = env!("CARGO_PKG_VERSION");
    println!(
        "cargo:rustc-env=FORGEMAP_VERSION={}",
        version(base).unwrap_or_else(|| base.into())
    );
}
