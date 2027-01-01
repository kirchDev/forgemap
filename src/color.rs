//! Color for text that people read. Reports, paths, slugs and shell scripts never use it.
//! The 16 standard colors follow the theme of the terminal.
use crate::{
    output::{printable, printable_lines, structured},
    platform,
};
use anstyle::{Ansi256Color, AnsiColor, RgbColor, Style};
use clap::{ArgMatches, builder::Styles};
use dialoguer::theme::{ColorfulTheme, SimpleTheme, Theme};
use std::{
    ffi::OsString,
    fmt::{self, Display},
    io::{self, IsTerminal, Write},
    sync::OnceLock,
};

pub const PLAIN: Style = Style::new();
pub const FORGE: Style = AnsiColor::Cyan.on_default().bold();
pub const NAMESPACE: Style = AnsiColor::Cyan.on_default();
pub const NAME: Style = Style::new().bold();
pub const WORKTREE: Style = AnsiColor::Magenta.on_default();
pub const DIM: Style = Style::new().dimmed();
pub const INFO: Style = AnsiColor::Cyan.on_default();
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

fn environment_allows_color() -> bool {
    !anstyle_query::no_color() && std::env::var_os("TERM").is_none_or(|term| term != "dumb")
}

/// `escapes` says whether the terminal understands escape codes.
fn enabled(stream: &impl IsTerminal, escapes: bool) -> bool {
    let capable = escapes && stream.is_terminal();
    if let Some(forced) = FORCED.get().copied().flatten() {
        return forced;
    }
    // A terminal that cannot show escape codes wins over the general wish for color.
    let force = std::env::var_os("CLICOLOR_FORCE").is_some_and(|v| !v.is_empty() && v != "0");
    environment_allows_color() && (force || capable && anstyle_query::term_supports_color())
}

fn stdout() -> bool {
    *STDOUT.get_or_init(|| enabled(&io::stdout(), platform::enable_escapes(&io::stdout())))
}

fn stderr() -> bool {
    *STDERR.get_or_init(|| enabled(&io::stderr(), platform::enable_escapes(&io::stderr())))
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

/// The symbol in front of a message for people. Without color there is none, so logs and
/// scripts see only the text.
#[derive(Clone, Copy)]
pub enum Mark {
    Success,
    Info,
    Warning,
    Error,
}

impl Mark {
    fn line(self, on: bool, label: &str, text: impl Display) -> String {
        // A message can have line breaks of its own. Escape those in a name before.
        let text = printable_lines(&text.to_string());
        let gap = if label.is_empty() { "" } else { " " };
        if !on {
            return format!("{label}{gap}{text}");
        }
        let (style, symbol) = match self {
            Self::Success => (GOOD, "✔"),
            Self::Info => (INFO, "ℹ"),
            Self::Warning => (WARN, "⚠"),
            Self::Error => (BAD, "✖"),
        };
        format!("{style}{symbol}{gap}{label}{style:#} {text}")
    }

    /// Print a message to stderr.
    pub fn say(self, text: impl Display) {
        self.labelled("", text);
    }

    /// Print a message to stderr that starts with a fixed word.
    pub fn labelled(self, label: &str, text: impl Display) {
        if !crate::output::quiet() || matches!(self, Self::Error | Self::Warning) {
            eprintln!("{}", self.line(stderr(), label, text));
        }
    }

    /// A message for stderr.
    pub fn err(self, text: impl Display) -> String {
        self.line(stderr(), "", text)
    }

    /// A message for stdout.
    pub fn out(self, text: impl Display) -> String {
        self.line(stdout(), "", text)
    }

    /// A message for the writer of `output::progress`.
    pub fn progress(self, a: &ArgMatches, text: impl Display) -> String {
        let on = if structured(a) { stderr() } else { stdout() };
        self.line(on, "", text)
    }
}

/// `ColorfulTheme` shows the active row of a `MultiSelect` only by its color, and what is
/// selected only by a small symbol. This puts the marker of a `Select` in front, uses a
/// checkbox that every font has and colors the whole selected row. It has just the parts
/// that a `MultiSelect` uses.
struct MarkedRows(ColorfulTheme);

impl Theme for MarkedRows {
    fn format_prompt(&self, f: &mut dyn fmt::Write, prompt: &str) -> fmt::Result {
        self.0.format_prompt(f, prompt)
    }

    fn format_multi_select_prompt_selection(
        &self,
        f: &mut dyn fmt::Write,
        prompt: &str,
        selections: &[&str],
    ) -> fmt::Result {
        self.0
            .format_multi_select_prompt_selection(f, prompt, selections)
    }

    fn format_multi_select_prompt_item(
        &self,
        f: &mut dyn fmt::Write,
        text: &str,
        checked: bool,
        active: bool,
    ) -> fmt::Result {
        let marker = match active {
            true => &self.0.active_item_prefix,
            false => &self.0.inactive_item_prefix,
        };
        let plain = dialoguer::console::Style::new().for_stderr();
        let (checkbox, row) = match checked {
            true => ("[x]", plain.clone().green().bold()),
            false => ("[ ]", plain.clone().dim()),
        };
        let name = match (checked, active) {
            (true, _) => &row,
            (false, true) => &self.0.active_item_style,
            (false, false) => &plain,
        };
        write!(
            f,
            "{marker} {} {}",
            row.apply_to(checkbox),
            name.apply_to(text)
        )
    }
}

/// The look of a `MultiSelect`.
pub fn multi_select_theme() -> Box<dyn Theme> {
    if !stderr() {
        return theme();
    }
    dialoguer::console::set_colors_enabled_stderr(true);
    Box::new(MarkedRows(ColorfulTheme::default()))
}

/// The look of every other prompt. They all write to stderr.
pub fn theme() -> Box<dyn Theme> {
    if !stderr() {
        return Box::new(SimpleTheme);
    }
    // The library would look at the environment again.
    dialoguer::console::set_colors_enabled_stderr(true);
    Box::new(ColorfulTheme::default())
}

fn branded_version(truecolor: bool) -> String {
    let ember = if truecolor {
        RgbColor(251, 146, 60).on_default()
    } else {
        Ansi256Color(209).on_default()
    };
    format!(
        "{NAME}{ember}/\x1b[39mf{ember}/\x1b[39morgemap{NAME:#} {}\n",
        env!("FORGEMAP_VERSION")
    )
}

/// Print clap's help, version or usage error. Clap stopped parsing, so look for
/// `--color` in the arguments.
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
        let mut text = text(stderr());
        if stderr() && error.render().to_string().starts_with("error:") {
            text.insert_str(0, &Mark::Error.err(""));
        }
        io::stderr().write_all(text.as_bytes())
    } else if error.kind() == clap::error::ErrorKind::DisplayVersion
        && value.as_deref() != Some("never")
        && environment_allows_color()
        && io::stdout().is_terminal()
        && platform::enable_escapes(&io::stdout())
    {
        io::stdout().write_all(branded_version(anstyle_query::truecolor()).as_bytes())
    } else {
        io::stdout().write_all(text(stdout()).as_bytes())
    };
    std::process::exit(error.exit_code())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_colors_only_the_slashes_and_resets_before_the_number() {
        for (truecolor, code) in [(true, "38;2;251;146;60"), (false, "38;5;209")] {
            let expected = format!(
                "\x1b[1m\x1b[{code}m/\x1b[39mf\x1b[{code}m/\x1b[39morgemap\x1b[0m {}\n",
                env!("FORGEMAP_VERSION")
            );
            assert_eq!(branded_version(truecolor), expected);
        }
    }

    #[test]
    fn styles_surround_escaped_text() {
        assert_eq!(paint(false, BAD, "a\x1b[2Jb"), "a\\u{1b}[2Jb");
        let painted = paint(true, GOOD, "a\x1b[2Jb");
        assert_eq!(painted, "\x1b[32ma\\u{1b}[2Jb\x1b[0m");
        assert_eq!(paint(true, PLAIN, "text"), "text");
    }
}
