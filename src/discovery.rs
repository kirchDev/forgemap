use crate::{
    color::{self, Mark},
    config::{Forge, Loaded, flag, strarg},
    git, gitea, layout,
    output::printable,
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

fn api(forge: &Forge, endpoint: &str, option: Option<&str>) -> Result<Vec<u8>> {
    let mut cmd = git::adapter(forge)?;
    // The adapters explicitly set GH_HOST or GITLAB_HOST; glab 1.53
    // rejects host:port in the --hostname option.
    cmd.args(["api", endpoint]).args(option);
    let output = cmd.stdin(Stdio::null()).output()?;
    ensure!(
        output.status.success(),
        "API request failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

/// When the first page names the last one, the rest can load at the same time.
fn github_pages(forge: &Forge, endpoint: &str) -> Result<Vec<Vec<u8>>> {
    let mut first = api(forge, endpoint, Some("--include"))?;
    let end = first
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("Missing API response headers")?;
    let body = first.split_off(end + 4);
    let Some(last) = last_page(&String::from_utf8_lossy(&first))? else {
        // GitHub omits rel="last" when it cannot calculate the total. Keep the
        // original host and filters, and let gh follow the remaining pages.
        let rest = api(forge, &format!("{endpoint}&page=2"), Some("--paginate"))?;
        ensure!(!rest.trim_ascii().is_empty(), "Empty API response");
        return Ok(vec![body, rest]);
    };
    let rest: Vec<_> = (2..=last).collect();
    let mut pages = vec![body];
    for page in git::pool(&rest, 6, |n| {
        api(forge, &format!("{endpoint}&page={n}"), None)
    }) {
        pages.push(page?);
    }
    Ok(pages)
}

fn last_page(headers: &str) -> Result<Option<usize>> {
    let Some(link) = headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("link").then_some(value)
    }) else {
        return Ok(Some(1));
    };
    if link.contains("rel=\"next\"") && !link.contains("rel=\"last\"") {
        return Ok(None);
    }
    link.split(',')
        .find(|part| part.contains("rel=\"last\""))
        .and_then(|part| part.split_once('<')?.1.split_once('>'))
        .and_then(|(target, _)| {
            let url = url::Url::parse(target).ok()?;
            let (_, page) = url.query_pairs().find(|(key, _)| key == "page")?;
            page.parse().ok()
        })
        .map(Some)
        .context("Unexpected API pagination header")
}

/// Whether the forge can list the repositories of an account.
fn lists(forge: &Forge) -> bool {
    matches!(forge.kind.as_str(), "github" | "gitlab" | "gitea")
}

fn list(forge: &Forge, owned: bool, archived: bool) -> Result<Vec<RemoteRepo>> {
    let username = if owned && forge.kind == "gitlab" {
        let user: serde_json::Value = serde_json::from_slice(&api(forge, "user", None)?)?;
        Some(
            user["username"]
                .as_str()
                .context("Missing GitLab username")?
                .to_owned(),
        )
    } else if owned && forge.kind == "gitea" {
        Some(gitea::login(forge)?)
    } else {
        None
    };
    // gh and glab can emit one array per page or a single combined array.
    let bytes = match forge.kind.as_str() {
        "github" => {
            let endpoint = if owned {
                "user/repos?per_page=100&affiliation=owner"
            } else {
                "user/repos?per_page=100"
            };
            github_pages(forge, endpoint)?.concat()
        }
        "gitea" => gitea::repositories(forge)?,
        _ => {
            let mut endpoint = String::from("projects?per_page=100&membership=true");
            if owned {
                // GitLab can count group projects as owned. Still check the namespace below.
                endpoint.push_str("&owned=true");
            }
            if !archived {
                endpoint.push_str("&archived=false");
            }
            api(forge, &endpoint, Some("--paginate"))?
        }
    };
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
            lists(forge),
            "Forge {key} ({}) does not support repository listing",
            forge.kind
        );
    }
    let tty =
        (crate::output::input_allowed() && io::stdin().is_terminal()) && io::stderr().is_terminal();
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

    let mut seen: HashSet<_> = layout::scan_for(ctx, selected)?
        .repos
        .into_iter()
        .map(|r| r.identity(ctx))
        .collect();
    let namespaces: Vec<_> = args
        .get_many::<String>("namespace")
        .into_iter()
        .flatten()
        .collect();
    let mut repos = Vec::new();
    let mut incomplete = false;
    let mut forks = HashSet::new();
    for (key, forge) in &ctx.cfg.forges {
        if selected.is_some_and(|f| f != key) || !lists(forge) {
            continue;
        }
        if tty {
            eprint!("Loading repositories from {key}…");
        }
        let entries = list(forge, flag(args, "owned"), flag(args, "archived"));
        if tty {
            eprint!("\r\x1b[2K");
        }
        let entries = match entries {
            Ok(entries) => entries,
            Err(error) => {
                let login = match forge.kind.as_str() {
                    "github" => "gh auth login --hostname",
                    "gitea" => "gt auth login --host",
                    _ => "glab auth login --hostname",
                };
                let message = format!(
                    "Cannot list {key}: {error:#}. Check access with {login} {}",
                    forge.host
                );
                if selected.is_some() {
                    bail!(message)
                }
                Mark::Warning.labelled("Warning:", message);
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
                    let path = &item.slug;
                    let message =
                        format!("{key} returned an unsupported repository path: {path:?}");
                    Mark::Warning.labelled("Warning:", message);
                    incomplete = true;
                    continue;
                }
            };
            if (!namespaces.is_empty()
                && !namespaces
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(&repo.owner)))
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
                let name = printable(&repo.qualified());
                Mark::Warning.say(format!("Skipping {name}: {error}"));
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

pub fn choose(
    repos: &[layout::Repo],
    forks: &HashSet<String>,
    all: bool,
    yes: bool,
) -> Result<Vec<String>> {
    Mark::Info.say(format!("{} uncloned repositories", repos.len()));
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
            eprintln!("  {}", printable(label));
        }
        let confirmed = yes
            || dialoguer::Confirm::with_theme(&*color::theme())
                .with_prompt(format!("Clone {} repositories?", slugs.len()))
                .default(false)
                .interact()?;
        return Ok(if confirmed { slugs } else { Vec::new() });
    }

    let picked = dialoguer::MultiSelect::with_theme(&*color::multi_select_theme())
        .with_prompt("Select repositories (Space to toggle, Enter to clone)")
        .items(&labels)
        .interact_opt()?
        .unwrap_or_default();
    Ok(picked.into_iter().map(|i| slugs[i].clone()).collect())
}
