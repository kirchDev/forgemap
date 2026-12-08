//! Serialization shared by the public CLI reports.
use anyhow::Result;
use clap::ArgMatches;
use serde::Serialize;
use serde_json::{Value, json};
use std::io::{self, Write};
use std::path::Path;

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

pub fn structured(args: &ArgMatches) -> bool {
    matches!(crate::config::strarg(args, "format"), Some("json" | "yaml"))
}

pub fn report(args: &ArgMatches, value: impl Serialize) -> Result<()> {
    if crate::config::strarg(args, "format") == Some("yaml") {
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
