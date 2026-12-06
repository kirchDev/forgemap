use crate::{
    config::{Forge, Loaded, flag, strarg},
    git, layout,
};
use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use serde::Deserialize;
use std::{
    collections::HashSet,
    io::{self, IsTerminal},
    process::Stdio,
};

#[derive(Deserialize)]
struct RemoteRepo {
    #[serde(rename = "full_name", alias = "path_with_namespace")]
    slug: String,
    archived: bool,
    #[serde(default)]
    fork: bool,
    forked_from_project: Option<serde::de::IgnoredAny>,
    // GitLab still exposes this field on a fork with an inaccessible upstream.
    mr_default_target_self: Option<bool>,
}

fn api(forge: &Forge, endpoint: &str, paginate: bool) -> Result<Vec<u8>> {
    let mut cmd = git::adapter(forge)?;
    // The adapters explicitly set GH_HOST or GITLAB_HOST; glab 1.53
    // rejects host:port in the --hostname option.
    cmd.args(["api", endpoint]);
    if paginate {
        cmd.arg("--paginate");
    }
    let output = cmd.stdin(Stdio::null()).output()?;
    ensure!(
        output.status.success(),
        "API request failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

fn list(forge: &Forge, owned: bool) -> Result<Vec<RemoteRepo>> {
    let endpoint = match (forge.kind.as_str(), owned) {
        ("github", true) => "user/repos?per_page=100&affiliation=owner",
        ("github", false) => "user/repos?per_page=100",
        _ => "projects?per_page=100&membership=true",
    };
    let username = if owned && forge.kind == "gitlab" {
        let user: serde_json::Value = serde_json::from_slice(&api(forge, "user", false)?)?;
        Some(
            user["username"]
                .as_str()
                .context("Missing GitLab username")?
                .to_owned(),
        )
    } else {
        None
    };
    // CLI versions can emit one array per page or a single combined array.
    let bytes = api(forge, endpoint, true)?;
    ensure!(!bytes.trim_ascii().is_empty(), "Empty API response");
    let mut repos = Vec::new();
    for page in serde_json::Deserializer::from_slice(&bytes).into_iter::<Vec<RemoteRepo>>() {
        repos.extend(page?.into_iter().filter(|r| {
            username.as_ref().is_none_or(|name| {
                r.slug
                    .rsplit_once('/')
                    .is_some_and(|(owner, _)| owner.eq_ignore_ascii_case(name))
            })
        }));
    }
    Ok(repos)
}

pub fn select(ctx: &Loaded, args: &ArgMatches) -> Result<(Vec<String>, bool)> {
    let selected = strarg(args, "forge");
    if let Some(key) = selected {
        let forge = ctx
            .cfg
            .forges
            .get(key)
            .with_context(|| format!("Unknown forge {key}"))?;
        ensure!(
            matches!(forge.kind.as_str(), "github" | "gitlab"),
            "Forge {key} ({}) does not support repository listing",
            forge.kind
        );
    }
    let tty = io::stdin().is_terminal() && io::stderr().is_terminal();
    let all = flag(args, "all");
    if all {
        ensure!(
            tty || flag(args, "yes"),
            "Refusing to clone without --yes: nobody to confirm."
        );
    } else if !flag(args, "list") {
        ensure!(
            tty,
            "Pass a slug or --all --yes when no terminal is available."
        );
    }

    let mut seen: HashSet<_> = layout::scan(ctx)?
        .repos
        .into_iter()
        .map(|r| r.identity(ctx))
        .collect();
    let mut repos = Vec::new();
    let mut incomplete = false;
    let mut forks = HashSet::new();
    for (key, forge) in &ctx.cfg.forges {
        if selected.is_some_and(|f| f != key) || !matches!(forge.kind.as_str(), "github" | "gitlab")
        {
            continue;
        }
        let entries = match list(forge, flag(args, "owned")) {
            Ok(entries) => entries,
            Err(error) => {
                let cli = if forge.kind == "github" { "gh" } else { "glab" };
                let message = format!(
                    "Cannot list {key}: {error:#}. Check access with {cli} auth login --hostname {}",
                    forge.host
                );
                if selected.is_some() {
                    bail!(message)
                }
                eprintln!("Warning: {message}");
                incomplete = true;
                continue;
            }
        };
        for item in entries {
            let fork = item.fork
                || item.forked_from_project.is_some()
                || item.mr_default_target_self.is_some();
            if (item.archived && !flag(args, "archived")) || (fork && flag(args, "no-forks")) {
                continue;
            }
            let qualified = format!("{key}:{}", item.slug);
            let resolved = layout::parse(&qualified).and_then(|slug| slug.resolve(ctx));
            let repo = match resolved {
                Ok(repo) if repo.slug() == item.slug => repo,
                _ => {
                    eprintln!(
                        "Warning: {key} returned an unsupported repository path: {:?}",
                        item.slug
                    );
                    incomplete = true;
                    continue;
                }
            };
            if strarg(args, "namespace").is_some_and(|n| !n.eq_ignore_ascii_case(&repo.owner))
                || !seen.insert(repo.identity(ctx))
            {
                continue;
            }
            if fork {
                forks.insert(qualified);
            }
            repos.push(repo);
        }
    }
    if let Some(term) = strarg(args, "filter") {
        repos = layout::rank(repos, term);
    }
    if flag(args, "list") {
        repos.retain(|repo| {
            let check = layout::check_clone_destination(ctx, repo).and_then(|()| {
                ensure!(!repo.path.try_exists()?, "Destination is occupied");
                Ok(())
            });
            if let Err(error) = check {
                eprintln!("Skipping {}: {error}", repo.qualified());
                return false;
            }
            true
        });
        return Ok((
            repos.iter().map(layout::Repo::qualified).collect(),
            incomplete,
        ));
    }
    Ok((choose(&repos, &forks, all, flag(args, "yes"))?, incomplete))
}

fn choose(
    repos: &[layout::Repo],
    forks: &HashSet<String>,
    all: bool,
    yes: bool,
) -> Result<Vec<String>> {
    eprintln!("{} uncloned repositories", repos.len());
    let slugs: Vec<_> = repos.iter().map(layout::Repo::qualified).collect();
    if slugs.is_empty() {
        return Ok(slugs);
    }
    let labels: Vec<_> = slugs
        .iter()
        .map(|slug| {
            if forks.contains(slug) {
                format!("{slug} (fork)")
            } else {
                slug.clone()
            }
        })
        .collect();
    if all {
        for label in &labels {
            eprintln!("  {label}");
        }
        let confirmed = yes
            || dialoguer::Confirm::new()
                .with_prompt(format!("Clone {} repositories?", slugs.len()))
                .default(false)
                .interact()?;
        return Ok(if confirmed { slugs } else { Vec::new() });
    }

    let picked = dialoguer::MultiSelect::new()
        .with_prompt("Select repositories (Space to toggle, Enter to clone)")
        .items(&labels)
        .interact_opt()?
        .unwrap_or_default();
    Ok(picked.into_iter().map(|i| slugs[i].clone()).collect())
}
