//! Tags and the frozen state, stored in the local Git config of a clone.
use crate::{
    config::{Loaded, strarg},
    git,
    layout::{self, Repo},
    output,
};
use anyhow::{Result, bail, ensure};
use clap::ArgMatches;
use serde_json::json;
use std::path::Path;

const TAG: &str = "forgemap.tag";
const FROZEN: &str = "forgemap.frozen";

/// Accept only names that are safe in Git config and on a terminal.
pub fn parse(tag: &str) -> Result<String> {
    ensure!(
        tag.starts_with(|c: char| c.is_ascii_alphanumeric())
            && tag
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
        "use letters, digits, '-', '_' and '.', starting with a letter or digit"
    );
    Ok(tag.to_owned())
}

#[derive(Default)]
struct State {
    tags: Vec<String>,
    frozen: bool,
}

/// `--list` fails on an unreadable config, so a missing key always means an unset one.
fn read(checkout: &Path) -> Result<State> {
    let config = git::checkout_bytes(
        checkout,
        &["config", "--local", "--no-includes", "--list", "-z"],
    )?;
    let mut state = State::default();
    for entry in config.split(|byte| *byte == 0) {
        let entry = String::from_utf8_lossy(entry);
        let (key, value) = match entry.split_once('\n') {
            Some((key, value)) => (key, Some(value)),
            None => (&*entry, None),
        };
        match key {
            TAG => state.tags.extend(value.and_then(|tag| parse(tag).ok())),
            FROZEN => {
                state.frozen = match value.map(str::to_ascii_lowercase).as_deref() {
                    None | Some("true" | "yes" | "on" | "1") => true,
                    Some("false" | "no" | "off" | "0" | "") => false,
                    _ => bail!("Invalid value for {FROZEN} in {}", checkout.display()),
                }
            }
            _ => {}
        }
    }
    state.tags.sort();
    state.tags.dedup();
    Ok(state)
}

/// Whether to leave a checkout alone. On an error the state is unknown: do not change it.
pub fn frozen(checkout: &Path) -> Result<bool> {
    Ok(read(checkout)?.frozen)
}

/// The selection of every collection command. Tags are read only if `--tag` is given,
/// and only for the repositories the other filters leave.
pub fn select(repos: Vec<Repo>, a: &ArgMatches, query: Option<&str>) -> Result<Vec<Repo>> {
    select_with(repos, a, query, |repo, error| {
        Err(error.context(format!("Cannot read the tags of {}", repo.qualified())))
    })
}

pub fn select_with(
    repos: Vec<Repo>,
    a: &ArgMatches,
    query: Option<&str>,
    mut unreadable: impl FnMut(&Repo, anyhow::Error) -> Result<()>,
) -> Result<Vec<Repo>> {
    let repos = layout::matches(repos, a, query);
    let Ok(Some(tags)) = a.try_get_many::<String>("tag") else {
        return Ok(repos);
    };
    let wanted: Vec<_> = tags.collect();
    let states = git::parallel(&repos, 16, |repo| {
        if git::is_mirror(&repo.path) {
            Ok(State::default())
        } else {
            read(&repo.path)
        }
    });
    let mut selected = Vec::new();
    for (repo, state) in repos.into_iter().zip(states) {
        match state {
            Ok(state) if state.tags.iter().any(|tag| wanted.contains(&tag)) => selected.push(repo),
            Ok(_) => {}
            Err(error) => unreadable(&repo, error)?,
        }
    }
    Ok(selected)
}

fn write(checkout: &Path, args: &[&str]) -> Result<()> {
    let status = git::checkout_command(checkout)?
        .args(["config", "--local"])
        .args(args)
        .status()?;
    // Git exits 5 if there was nothing to unset.
    ensure!(
        status.success() || (args[0] == "--unset-all" && status.code() == Some(5)),
        "Could not change the Git configuration in {}",
        checkout.display()
    );
    Ok(())
}

pub fn run(ctx: &Loaded, command: &str, a: &ArgMatches) -> Result<()> {
    let (action, a) = a.subcommand().unwrap_or((command, a));
    let path = match strarg(a, "slug") {
        Some(slug) if action == "show" => layout::locate_named(ctx, slug, true)?.path,
        Some(slug) => layout::locate_to_change(ctx, slug)?.path,
        None => git::current_checkout()?,
    };
    let tag = || strarg(a, "tag").unwrap();
    match action {
        "add" if read(&path)?.tags.iter().any(|t| t == tag()) => {}
        "add" => write(&path, &["--add", TAG, tag()])?,
        "remove" => {
            let pattern = format!("^{}$", tag().replace('.', "[.]"));
            write(&path, &["--unset-all", TAG, &pattern])?;
        }
        "freeze" => write(&path, &["--replace-all", FROZEN, "true"])?,
        "unfreeze" => write(&path, &["--unset-all", FROZEN])?,
        _ => {}
    }
    let state = read(&path)?;
    if output::structured(a) {
        return output::report(
            a,
            json!({"path": path.to_str(), "tags": state.tags, "frozen": state.frozen}),
        );
    }
    println!(
        "{}\n  tags    {}\n  frozen  {}",
        path.display(),
        if state.tags.is_empty() {
            "none".into()
        } else {
            state.tags.join(", ")
        },
        if state.frozen { "yes" } else { "no" }
    );
    Ok(())
}
