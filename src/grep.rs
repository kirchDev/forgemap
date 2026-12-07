use crate::{
    config::flag,
    exec::{self, Run},
    git, layout,
    output::{report, structured},
    profile,
};
use anyhow::{Context, Result, ensure};
use clap::ArgMatches;
use serde_json::json;
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

/// Reading a missing object makes Git download it in a partial clone. Git before
/// 2.45 ignores the first variable, but cannot connect without a protocol.
/// Failures are recognized by Git's untranslated prefix.
const ENV: [(&str, &str); 3] = [
    ("GIT_NO_LAZY_FETCH", "1"),
    ("GIT_ALLOW_PROTOCOL", "none"),
    ("LANGUAGE", "en"),
];

struct Match {
    file: String,
    line: u64,
    text: String,
}

/// Every option states a default that the user's or the repository's Git config
/// could change. The file system monitor and text conversions run programs.
fn command(a: &ArgMatches) -> Result<Vec<OsString>> {
    let pattern = a.get_one::<OsString>("pattern").unwrap();
    // Git would search for each line on its own.
    ensure!(
        !pattern.as_bytes().contains(&b'\n'),
        "The pattern must be a single line"
    );
    let mut command: Vec<OsString> = [
        "git",
        "--no-pager",
        "-c",
        "core.fsmonitor=false",
        "grep",
        "--no-recurse-submodules",
        "--no-textconv",
        "--no-color",
        "--no-column",
        "--full-name",
        "--line-number",
        "--null",
        "-H",
        "-I",
        if flag(a, "regex") { "-E" } else { "-F" },
    ]
    .map(Into::into)
    .into();
    if flag(a, "ignore-case") {
        command.push("--ignore-case".into());
    }
    command.extend(["-e".into(), pattern.clone()]);
    Ok(command)
}

/// Take the text before a delimiter, and drop the delimiter.
fn take(rest: &mut &[u8], end: u8) -> String {
    let len = rest.iter().position(|b| *b == end).unwrap_or(rest.len());
    let text = String::from_utf8_lossy(&rest[..len]).into_owned();
    *rest = rest.get(len + 1..).unwrap_or_default();
    text
}

fn parse(mut rest: &[u8]) -> Result<Vec<Match>> {
    let mut matches = Vec::new();
    while !rest.is_empty() {
        let file = take(&mut rest, b'\0');
        // The byte after the line number depends on the Git version.
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        let end = *rest.get(digits).context("Unexpected git grep output")?;
        let line = take(&mut rest, end)
            .parse()
            .context("Unexpected git grep output")?;
        let mut text = take(&mut rest, b'\n');
        if text.ends_with('\r') {
            text.pop();
        }
        matches.push(Match { file, line, text });
    }
    Ok(matches)
}

/// Repository content must not control the terminal.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\t' => c.to_string(),
            c if c.is_control() => c.escape_default().to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// Report what went wrong in one repository. Returns whether its search failed.
fn report_errors(run: &Run) -> bool {
    let slug = run.repo.qualified();
    let mut failed = !matches!(run.exit_code(), Some(0 | 1));
    if let Ok(out) = &run.outcome {
        for line in String::from_utf8_lossy(&out.stderr).lines() {
            // Git skips a file it cannot read and still exits with 0 or 1.
            failed |= line.starts_with("error:");
            eprintln!("{slug}: {}", printable(line));
        }
    }
    if let Some(error) = run.error() {
        eprintln!("{slug}: {}", printable(&error));
    }
    failed
}

fn print(slug: &str, matches: &[Match]) -> io::Result<()> {
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    writeln!(stdout, "==> {slug} <==")?;
    for Match { file, line, text } in matches {
        writeln!(stdout, "{}:{line}:{}", printable(file), printable(text))?;
    }
    stdout.flush()
}

/// Whether anything matched.
fn search(a: &ArgMatches) -> Result<bool> {
    let command = command(a)?;
    let workers = git::worker_limit(a)?;
    let repos = git::rows(&profile::load(a)?, a)?;
    let mut rows = Vec::new();
    let mut found = false;
    let mut failed = 0;
    let mut printed = Ok(());
    let runs = exec::run(&repos, workers, &command, &ENV, |run| {
        let mut broken = report_errors(run);
        let slug = run.repo.qualified();
        let stdout = run.outcome.as_ref().map_or(&[][..], |out| &out.stdout);
        let matches = parse(stdout).unwrap_or_else(|e| {
            eprintln!("{slug}: {e:#}");
            broken = true;
            Vec::new()
        });
        failed += usize::from(broken);
        if matches.is_empty() {
            return;
        }
        found = true;
        if structured(a) {
            let matches: Vec<_> = matches
                .iter()
                .map(|m| json!({"file": m.file, "line": m.line, "text": m.text}))
                .collect();
            rows.push(json!({"slug": slug, "path": run.repo.path.to_str(), "matches": matches}));
        } else if printed.is_ok() {
            printed = print(&slug, &matches);
        }
    });
    printed?;
    if structured(a) {
        report(a, json!(rows))?;
    } else if runs.is_empty() {
        eprintln!("No repos selected.");
    }
    ensure!(
        failed == 0,
        "Search failed in {failed} of {} repositories",
        runs.len()
    );
    Ok(found)
}

/// The exit code of grep: 0 for a match, 1 for none, 2 for any failure.
pub fn run(a: &ArgMatches) -> i32 {
    match search(a) {
        // The scan has already named the forge it could not read.
        Ok(_) if layout::incomplete() => 2,
        Ok(found) => i32::from(!found),
        Err(e) => {
            eprintln!("{e:#}");
            2
        }
    }
}
