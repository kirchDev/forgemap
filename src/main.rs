// Second measurement only, never to be merged: this line selects the Rust jobs.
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
use color::Mark;
use config::{Loaded, flag, strarg};
fn run() -> Result<()> {
    let args: Vec<_> = std::env::args_os().collect();
    let m = cli::command()
        .try_get_matches_from(&args)
        .unwrap_or_else(|error| color::exit(&error, &args));
    color::choose(strarg(&m, "color"));
    let (cmd, a) = m.subcommand().unwrap();
    if let Ok(Some(parent)) = a.try_get_one("parent") {
        platform::end_with(*parent);
    }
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
        "grep" => {
            let code = grep::run(a);
            update_check::after_run();
            std::process::exit(code)
        }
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
        "self-update" => std::process::exit(self_update::run(a)?),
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
fn main() {
    clap_complete::CompleteEnv::with_factory(completion::command)
        .var(shell::COMPLETE_ENV)
        .complete();
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == update_check::WORKER) {
        if let Some(ticket) = args.next().and_then(|s| s.into_string().ok()) {
            update_check::refresh(&ticket);
        }
        return;
    }
    let result = run();
    update_check::after_run();
    if let Err(err) = result {
        Mark::Error.labelled("error:", format!("{err:#}"));
        std::process::exit(1)
    }
    if layout::incomplete() {
        std::process::exit(1)
    }
}
