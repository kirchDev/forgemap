use std::process::Command;

#[cfg(windows)]
mod shim;

fn run(name: &str) {
    let mut python = Command::new(if cfg!(windows) { "python" } else { "python3" });
    python
        .args([&format!("tests/{name}.py"), "-v"])
        .env("FORGEMAP_FIXTURE_BINARY", env!("CARGO_BIN_EXE_forgemap"))
        .env("PYTHONDONTWRITEBYTECODE", "1");
    #[cfg(windows)]
    {
        let launcher = format!("{}/{name}-launcher.exe", env!("CARGO_TARGET_TMPDIR"));
        std::fs::write(&launcher, shim::launcher()).unwrap();
        python
            .env("FORGEMAP_FIXTURE_LAUNCHER", launcher)
            .env("PYTHONUTF8", "1");
    }
    let status = python.status().unwrap();
    assert!(status.success(), "synthetic {name} workflows failed");
}

#[test]
fn collection_workflows() {
    run("collection");
}

#[test]
fn agent_workflows() {
    run("agents");
}

#[test]
fn mcp_workflows() {
    run("mcp");
}

#[test]
fn t3_workflows() {
    run("t3");
}
