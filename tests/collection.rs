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
        // Only the Windows shard runner supplies exact unittest IDs.
        if std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
            && let Ok(ids) = std::env::var("FORGEMAP_WINDOWS_CASES")
        {
            let prefix = format!("{name}.");
            let cases: Vec<_> = ids
                .lines()
                .filter_map(|id| id.strip_prefix(&prefix))
                .collect();
            assert!(!cases.is_empty(), "no cases selected for {name}");
            python.args(["--durations", "0"]).args(cases);
        }
        // The separate CI test workers do not run Cargo to create this path.
        std::fs::create_dir_all(env!("CARGO_TARGET_TMPDIR")).unwrap();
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
