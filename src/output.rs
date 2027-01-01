//! Serialization shared by the public CLI reports.
use anyhow::Result;
use clap::ArgMatches;
use serde::Serialize;
use serde_json::{Value, json};
use std::io::{self, Write};
use std::path::Path;
use std::sync::OnceLock;
use zunder::output::{Diagnostic, Schema, envelope};

/// A process serves one invocation. MCP starts a fresh process for every call.
struct Settings {
    command: String,
    format: String,
    v1: bool,
    quiet: bool,
    no_input: bool,
}

static SETTINGS: OnceLock<Settings> = OnceLock::new();
static REPORTED: OnceLock<()> = OnceLock::new();

pub fn configure(mut args: &ArgMatches, globals: &zunder::Globals) {
    let mut path = vec![];
    while let Some((name, child)) = args.subcommand() {
        path.push(name);
        args = child;
    }
    let _ = SETTINGS.set(Settings {
        command: path.join(" "),
        format: globals.format.clone(),
        v1: globals.schema == Some(Schema::V1),
        quiet: globals.quiet,
        no_input: globals.no_input,
    });
}

pub fn quiet() -> bool {
    SETTINGS.get().is_some_and(|s| s.quiet)
}

pub fn input_allowed() -> bool {
    SETTINGS.get().is_none_or(|s| !s.no_input)
}

pub fn format() -> Option<&'static str> {
    SETTINGS
        .get()
        .map(|s| s.format.as_str())
        .filter(|&f| f != "human")
}

fn v1() -> Option<&'static str> {
    SETTINGS.get().filter(|s| s.v1).map(|s| s.command.as_str())
}

/// A finding such as a failed validation may already have emitted a complete
/// report. Never append a second JSON document to such a result.
pub fn diagnostic(err: &anyhow::Error) -> bool {
    let Some(command) = v1() else {
        return false;
    };
    if REPORTED.get().is_some() {
        return false;
    }
    let diagnostic = Diagnostic::new(
        "forgemap.command",
        format!("{err:#}"),
        "Check the arguments and the selected configuration.",
    );
    envelope::<Value>(command, Err(diagnostic))
        .is_ok_and(|bytes| io::stdout().lock().write_all(&bytes).is_ok())
}

/// Text from a repository or a file must not control the terminal.
pub fn printable(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\t' => c.to_string(),
            c if c.is_control() => c.escape_default().to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// Invisible characters and those that change the text direction.
pub fn invisible(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
        | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{ffff}')
}

/// Like `printable`, and also escape invisible characters.
pub fn visible(text: &str) -> String {
    let escaped = |c: char| c.is_control() || invisible(c) || matches!(c, '\u{2028}' | '\u{2029}');
    text.chars()
        .map(|c| {
            if escaped(c) {
                c.escape_unicode().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// `printable` for a message with line breaks of its own.
pub fn printable_lines(text: &str) -> String {
    let lines: Vec<_> = text.split('\n').map(printable).collect();
    lines.join("\n")
}

pub fn structured(_: &ArgMatches) -> bool {
    matches!(format(), Some("json" | "yaml"))
}

pub fn report(_: &ArgMatches, value: impl Serialize) -> Result<()> {
    if let Some(command) = v1() {
        let data = serde_json::to_value(value)?;
        let data = if data.is_object() {
            data
        } else {
            json!({"items": data})
        };
        let bytes = envelope(command, Ok(data))?;
        anyhow::ensure!(REPORTED.set(()).is_ok(), "Duplicate v1 report");
        io::stdout().lock().write_all(&bytes)?;
        Ok(())
    } else if format() == Some("yaml") {
        io::stdout()
            .lock()
            .write_all(serde_saphyr::to_string(&value)?.as_bytes())?;
        Ok(())
    } else {
        crate::config::print_json(value)
    }
}

pub fn path(args: &ArgMatches, path: &Path) -> Result<()> {
    if structured(args) {
        report(args, json!({"path": path.to_str()}))
    } else {
        crate::layout::write_path(path)
    }
}

/// Commands which normally only emit diagnostics can opt in to a result document.
pub fn result(args: &ArgMatches, value: Value) -> Result<()> {
    if structured(args) {
        report(args, value)?;
    }
    Ok(())
}

/// Keep the human-readable plan visible before asking for confirmation.
pub fn progress(args: &ArgMatches) -> Box<dyn Write> {
    if structured(args) {
        Box::new(io::stderr())
    } else {
        Box::new(io::stdout())
    }
}
