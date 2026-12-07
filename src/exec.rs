use crate::{
    config::Loaded,
    git,
    layout::Repo,
    output::{report, structured},
};
use anyhow::{Context, Result, ensure};
use clap::ArgMatches;
use serde_json::json;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Write},
    os::unix::process::ExitStatusExt,
    process::{Command, Output},
    sync::Mutex,
};

/// What a program did in one repository. `outcome` is an error if it never ran.
pub struct Run {
    pub repo: Repo,
    pub outcome: Result<Output>,
}

impl Run {
    pub fn exit_code(&self) -> Option<i32> {
        self.outcome.as_ref().ok()?.status.code()
    }

    /// Why there is no exit code.
    pub fn error(&self) -> Option<String> {
        match &self.outcome {
            Ok(out) => out
                .status
                .signal()
                .map(|signal| format!("Terminated by signal {signal}")),
            Err(e) => Some(format!("{e:#}")),
        }
    }
}

/// Run a program, given with its arguments, once in each main checkout. Linked
/// worktrees are left out. `done` sees every result in the order of `repos`, as
/// soon as the ones before it are finished.
pub fn run(
    repos: &[Repo],
    workers: usize,
    command: &[OsString],
    env: &[(&str, &str)],
    done: impl FnMut(&Run) + Send,
) -> Vec<Run> {
    let indexes: Vec<_> = (0..repos.len()).collect();
    let progress = Mutex::new((0, BTreeMap::new(), Vec::new(), done));
    git::pool(&indexes, workers, |&i| {
        let outcome = run_one(&repos[i], command, env).transpose();
        let (next, waiting, runs, done) = &mut *progress.lock().unwrap();
        waiting.insert(i, outcome);
        while let Some(outcome) = waiting.remove(next) {
            if let Some(outcome) = outcome {
                let repo = repos[*next].clone();
                let run = Run { repo, outcome };
                done(&run);
                runs.push(run);
            }
            *next += 1;
        }
    });
    progress.into_inner().unwrap().2
}

fn run_one(repo: &Repo, command: &[OsString], env: &[(&str, &str)]) -> Result<Option<Output>> {
    if git::is_linked(&repo.path)? {
        return Ok(None);
    }
    let mut program = Command::new(&command[0]);
    program
        .args(&command[1..])
        .current_dir(&repo.path)
        .envs(env.iter().copied());
    // Set inside a Git hook, these would point every checkout at the hook's repository.
    for key in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
    ] {
        program.env_remove(key);
    }
    git::collect(&mut program, |child| child.wait())
        .with_context(|| format!("Cannot run {}", command[0].display()))
        .map(Some)
}

/// Keep the streams apart. Stderr names the repository on every line, because
/// the heading is missing when only stdout is redirected.
fn print(run: &Run) -> io::Result<()> {
    let slug = run.repo.qualified();
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "==> {slug} <==")?;
    if let Ok(out) = &run.outcome {
        stdout.write_all(&out.stdout)?;
        if !out.stdout.is_empty() && !out.stdout.ends_with(b"\n") {
            writeln!(stdout)?;
        }
    }
    stdout.flush()?;
    let mut lines = Vec::new();
    if let Ok(out) = &run.outcome {
        for line in out.stderr.split_inclusive(|byte| *byte == b'\n') {
            write!(lines, "{slug}: ")?;
            lines.extend_from_slice(line);
        }
        if !out.stderr.is_empty() && !out.stderr.ends_with(b"\n") {
            lines.push(b'\n');
        }
    }
    if let Some(error) = run.error() {
        writeln!(lines, "{slug}: {error}")?;
    } else if let Some(code) = run.exit_code().filter(|code| *code != 0) {
        writeln!(lines, "{slug}: Exited with code {code}")?;
    }
    io::stderr().write_all(&lines)
}

pub fn exec(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let command: Vec<_> = a
        .get_many::<OsString>("program")
        .unwrap()
        .cloned()
        .collect();
    let workers = git::worker_limit(a)?;
    let repos = git::rows(ctx, a)?;
    // A closed pipe must not decide which repositories the program reaches.
    let mut printed = Ok(());
    let runs = run(&repos, workers, &command, &[], |run| {
        if !structured(a) && printed.is_ok() {
            printed = print(run);
        }
    });
    printed?;
    if structured(a) {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let rows: Vec<_> = runs
            .iter()
            .map(|run| {
                let out = run.outcome.as_ref().ok();
                json!({
                    "slug": run.repo.qualified(),
                    "path": run.repo.path.to_str(),
                    "stdout": out.map_or_else(String::new, |out| text(&out.stdout)),
                    "stderr": out.map_or_else(String::new, |out| text(&out.stderr)),
                    "exitCode": run.exit_code(),
                    "error": run.error(),
                })
            })
            .collect();
        report(a, json!(rows))?;
    } else if runs.is_empty() {
        eprintln!("No repos selected.");
    }
    let failed = runs.iter().filter(|run| run.exit_code() != Some(0)).count();
    ensure!(
        failed == 0,
        "Failed in {failed} of {} repositories",
        runs.len()
    );
    Ok(())
}
