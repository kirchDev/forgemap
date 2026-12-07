use crate::{
    config::{Forge, Loaded, strarg},
    create::{api, decode, encoded, response},
    git,
    layout::{self, Repo},
};
use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use serde_json::Value;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(120);

fn endpoint(forge: &Forge, slug: &str) -> String {
    if forge.kind == "github" {
        format!("repos/{slug}")
    } else {
        format!("projects/{}", encoded(slug))
    }
}

/// `None` if the repository does not exist or has no Git content yet.
fn lookup(forge: &Forge, endpoint: &str) -> Result<Option<Value>> {
    let out = git::network(&mut api(forge, endpoint)?)?;
    let error = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() && (error.contains("HTTP 404") || error.contains("HTTP 409")) {
        return Ok(None);
    }
    decode(out).map(Some)
}

fn poll<T>(deadline: Instant, mut check: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    loop {
        if let Some(value) = check()? {
            return Ok(value);
        }
        ensure!(
            Instant::now() < deadline,
            "The fork did not become available within {} seconds",
            WAIT.as_secs()
        );
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn resolve(ctx: &Loaded, alias: &str, slug: &str) -> Result<Repo> {
    layout::parse(&format!("{alias}:{slug}"))?
        .resolve(ctx)?
        .with_local_spelling(ctx)
}

fn remote_slug(repo: &Value) -> Result<&str> {
    repo["full_name"]
        .as_str()
        .or(repo["path_with_namespace"].as_str())
        .context("Missing repository path in the API response")
}

fn is_github_fork(repo: &Value, source: u64) -> bool {
    repo["parent"]["id"].as_u64() == Some(source)
}

/// GitHub allows one fork per account and returns it when asked for another.
/// Only a name taken by another repository has to be caught here, because
/// GitHub would then create the fork under a different name.
fn github_fork(forge: &Forge, source: u64, expected: &str) -> Result<Option<Value>> {
    let Some(repo) = lookup(forge, &endpoint(forge, expected))? else {
        return Ok(None);
    };
    if is_github_fork(&repo, source) {
        return Ok(Some(repo));
    }
    // A former name redirects to the renamed repository and is free.
    ensure!(
        !remote_slug(&repo)?.eq_ignore_ascii_case(expected),
        "{expected} already exists and is not a fork of the requested repository"
    );
    Ok(None)
}

fn gitlab_fork(forge: &Forge, source: u64, expected: &str) -> Result<Option<Value>> {
    let (user, _) = expected.rsplit_once('/').unwrap();
    let forks = response(api(
        forge,
        &format!("projects/{source}/forks?owned=true&per_page=100"),
    )?)?;
    let mut own = Vec::new();
    for fork in forks.as_array().context("Invalid GitLab fork list")? {
        let slug = remote_slug(fork)?;
        // Owned projects include those of groups.
        if slug
            .rsplit_once('/')
            .is_some_and(|(owner, _)| owner.eq_ignore_ascii_case(user))
        {
            own.push((!slug.eq_ignore_ascii_case(expected), fork));
        }
    }
    Ok(own
        .into_iter()
        .min_by_key(|(renamed, _)| *renamed)
        .map(|(_, fork)| fork.clone()))
}

fn wait_until_available(forge: &Forge, slug: &str, deadline: Instant) -> Result<()> {
    let project = endpoint(forge, slug);
    poll(deadline, || {
        if forge.kind == "github" {
            let commits = lookup(forge, &format!("{project}/commits?per_page=1"))?;
            return Ok(commits.map(|_| ()));
        }
        let Some(project) = lookup(forge, &project)? else {
            return Ok(None);
        };
        match project["import_status"].as_str() {
            Some("finished" | "none") => Ok(Some(())),
            Some("scheduled" | "started" | "created") => Ok(None),
            status => bail!(
                "GitLab could not copy the repository (status {})",
                status.unwrap_or("unknown")
            ),
        }
    })
}

/// Whether `upstream` is set. A remote that points elsewhere is an error.
fn has_upstream(ctx: &Loaded, fork: &Repo, original: &Repo) -> Result<bool> {
    let remotes = git::checkout_git(&fork.path, &["remote"])?;
    if !remotes.lines().any(|name| name == "upstream") {
        return Ok(false);
    }
    let url = git::checkout_git(&fork.path, &["remote", "get-url", "upstream"])?;
    ensure!(
        layout::resolve_remote(ctx, &url, Some(&original.forge))
            .is_ok_and(|remote| remote.identity(ctx) == original.identity(ctx)),
        "Remote upstream at {} does not point to {}",
        fork.path.display(),
        original.qualified()
    );
    Ok(true)
}

/// Find local conflicts before anything changes on the forge.
fn check_local(ctx: &Loaded, fork: &Repo, original: &Repo) -> Result<()> {
    layout::check_clone_destination(ctx, fork)?;
    if fork.path.try_exists()? {
        git::verify_clone_path(ctx, fork)?;
        has_upstream(ctx, fork, original)?;
    }
    Ok(())
}

/// The original's address with the protocol, host and account of the fork's.
fn upstream_url(origin: &str, fork: &str, original: &str) -> Option<String> {
    let base = origin.trim_end_matches('/');
    let base = base.strip_suffix(".git").unwrap_or(base);
    let (prefix, slug) = base.split_at_checked(base.len().checked_sub(fork.len())?)?;
    slug.eq_ignore_ascii_case(fork)
        .then(|| format!("{prefix}{original}.git"))
}

fn add_upstream(ctx: &Loaded, fork: &Repo, original: &Repo) -> Result<()> {
    // gh and glab can add the remote themselves when they clone a fork.
    if has_upstream(ctx, fork, original)? {
        return Ok(());
    }
    // The stored value, since get-url expands insteadOf rules.
    let origin = git::checkout_git(&fork.path, &["config", "--get", "remote.origin.url"])?;
    let url = upstream_url(&origin, &fork.slug(), &original.slug())
        .context("Cannot derive the upstream address from origin")?;
    git::checkout_git(&fork.path, &["remote", "add", "upstream", &url])?;
    Ok(())
}

pub fn run(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let input = strarg(a, "slug").unwrap();
    let parsed = layout::parse(input)?;
    let requested = parsed.resolve(ctx)?;
    let alias = &requested.forge;
    let forge = &ctx.cfg.forges[alias];
    let (login, fork_path) = match forge.kind.as_str() {
        "github" => ("login", "forks"),
        "gitlab" => ("username", "fork"),
        _ => bail!("Fork is unsupported for forge type {}", forge.kind),
    };
    // Keep the SSH account the user chose for the clone and for a retry.
    let ssh_prefix = parsed
        .ssh_alias(forge)
        .filter(|_| parsed.alias.as_ref() != Some(alias))
        .map(|_| git::alias_prefix(input))
        .transpose()?;
    let address = |repo: &Repo| match &ssh_prefix {
        Some(prefix) => format!("{prefix}{}.git", repo.slug()),
        None => repo.qualified(),
    };

    let source = response(api(forge, &endpoint(forge, &requested.slug()))?)
        .with_context(|| format!("Cannot look up {}", requested.qualified()))?;
    let source_id = source["id"].as_u64().context("Missing repository ID")?;
    let original = layout::parse(&format!("{alias}:{}", remote_slug(&source)?))?.resolve(ctx)?;
    let account = response(api(forge, "user")?).context("Cannot look up your account")?;
    let user = account[login].as_str().context("Missing account name")?;
    ensure!(
        !original.owner.eq_ignore_ascii_case(user),
        "{} is already in your namespace. Run forgemap clone {}",
        original.qualified(),
        address(&original)
    );

    let expected = format!("{user}/{}", original.name);
    let existing = if forge.kind == "github" {
        github_fork(forge, source_id, &expected)?
    } else {
        gitlab_fork(forge, source_id, &expected)?
    };
    let target = match &existing {
        Some(fork) => remote_slug(fork)?,
        None => &expected,
    };
    check_local(ctx, &resolve(ctx, alias, target)?, &original)?;
    let created = existing.is_none();
    let fork = match existing {
        Some(fork) => fork,
        None => {
            let mut create = api(
                forge,
                &format!("{}/{fork_path}", endpoint(forge, &original.slug())),
            )?;
            create.args(["--method", "POST"]);
            response(create).with_context(|| format!("Could not fork {}", original.qualified()))?
        }
    };
    let slug = remote_slug(&fork)?;
    let fork = resolve(ctx, alias, slug)?;
    eprintln!("Fork of {}: {}", original.qualified(), fork.qualified());

    let retry = || {
        format!(
            "{} stays on the forge. To finish, run forgemap fork {}",
            fork.qualified(),
            address(&original)
        )
    };
    let deadline = Instant::now() + WAIT;
    if created && forge.kind == "github" {
        let repo = poll(deadline, || lookup(forge, &endpoint(forge, slug))).with_context(retry)?;
        ensure!(
            is_github_fork(&repo, source_id),
            "Your fork {} belongs to another repository than {}",
            fork.qualified(),
            original.qualified()
        );
    }
    wait_until_available(forge, slug, deadline).with_context(retry)?;
    let cloned = git::clone_one(
        ctx,
        &address(&fork),
        a,
        git::CloneMode::Single,
        git::CloneIo::Terminal,
    )
    .with_context(retry)?;
    add_upstream(ctx, &cloned, &original).with_context(retry)?;
    crate::output::path(a, &cloned.path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_ends_at_the_deadline() {
        let mut checks = 0;
        let result = poll(Instant::now(), || {
            checks += 1;
            Ok(None::<()>)
        });
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("within 120 seconds")
        );
        assert_eq!(checks, 1);
    }

    #[test]
    fn upstream_keeps_the_transport_of_origin() {
        for (origin, expected) in [
            (
                "https://host:8443/me/tool.git",
                "https://host:8443/a/b/tool.git",
            ),
            ("git@work:Me/Tool.git", "git@work:a/b/tool.git"),
            (
                "ssh://git@host:22/me/tool/",
                "ssh://git@host:22/a/b/tool.git",
            ),
        ] {
            assert_eq!(
                upstream_url(origin, "me/tool", "a/b/tool").as_deref(),
                Some(expected)
            );
        }
        assert_eq!(upstream_url("tool", "me/tool", "a/b/tool"), None);
    }
}
