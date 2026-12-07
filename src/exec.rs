use crate::{
    color::{self, Mark},
    config::Loaded,
    git,
    layout::Repo,
    output::{printable, report, structured},
};
use anyhow::{Context, Result, ensure};
use clap::ArgMatches;
use serde_json::json;
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::process::ExitStatusExt},
    path::Path,
    process::{Command, Output, Stdio},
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
    env: &[(&str, OsString)],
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

/// A program with its arguments, to run in a checkout without a shell.
pub fn program(checkout: &Path, command: &[impl AsRef<OsStr>]) -> Command {
    let mut program = Command::new(&command[0]);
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

fn run_one(repo: &Repo, command: &[OsString], env: &[(&str, OsString)]) -> Result<Option<Output>> {
    if git::is_linked(&repo.path)? {
        return Ok(None);
    }
    collect(program(&repo.path, command).envs(env.iter().map(|(key, value)| (key, value))))
        .with_context(|| format!("Cannot run {}", command[0].display()))
        .map(Some)
}

/// Read what is in a pipe now, without waiting for more. Returns the number of bytes.
fn read_available(pipe: &mut (impl Read + AsRawFd), into: &mut Vec<u8>) -> io::Result<usize> {
    let mut ready: libc::c_int = 0;
    if unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &mut ready) } == -1 {
        return Err(io::Error::last_os_error());
    }
    pipe.take(ready as u64).read_to_end(into)
}

/// Collect everything a program writes until it exits. A background process can
/// hold the pipes open and keep writing, so the end of the streams is not awaited.
/// Files would not do: a program that opens /dev/stdout truncates them.
pub fn collect(command: &mut Command) -> io::Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut polled = [out.as_raw_fd(), err.as_raw_fd()].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    loop {
        // Checked before reading: what the program wrote is in the pipes by then.
        let status = if polled.iter().all(|p| p.fd < 0) {
            Some(child.wait()?)
        } else {
            child.try_wait()?
        };
        let read = [
            read_available(&mut out, &mut stdout)?,
            read_available(&mut err, &mut stderr)?,
        ];
        if let Some(status) = status {
            return Ok(Output {
                status,
                stdout,
                stderr,
            });
        }
        for (p, read) in polled.iter_mut().zip(read) {
            // poll skips negative descriptors. A closed pipe would always be ready.
            if read == 0 && p.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
                p.fd = -1;
            }
            p.revents = 0;
        }
        // The timeout notices an exit while a background process holds the pipes.
        if unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, 10) } == -1 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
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
    let runs = run(&repos, workers, &command, &[], |run| {
        if structured(a) {
            return;
        }
        if printed.is_ok() {
            printed = print_stdout(run).map_err(Into::into);
        }
        if reported.is_ok() {
            reported = print_stderr(run);
        }
    });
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
