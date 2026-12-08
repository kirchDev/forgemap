use crate::{
    color::{self, Mark},
    config::Loaded,
    git,
    layout::Repo,
    output::{printable, report, structured},
    platform,
};
use anyhow::{Context, Result, ensure};
use clap::ArgMatches;
use serde_json::json;
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::Path,
    process::{Command, Output},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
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
            Ok(out) => {
                platform::signal(&out.status).map(|signal| format!("Terminated by signal {signal}"))
            }
            Err(e) => Some(format!("{e:#}")),
        }
    }
}

/// How much all programs of one command may write to stdout together.
pub struct Limit {
    bytes: usize,
    used: AtomicUsize,
    reached: AtomicBool,
}

impl Limit {
    pub fn new(bytes: usize) -> Self {
        Self {
            bytes,
            used: AtomicUsize::new(0),
            reached: AtomicBool::new(false),
        }
    }

    /// Whether a program was ended early or never started.
    pub fn reached(&self) -> bool {
        self.reached.load(Ordering::Relaxed)
    }

    /// Whether this output was cut.
    pub fn cuts(&self, out: &Output) -> bool {
        out.stdout.len() > self.bytes
    }
}

/// Run a program, given with its arguments, once in each main checkout. Linked
/// worktrees are left out. `done` sees every result in the order of `repos`, as
/// soon as the ones before it are finished.
pub fn run(
    repos: &[Repo],
    workers: usize,
    command: &[OsString],
    env: &[(&str, OsString)],
    limit: &Limit,
    done: impl FnMut(&Run) + Send,
) -> Vec<Run> {
    let indexes: Vec<_> = (0..repos.len()).collect();
    let progress = Mutex::new((0, BTreeMap::new(), Vec::new(), done));
    git::pool(&indexes, workers, |&i| {
        let outcome = run_one(&repos[i], command, env, limit).transpose();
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

/// A program with its arguments, to run in a checkout without a shell.
pub fn program(checkout: &Path, command: &[impl AsRef<OsStr>]) -> Command {
    let name = command[0].as_ref();
    let mut program = Command::new(platform::program(name, checkout, &git::search_path()));
    platform::protect_lookup(&mut program);
    program.args(&command[1..]).current_dir(checkout);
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
    program
}

fn run_one(
    repo: &Repo,
    command: &[OsString],
    env: &[(&str, OsString)],
    limit: &Limit,
) -> Result<Option<Output>> {
    if limit.used.load(Ordering::Relaxed) > limit.bytes {
        limit.reached.store(true, Ordering::Relaxed);
        return Ok(None);
    }
    if git::is_linked(&repo.path)? {
        return Ok(None);
    }
    let out = platform::collect(
        program(&repo.path, command).envs(env.iter().map(|(key, value)| (key, value))),
        limit.bytes,
    )
    .with_context(|| format!("Cannot run {}", command[0].display()))?;
    limit.used.fetch_add(out.stdout.len(), Ordering::Relaxed);
    if limit.cuts(&out) {
        limit.reached.store(true, Ordering::Relaxed);
    }
    Ok(Some(out))
}

fn print_stdout(run: &Run) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{}", color::heading(&run.repo.qualified()))?;
    if let Ok(out) = &run.outcome {
        stdout.write_all(&out.stdout)?;
        if !out.stdout.is_empty() && !out.stdout.ends_with(b"\n") {
            writeln!(stdout)?;
        }
    }
    stdout.flush()
}

/// Put a label in front of every line and end the last one.
pub fn labelled(label: &str, text: &[u8]) -> Vec<u8> {
    let label = printable(label);
    let mut lines = Vec::new();
    for line in text.split_inclusive(|byte| *byte == b'\n') {
        lines.extend_from_slice(label.as_bytes());
        lines.extend_from_slice(b": ");
        lines.extend_from_slice(line);
    }
    if !text.is_empty() && !text.ends_with(b"\n") {
        lines.push(b'\n');
    }
    lines
}

/// Name the repository on every line, because the heading is missing when only
/// stdout is redirected.
fn print_stderr(run: &Run) -> io::Result<()> {
    let slug = run.repo.qualified();
    let mut lines = match &run.outcome {
        Ok(out) => labelled(&slug, &out.stderr),
        Err(_) => Vec::new(),
    };
    let label = printable(&slug);
    if let Some(error) = run.error() {
        let line = format!("{label}: {}", printable(&error));
        writeln!(lines, "{}", Mark::Error.err(line))?;
    } else if let Some(code) = run.exit_code().filter(|code| *code != 0) {
        let line = format!("{label}: Exited with code {code}");
        writeln!(lines, "{}", Mark::Error.err(line))?;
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
    // A closed stdout must not decide which repositories the program reaches, nor
    // hide the failures.
    let mut printed = Ok(());
    let mut reported = Ok(());
    let runs = run(
        &repos,
        workers,
        &command,
        &[],
        &Limit::new(usize::MAX),
        |run| {
            if structured(a) {
                return;
            }
            if printed.is_ok() {
                printed = print_stdout(run).map_err(Into::into);
            }
            if reported.is_ok() {
                reported = print_stderr(run);
            }
        },
    );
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
        printed = report(a, json!(rows));
    } else if runs.is_empty() {
        Mark::Info.say("No repos selected.");
    }
    let failed = runs.iter().filter(|run| run.exit_code() != Some(0)).count();
    ensure!(
        failed == 0,
        "Failed in {failed} of {} repositories",
        runs.len()
    );
    reported?;
    printed
}
