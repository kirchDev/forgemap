use std::process::Command;

#[cfg(windows)]
mod shim;

#[test]
fn collection_workflows() {
    run("tests/collection.py");
}

#[test]
fn web_interface() {
    run("tests/ui.py");
}

fn run(script: &str) {
    let mut python = Command::new(if cfg!(windows) { "python" } else { "python3" });
    python
        .args([script, "-v"])
        .env("FORGEMAP_FIXTURE_BINARY", env!("CARGO_BIN_EXE_forgemap"))
        .env("PYTHONDONTWRITEBYTECODE", "1");
    #[cfg(windows)]
    {
        let launcher = format!(
            "{}/{}.exe",
            env!("CARGO_TARGET_TMPDIR"),
            script.replace('/', "-")
        );
        std::fs::write(&launcher, shim::launcher()).unwrap();
        python
            .env("FORGEMAP_FIXTURE_LAUNCHER", launcher)
            .env("PYTHONUTF8", "1");
    }
    let status = python.status().unwrap();
    assert!(status.success(), "{script} failed");
}
