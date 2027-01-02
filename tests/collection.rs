use std::{
    io::Write,
    process::Command,
    sync::{Mutex, OnceLock},
    thread,
};

#[cfg(windows)]
mod shim;

fn python() -> Command {
    let mut python = Command::new(if cfg!(windows) { "python" } else { "python3" });
    python
        .env("FORGEMAP_FIXTURE_BINARY", env!("CARGO_BIN_EXE_forgemap"))
        .env("PYTHONDONTWRITEBYTECODE", "1");
    #[cfg(windows)]
    {
        static LAUNCHER: OnceLock<String> = OnceLock::new();
        let launcher = LAUNCHER.get_or_init(|| {
            // The separate CI test workers do not run Cargo to create this path.
            std::fs::create_dir_all(env!("CARGO_TARGET_TMPDIR")).unwrap();
            let launcher = format!("{}/launcher.exe", env!("CARGO_TARGET_TMPDIR"));
            std::fs::write(&launcher, shim::launcher()).unwrap();
            launcher
        });
        python
            .env("FORGEMAP_FIXTURE_LAUNCHER", launcher)
            .env("PYTHONUTF8", "1");
    }
    python
}

fn run(name: &str) {
    // Only the Windows shard runner supplies exact unittest IDs.
    let shard = std::env::var("GITHUB_ACTIONS").is_ok_and(|value| value == "true");
    match std::env::var("FORGEMAP_WINDOWS_CASES") {
        Ok(ids) if shard => {
            static FAILED: OnceLock<Vec<String>> = OnceLock::new();
            let own = |id: &str| id.split_once('.').unwrap().0 == name;
            assert!(ids.lines().any(own), "no cases selected for {name}");
            let failed = FAILED.get_or_init(|| run_shard(&ids));
            let failed: Vec<_> = failed.iter().filter(|id| own(id)).collect();
            assert!(failed.is_empty(), "failed: {failed:?}");
        }
        _ => {
            let file = format!("tests/{name}.py");
            let status = python().args([&file, "-v"]).status().unwrap();
            assert!(status.success(), "synthetic {name} workflows failed");
        }
    }
}

/// Run the cases of a shard and return the failed ones. The modules share a queue with the
/// longest case first, so that no process ends long before the others.
fn run_shard(ids: &str) -> Vec<String> {
    // The two Rust targets run next to these on four cores.
    let processes = match std::env::var("FORGEMAP_TRIAL_PROCESSES").as_deref() {
        Ok("4") => 4,
        Ok("3") | Err(_) => 3,
        _ => panic!("unexpected number of workers"),
    };
    let queue = Mutex::new(ids.lines());
    let failed = Mutex::new(Vec::new());
    let next = || queue.lock().unwrap().next();
    // libtest only captures the print macros. This shows at once which cases are running.
    let print = |text: &[u8]| std::io::stdout().write_all(text).unwrap();
    // Each case has a process of its own. So its output stays in one piece, and a case that
    // crashes or hangs takes no other one with it.
    let work = || {
        while let Some(id) = next() {
            print(format!("Started {id}\n").as_bytes());
            // The import reads the bytecode that windows-run.py has left. A file that runs as a
            // script is compiled every time.
            let result = python()
                .env("PYTHONPATH", "tests")
                .args(["-m", "unittest", "-v", "--durations", "0", id])
                .output();
            let (mut text, error) = match result {
                Ok(out) => (
                    [out.stdout, out.stderr].concat(),
                    (!out.status.success()).then(|| out.status.to_string()),
                ),
                Err(error) => (Vec::new(), Some(error.to_string())),
            };
            if let Some(error) = error {
                text.extend(format!("\nFailed {id}: {error}\n").bytes());
                failed.lock().unwrap().push(id.to_owned());
            }
            // In one write, so that no line of another case gets in between.
            print(&text);
        }
    };
    thread::scope(|scope| {
        for _ in 0..processes {
            scope.spawn(work);
        }
    });
    failed.into_inner().unwrap()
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
