use crate::{
    color::Mark,
    config::{Loaded, flag, strarg},
    git,
    layout::{self, Repo},
    output::{self, visible},
    projects::Projects,
    tags, worktrees,
};
use anyhow::{Context, Result, ensure};
use clap::ArgMatches;
use serde_json::{Value, json};

enum Finding {
    Gone,
    Moved { origin: String, destination: String },
}

impl Finding {
    fn report(&self, repo: &Repo) -> Value {
        let mut row = repo.report(&repo.path);
        match self {
            Self::Gone => row["status"] = json!("gone"),
            Self::Moved {
                origin,
                destination,
            } => {
                row["status"] = json!("moved");
                row["origin"] = json!(origin);
                row["destination"] = json!(destination);
            }
        }
        row
    }
}

fn origin(repo: &Repo) -> Result<String> {
    let url = git::checkout_git(&repo.path, &["remote", "get-url", "origin"])
        .context("Cannot read the checkout's origin")?;
    ensure!(!url.chars().any(char::is_control), "Invalid origin URL");
    Ok(url)
}

fn check(ctx: &Loaded, repo: &Repo) -> Result<Option<Finding>> {
    let url = origin(repo)?;
    let remote = layout::resolve_remote(ctx, &url, Some(&repo.forge))?;
    let slug = remote.slug();
    let found = git::remote(&ctx.cfg.forges[&remote.forge], &slug, &url)?;
    ensure!(origin(repo)? == url, "Origin changed during the check");
    let Some(canonical) = found else {
        return Ok(Some(Finding::Gone));
    };
    if slug == canonical {
        return Ok(None);
    }
    let canonical = layout::parse(&format!("{}:{canonical}", remote.forge))?.resolve(ctx)?;
    Ok(
        (remote.identity(ctx) != canonical.identity(ctx)).then(|| Finding::Moved {
            origin: remote.qualified(),
            destination: canonical.qualified(),
        }),
    )
}

pub fn list(ctx: &Loaded, args: &ArgMatches, format: &str) -> Result<()> {
    let repos = layout::scan(ctx)?.repos;
    let projects = Projects::read(&repos);
    let mut complete = true;
    let mut problem = |repo: &Repo, error: anyhow::Error| {
        Mark::Error.labelled(&visible(&repo.qualified()), visible(&format!("{error:#}")));
        complete = false;
    };
    let selected = tags::select_with(repos, args, strarg(args, "query"), |repo, error| {
        problem(repo, error.context("Cannot read tags"));
        Ok(())
    })?;
    let heads = projects.heads(selected, None);
    let with_worktrees = flag(args, "worktrees");
    let mut findings = Vec::new();
    for (head, result) in heads
        .iter()
        .zip(git::pool(&heads, 6, |head| check(ctx, &head.repo)))
    {
        match result {
            Ok(Some(finding)) => findings.push((&head.repo, finding)),
            Ok(None) => {}
            Err(error) => problem(&head.repo, error),
        }
    }
    if let Some(&limit) = args.get_one::<usize>("limit") {
        findings.truncate(limit);
    }
    let mut report = Vec::new();
    for (repo, finding) in findings {
        let trees = if with_worktrees && !projects.is_unregistered(repo) {
            match worktrees::records(&repo.path) {
                Ok(trees) => trees
                    .into_iter()
                    .skip(1)
                    .filter(|tree| !crate::projects::same(&tree.path, &repo.path))
                    .collect(),
                Err(error) => {
                    problem(repo, error);
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        match format {
            "json" | "yaml" => {
                let mut row = finding.report(repo);
                if with_worktrees {
                    row["worktrees"] =
                        Value::Array(trees.iter().map(|tree| tree.report(repo)).collect());
                }
                report.push(row);
            }
            "path" => {
                layout::write_path(&repo.path)?;
                for tree in trees {
                    layout::write_path(&tree.path)?;
                }
            }
            "slug" => {
                println!("{}", repo.qualified());
                for tree in trees {
                    println!("{}", tree.address(repo));
                }
            }
            _ => {
                let summary = match finding {
                    Finding::Gone => "gone".to_owned(),
                    Finding::Moved {
                        origin,
                        destination,
                    } => format!("moved from {origin} to {destination}"),
                };
                println!("{}  {}", visible(&repo.qualified()), summary);
                for tree in trees {
                    println!("  {}", visible(&tree.path.display().to_string()));
                }
            }
        }
    }
    if matches!(format, "json" | "yaml") {
        output::report(args, report)?;
    }
    ensure!(complete, "Could not check every selected origin");
    Ok(())
}
