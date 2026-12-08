use crate::{
    color::{self, Mark, out},
    config::flag,
    exec::{self, Run},
    git, layout,
    output::{printable, report, structured},
    platform, profile,
};
use anyhow::{Context, Result, ensure};
use clap::ArgMatches;
use serde_json::json;
use std::{
    ffi::OsString,
    io::{self, Write},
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
        !pattern.as_encoded_bytes().contains(&b'\n'),
        "The pattern must be a single line"
    );
    let mut command: Vec<OsString> = vec![platform::tool("git", &git::search_path()).into()];
    let options = [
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
    ];
    command.extend(options.map(Into::into));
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

/// Report what went wrong in one repository. Returns whether its search failed.
fn report_errors(run: &Run) -> bool {
    let slug = printable(&run.repo.qualified());
    let mut failed = !matches!(run.exit_code(), Some(0 | 1));
    if let Ok(out) = &run.outcome {
        for line in String::from_utf8_lossy(&out.stderr).lines() {
            // Git skips a file it cannot read and still exits with 0 or 1.
            failed |= line.starts_with("error:");
            eprintln!("{slug}: {}", printable(line));
        }
    }
    if let Some(error) = run.error() {
        Mark::Error.say(format!("{slug}: {error}"));
    }
    failed
}

/// Mark a literal pattern. Git alone knows what an extended regular expression matches.
fn highlight(mut text: &str, literal: Option<(&str, bool)>) -> String {
    let mut line = String::new();
    if let Some((pattern, ignore_case)) = literal.filter(|(pattern, _)| !pattern.is_empty()) {
        let found = |part: &[u8]| {
            part == pattern.as_bytes()
                || ignore_case && part.eq_ignore_ascii_case(pattern.as_bytes())
        };
        // Only ASCII letters can differ, so a match starts and ends between characters.
        while let Some(i) = text.as_bytes().windows(pattern.len()).position(found) {
            line += &printable(&text[..i]);
            line += &out(color::MATCH, &text[i..i + pattern.len()]);
            text = &text[i + pattern.len()..];
        }
    }
    line + &printable(text)
}

fn print(slug: &str, matches: &[Match], literal: Option<(&str, bool)>) -> io::Result<()> {
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    writeln!(stdout, "{}", color::heading(slug))?;
    for Match { file, line, text } in matches {
        writeln!(
            stdout,
            "{}:{}:{}",
            out(color::FILE, file),
            out(color::LINE, line),
            highlight(text, literal)
        )?;
    }
    stdout.flush()
}

/// Whether anything matched.
fn search(a: &ArgMatches) -> Result<bool> {
    let command = command(a)?;
    let literal = a
        .get_one::<OsString>("pattern")
        .and_then(|pattern| pattern.to_str())
        .filter(|_| !flag(a, "regex"))
        .map(|pattern| (pattern, flag(a, "ignore-case")));
    let workers = git::worker_limit(a)?;
    let repos = git::rows(&profile::load(a)?, a)?;
    let mut rows = Vec::new();
    let mut found = false;
    let mut failed = 0;
    let mut printed = Ok(());
    let mut env = ENV.map(|(key, value)| (key, value.into())).to_vec();
    env.push(("PATH", git::search_path()));
    let runs = exec::run(&repos, workers, &command, &env, |run| {
        let mut broken = report_errors(run);
        let slug = run.repo.qualified();
        let stdout = run.outcome.as_ref().map_or(&[][..], |out| &out.stdout);
        let matches = parse(stdout).unwrap_or_else(|e| {
            Mark::Error.say(format!("{}: {e:#}", printable(&slug)));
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
            printed = print(&slug, &matches, literal);
        }
    });
    printed?;
    if structured(a) {
        report(a, json!(rows))?;
    } else if runs.is_empty() {
        Mark::Info.say("No repos selected.");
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
            Mark::Error.labelled("error:", format!("{e:#}"));
            2
        }
    }
}
