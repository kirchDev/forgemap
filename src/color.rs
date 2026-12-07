//! Color for text that people read. Reports, paths, slugs and shell scripts never use it.
//! The 16 standard colors follow the theme of the terminal.
use crate::output::{printable, structured};
use anstyle::{AnsiColor, Style};
use clap::{ArgMatches, builder::Styles};
use std::{
    ffi::OsString,
    fmt::Display,
    io::{self, IsTerminal, Write},
    sync::OnceLock,
};

pub const PLAIN: Style = Style::new();
pub const FORGE: Style = AnsiColor::Cyan.on_default().bold();
pub const NAMESPACE: Style = AnsiColor::Cyan.on_default();
pub const NAME: Style = Style::new().bold();
pub const WORKTREE: Style = AnsiColor::Magenta.on_default();
pub const DIM: Style = Style::new().dimmed();
pub const GOOD: Style = AnsiColor::Green.on_default();
pub const WARN: Style = AnsiColor::Yellow.on_default();
pub const BAD: Style = AnsiColor::Red.on_default().bold();
pub const FILE: Style = AnsiColor::Magenta.on_default();
pub const LINE: Style = AnsiColor::Green.on_default();
pub const MATCH: Style = AnsiColor::Red.on_default().bold();
pub const DIVERGED: Style = AnsiColor::Cyan.on_default();

pub const HELP: Styles = Styles::styled()
    .header(AnsiColor::Yellow.on_default().bold())
    .usage(AnsiColor::Yellow.on_default().bold())
    .literal(AnsiColor::Cyan.on_default().bold())
    .placeholder(AnsiColor::Cyan.on_default())
    .error(BAD);

static FORCED: OnceLock<Option<bool>> = OnceLock::new();
static STDOUT: OnceLock<bool> = OnceLock::new();
static STDERR: OnceLock<bool> = OnceLock::new();

/// Apply the value of `--color`, which wins over the environment.
pub fn choose(value: Option<&str>) {
    let _ = FORCED.set(match value {
        Some("always") => Some(true),
        Some("never") => Some(false),
        _ => None,
    });
}

fn enabled(stream: &impl IsTerminal) -> bool {
    let terminal = stream.is_terminal();
    // Only Windows has to turn escape codes on, and an old console cannot.
    let capable = terminal && anstyle_query::windows::enable_ansi_colors().unwrap_or(true);
    if let Some(forced) = FORCED.get().copied().flatten() {
        return forced;
    }
    // A terminal that cannot show escape codes wins over the general wish for color.
    let dumb = std::env::var_os("TERM").is_some_and(|term| term == "dumb");
    let force = std::env::var_os("CLICOLOR_FORCE").is_some_and(|v| !v.is_empty() && v != "0");
    !anstyle_query::no_color()
        && !dumb
        && (force || capable && anstyle_query::term_supports_color())
}

fn stdout() -> bool {
    *STDOUT.get_or_init(|| enabled(&io::stdout()))
}

fn stderr() -> bool {
    *STDERR.get_or_init(|| enabled(&io::stderr()))
}

/// Escape the text first, so only the style itself can reach the terminal.
fn paint(on: bool, style: Style, text: impl Display) -> String {
    let text = printable(&text.to_string());
    if on {
        format!("{style}{text}{style:#}")
    } else {
        text
    }
}

/// Text for stdout. Pad it before, because escape codes have no width.
pub fn out(style: Style, text: impl Display) -> String {
    paint(stdout(), style, text)
}

/// Text for stderr.
pub fn err(style: Style, text: impl Display) -> String {
    paint(stderr(), style, text)
}

/// Text for the writer of `output::progress`.
pub fn progress(a: &ArgMatches, style: Style, text: impl Display) -> String {
    paint(if structured(a) { stderr() } else { stdout() }, style, text)
}

/// The line above the output of one repository.
pub fn heading(slug: &str) -> String {
    format!(
        "{} {} {}",
        out(DIM, "==>"),
        out(NAME, slug),
        out(DIM, "<==")
    )
}

/// Print the help or a usage error like clap does, but with the same choice of color as
/// everywhere else. The arguments could not be parsed, so look for `--color` in them.
pub fn exit(error: &clap::Error, args: &[OsString]) -> ! {
    let mut words = args
        .iter()
        .map(|word| word.to_string_lossy())
        .take_while(|word| word != "--");
    let mut value = None;
    while let Some(word) = words.next() {
        if word == "--color" {
            value = words.next();
        } else if let Some(choice) = word.strip_prefix("--color=") {
            value = Some(choice.to_owned().into());
        }
    }
    choose(value.as_deref());
    let text = |on: bool| {
        let text = error.render();
        if on {
            text.ansi().to_string()
        } else {
            text.to_string()
        }
    };
    let _ = if error.use_stderr() {
        io::stderr().write_all(text(stderr()).as_bytes())
    } else {
        io::stdout().write_all(text(stdout()).as_bytes())
    };
    std::process::exit(error.exit_code())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_surround_escaped_text() {
        assert_eq!(paint(false, BAD, "a\x1b[2Jb"), "a\\u{1b}[2Jb");
        let painted = paint(true, GOOD, "a\x1b[2Jb");
        assert_eq!(painted, "\x1b[32ma\\u{1b}[2Jb\x1b[0m");
        assert_eq!(paint(true, PLAIN, "text"), "text");
    }
}
