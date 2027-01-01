mod agents;
mod backup;
mod cli;
mod completion;
mod create;
use forgemap::{address, color, config};
mod delete;
mod discovery;
mod exec;
mod fork;
mod git;
mod gitea;
mod gone;
mod grep;
mod hooks;
mod import;
mod inspect;
mod install;
use forgemap::{layout, output, platform};
mod mcp;
mod moves;
mod open;
mod profile;
mod projects;
mod release;
mod self_update;
#[cfg(test)]
mod self_update_tests;
mod shell;
mod stats;
mod t3;
mod tags;
mod tree;
mod update_check;
mod update_files;
mod version;
mod worktrees;
#[cfg(not(test))]
const VERSION: &str = env!("FORGEMAP_VERSION");
/// Unit tests act as a release build: a dev stamp blocks every update path.
#[cfg(test)]
const VERSION: &str = "1.0.0";
use anyhow::{Result, bail};
use clap::{ArgMatches, ColorChoice};
use color::Mark;
use config::{Loaded, flag, strarg};
use std::process::ExitCode;
use zunder::{Globals, Outcome};

fn dispatch(m: &ArgMatches) -> Result<()> {
    let (cmd, a) = m.subcommand().unwrap();
    match cmd {
        "profile" => profile::run(&Loaded::load(a)?, a),
        "forge" => {
            let (action, a) = a.subcommand().unwrap();
            config::edit(action, a)
        }
        "delete" => delete::delete(&profile::load(a)?, a),
        "cleanup" => delete::cleanup(&profile::load(a)?, a),
        "move" => moves::run(&profile::load(a)?, a),
        "import" => import::run(a),
        "backup" => backup::backup(&profile::load(a)?, a),
        "restore" => backup::restore(&profile::load(a)?, a),
        "create" => create::run(&profile::load(a)?, a),
        "fork" => fork::run(&profile::load(a)?, a),
        "clone" => git::clone_repos(&profile::load(a)?, a),
        "status" if flag(a, "worktrees") => worktrees::collection(&profile::load(a)?, a, "status"),
        "status" => git::statuses(&profile::load(a)?, a),
        "tag" | "freeze" | "unfreeze" => tags::run(&profile::load(a)?, cmd, a),
        "stats" => stats::run(&profile::load(a)?, a),
        "exec" => exec::exec(&profile::load(a)?, a),
        "sync" => git::sync(&profile::load(a)?, a),
        "validate" => inspect::validate(&Loaded::load(a)?, a),
        "info" => inspect::info(a),
        "config" => config::command(a),
        "cd" if output::structured(a) => {
            let ctx = profile::load(a)?;
            if let Some(slug) = strarg(a, "slug") {
                output::path(a, &worktrees::path(&ctx, slug)?)
            } else {
                worktrees::collection(&ctx, a, "pick")
            }
        }
        "cd" => bail!("Source the shell wrapper: eval \"$(forgemap shell-init)\""),
        "pick" if flag(a, "worktrees") => worktrees::collection(&profile::load(a)?, a, "pick"),
        "pick" => {
            let ctx = profile::load(a)?;
            let rows = layout::candidates(&ctx, strarg(a, "query"))?;
            output::path(a, &layout::pick(&ctx, &rows)?.path)
        }
        "worktree" => worktrees::run(&profile::load(a)?, a),
        "open" => open::run(&profile::load(a)?, a),
        "completion" | "shell-init" => shell::run(cmd, a),
        "mcp" => mcp::run(a),
        "list" => projects::list(&profile::load(a)?, a),
        "path" if flag(a, "cloned") => output::path(
            a,
            &worktrees::path(&profile::load(a)?, strarg(a, "slug").unwrap())?,
        ),
        "path" => output::path(
            a,
            &layout::locate_named(
                &profile::load(a)?,
                strarg(a, "slug").unwrap(),
                flag(a, "cloned"),
            )?
            .path,
        ),
        _ => bail!("Unknown command"),
    }
}
fn run(matches: ArgMatches, globals: &Globals) -> Outcome {
    color::choose(match globals.color {
        ColorChoice::Always => Some("always"),
        ColorChoice::Never => Some("never"),
        ColorChoice::Auto => None,
    });
    output::configure(&matches, globals);
    let (name, args) = matches.subcommand().unwrap();
    if let Ok(Some(parent)) = args.try_get_one("parent") {
        platform::end_with(*parent);
    }
    let result = match name {
        "self-update" => self_update::run(args),
        "grep" => grep::run(args),
        _ => dispatch(&matches).map(|()| i32::from(layout::incomplete())),
    };
    if name != "self-update" {
        update_check::after_run(name, args);
    }
    let code = match result {
        Ok(code) => code,
        Err(err) => {
            let v1_error = output::diagnostic(&err);
            if !v1_error {
                Mark::Error.labelled("error:", format!("{err:#}"));
            }
            if v1_error || name == "grep" { 2 } else { 1 }
        }
    };
    match code {
        0 => Outcome::Success(String::new()),
        1 => Outcome::Finding(String::new()),
        2 => Outcome::Error(String::new()),
        // A package manager's own exit code belongs to its caller.
        code => std::process::exit(code),
    }
}

fn main() -> ExitCode {
    clap_complete::CompleteEnv::with_factory(completion::command)
        .var(shell::COMPLETE_ENV)
        .complete();
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    if first.as_deref() == Some(std::ffi::OsStr::new("__install-receipt")) {
        return match (args.next(), args.next(), args.next()) {
            (Some(assets), Some(dir), None) => {
                match self_update::installer_receipt(assets.as_ref(), dir.as_ref()) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => {
                        eprintln!("{error:#}");
                        ExitCode::FAILURE
                    }
                }
            }
            _ => ExitCode::FAILURE,
        };
    }
    if first.is_some_and(|a| a == update_check::WORKER) {
        if let Some(ticket) = args.next().and_then(|s| s.into_string().ok()) {
            update_check::refresh(&ticket);
        }
        return ExitCode::SUCCESS;
    }
    cli::app(run)
        .on_parse_error(|error| color::exit(&error, &std::env::args_os().collect::<Vec<_>>()))
        .run()
}
