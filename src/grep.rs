use crate::{
    color::{self, Mark, out},
    config::flag,
    exec::{self, Limit, Run},
    git, layout,
    output::{printable, report, structured},
    platform, profile,
};
use anyhow::{Result, anyhow, ensure};
use clap::ArgMatches;
use serde::{Serialize, Serializer};
use std::{
    borrow::Cow,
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

#[derive(Serialize)]
struct Match<'a> {
    file: Cow<'a, str>,
    line: u64,
    text: Cow<'a, str>,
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
fn take<'a>(rest: &mut &'a [u8], end: u8) -> &'a [u8] {
    let len = rest.iter().position(|b| *b == end).unwrap_or(rest.len());
    let text = &rest[..len];
    *rest = rest.get(len + 1..).unwrap_or_default();
    text
}

/// The matches in the output of Git, read one at a time. The output is a fraction of the
/// size of all matches in memory.
fn matches(mut rest: &[u8]) -> impl Iterator<Item = Result<Match<'_>>> {
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let file = String::from_utf8_lossy(take(&mut rest, b'\0'));
        // The byte after the line number depends on the Git version.
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        let line = rest.get(digits).and_then(|end| {
            let line = take(&mut rest, *end);
            std::str::from_utf8(line).ok()?.parse().ok()
        });
        let Some(line) = line else {
            rest = &[];
            return Some(Err(anyhow!("Unexpected git grep output")));
        };
        let text = take(&mut rest, b'\n');
        let text = String::from_utf8_lossy(text.strip_suffix(b"\r").unwrap_or(text));
        Some(Ok(Match { file, line, text }))
    })
}

fn stdout(run: &Run) -> &[u8] {
    run.outcome.as_ref().map_or(&[], |out| &out.stdout)
}

/// One repository in a structured report.
#[derive(Serialize)]
struct Row<'a> {
    slug: String,
    path: Option<&'a str>,
    #[serde(serialize_with = "write_matches")]
    matches: &'a [u8],
}

fn write_matches<S: Serializer>(stdout: &&[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(matches(stdout).map_while(Result::ok))
}

/// Report what went wrong in one repository. Returns whether its search failed.
fn report_errors(run: &Run, limit: &Limit) -> bool {
    let slug = printable(&run.repo.qualified());
    let cut = run.outcome.as_ref().is_ok_and(|out| limit.cuts(out));
    let mut failed = !cut && !matches!(run.exit_code(), Some(0 | 1));
    if let Ok(out) = &run.outcome {
        for line in String::from_utf8_lossy(&out.stderr).lines() {
            // Git skips a file it cannot read and still exits with 0 or 1.
            failed |= line.starts_with("error:");
            eprintln!("{slug}: {}", printable(line));
        }
    }
    if let Some(error) = run.error().filter(|_| !cut) {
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

fn print(slug: &str, found: &[u8], literal: Option<(&str, bool)>) -> io::Result<()> {
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    writeln!(stdout, "{}", color::heading(slug))?;
    for Match { file, line, text } in matches(found).map_while(Result::ok) {
        writeln!(
            stdout,
            "{}:{}:{}",
            out(color::FILE, file),
            out(color::LINE, line),
            highlight(&text, literal)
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
    let limit = Limit::new(*a.get_one("max-output").unwrap_or(&usize::MAX));
    let mut found = false;
    let mut failed = 0;
    let mut printed = Ok(());
    let mut env = ENV.map(|(key, value)| (key, value.into())).to_vec();
    env.push(("PATH", git::search_path()));
    let runs = exec::run(&repos, workers, &command, &env, &limit, |run| {
        let mut broken = report_errors(run, &limit);
        let slug = run.repo.qualified();
        let cut = run.outcome.as_ref().is_ok_and(|out| limit.cuts(out));
        let mut any = false;
        for found in matches(stdout(run)) {
            match found {
                Ok(_) => any = true,
                // The last match can be incomplete then.
                Err(_) if cut => {}
                Err(e) => {
                    Mark::Error.say(format!("{}: {e:#}", printable(&slug)));
                    broken = true;
                }
            }
        }
        failed += usize::from(broken);
        found |= any;
        if any && !structured(a) && printed.is_ok() {
            printed = print(&slug, stdout(run), literal);
        }
    });
    printed?;
    if structured(a) {
        let rows = runs.iter().filter_map(|run| {
            let matches_of = stdout(run);
            matches(matches_of).next()?.ok()?;
            Some(Row {
                slug: run.repo.qualified(),
                path: run.repo.path.to_str(),
                matches: matches_of,
            })
        });
        report(a, rows.collect::<Vec<_>>())?;
    } else if runs.is_empty() {
        Mark::Info.say("No repos selected.");
    }
    if limit.reached() {
        Mark::Warning.say("The search stopped early. Narrow it to see all matches");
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
