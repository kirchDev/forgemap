use crate::{
    color::Mark,
    config::{Forge, Loaded, strarg},
    create::{api, body, decode, encoded, response},
    git, gitea,
    hooks::Hooks,
    layout::{self, Repo},
    output::printable,
};
use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use serde_json::Value;
use std::{
    io,
    time::{Duration, Instant},
};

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

fn owned_by(slug: &str, user: &str) -> bool {
    slug.rsplit_once('/')
        .is_some_and(|(owner, _)| owner.eq_ignore_ascii_case(user))
}

/// A transferred fork keeps its parent, and its old address redirects to it.
fn is_fork(repo: &Value, source: u64, user: &str) -> Result<bool> {
    Ok(repo["parent"]["id"].as_u64() == Some(source) && owned_by(remote_slug(repo)?, user))
}

/// GitHub allows one fork per account and returns it when asked for another.
/// Only a name taken by another repository needs a search, because GitHub
/// would create a missing fork under a different name.
fn github_fork(
    forge: &Forge,
    source: u64,
    original: &Repo,
    user: &str,
    expected: &str,
) -> Result<Option<Value>> {
    let Some(repo) = lookup(forge, &endpoint(forge, expected))? else {
        return Ok(None);
    };
    if is_fork(&repo, source, user)? {
        return Ok(Some(repo));
    }
    // A former name redirects to the renamed or transferred repository and is free.
    if !remote_slug(&repo)?.eq_ignore_ascii_case(expected) {
        return Ok(None);
    }
    let mut search = api(forge, "graphql")?;
    search.args([
        "-f",
        "query=query($owner:String!,$name:String!){repository(owner:$owner,name:$name){\
         forks(first:100,affiliations:[OWNER]){nodes{nameWithOwner}}}}",
        "-f",
        &format!("owner={}", original.owner),
        "-f",
        &format!("name={}", original.name),
    ]);
    let found = response(search).context("Cannot search for your fork")?;
    let forks = found["data"]["repository"]["forks"]["nodes"]
        .as_array()
        .context("Invalid GitHub fork list")?;
    for slug in forks.iter().filter_map(|f| f["nameWithOwner"].as_str()) {
        if owned_by(slug, user)
            && let Some(fork) = lookup(forge, &endpoint(forge, slug))?
            && is_fork(&fork, source, user)?
        {
            return Ok(Some(fork));
        }
    }
    bail!(
        "{expected} already exists and is not a fork of {}",
        original.qualified()
    )
}

fn gitlab_fork(forge: &Forge, source: u64, user: &str, expected: &str) -> Result<Option<Value>> {
    let mut list = api(
        forge,
        &format!("projects/{source}/forks?owned=true&per_page=100"),
    )?;
    list.arg("--paginate");
    let bytes = body(git::network(&mut list)?).context("Cannot list your forks")?;
    ensure!(!bytes.trim_ascii().is_empty(), "Empty GitLab fork list");
    let mut own = Vec::new();
    // glab versions can emit one array per page or a single combined array.
    for page in serde_json::Deserializer::from_slice(&bytes).into_iter::<Vec<Value>>() {
        for fork in page? {
            // A deleted project stays in the list, read-only, until GitLab removes it.
            let deleted = ["marked_for_deletion_on", "marked_for_deletion_at"]
                .iter()
                .any(|field| !fork[field].is_null());
            // Owned projects include those of groups.
            if !deleted && owned_by(remote_slug(&fork)?, user) {
                own.push(fork);
            }
        }
    }
    Ok(own.into_iter().min_by_key(|fork| {
        !remote_slug(fork).is_ok_and(|slug| slug.eq_ignore_ascii_case(expected))
    }))
}

/// A request that timed out may still have reached the forge.
fn request_failed(error: anyhow::Error, original: &str, address: &str) -> anyhow::Error {
    let timed_out = error
        .root_cause()
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::TimedOut);
    error.context(if timed_out {
        format!("The fork of {original} may exist. To continue, run forgemap fork {address}")
    } else {
        format!("Could not fork {original}")
    })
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

fn set_upstream(ctx: &Loaded, fork: &Repo, original: &Repo, new_clone: bool) -> Result<()> {
    // gh and glab can add the remote themselves when they clone a fork, but
    // without the SSH account of origin.
    let exists = has_upstream(ctx, fork, original)?;
    if exists && !new_clone {
        return Ok(());
    }
    // The stored value, since get-url expands insteadOf rules.
    let origin = git::checkout_git(&fork.path, &["config", "--get", "remote.origin.url"])?;
    let url = upstream_url(&origin, &fork.slug(), &original.slug())
        .context("Cannot derive the upstream address from origin")?;
    let action = if exists { "set-url" } else { "add" };
    git::checkout_git(&fork.path, &["remote", action, "upstream", &url])?;
    Ok(())
}

pub fn run(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let input = strarg(a, "slug").unwrap();
    let parsed = layout::parse(input)?;
    let requested = parsed.resolve(ctx)?;
    let hooks = Hooks::load(ctx, a)?;
    let alias = &requested.forge;
    let forge = &ctx.cfg.forges[alias];
    let (login, fork_path) = match forge.kind.as_str() {
        "github" => ("login", "forks"),
        "gitlab" => ("username", "fork"),
        // gt has commands of its own for both.
        "gitea" => ("", ""),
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

    let gitea = forge.kind == "gitea";
    let source = if gitea {
        gitea::view(forge, &requested.slug())
            .and_then(|repo| repo.context("The repository does not exist"))
    } else {
        api(forge, &endpoint(forge, &requested.slug())).and_then(response)
    }
    .with_context(|| format!("Cannot look up {}", requested.qualified()))?;
    let source_id = source["id"].as_u64().context("Missing repository ID")?;
    let original = layout::parse(&format!("{alias}:{}", remote_slug(&source)?))?.resolve(ctx)?;
    let user = if gitea {
        gitea::login(forge)
    } else {
        api(forge, "user").and_then(response).and_then(|account| {
            let name = account[login].as_str().context("Missing account name")?;
            Ok(name.to_owned())
        })
    }
    .context("Cannot look up your account")?;
    let user = user.as_str();
    ensure!(
        !original.owner.eq_ignore_ascii_case(user),
        "{} is already in your namespace. Run forgemap clone {}",
        original.qualified(),
        address(&original)
    );

    let expected = format!("{user}/{}", original.name);
    let existing = match forge.kind.as_str() {
        "github" => github_fork(forge, source_id, &original, user, &expected)?,
        // gt returns an existing fork when asked for another.
        "gitea" => None,
        _ => gitlab_fork(forge, source_id, user, &expected)?,
    };
    let target = match &existing {
        Some(fork) => remote_slug(fork)?,
        None => &expected,
    };
    check_local(ctx, &resolve(ctx, alias, target)?, &original)?;
    let created = existing.is_none();
    let fork = match existing {
        Some(fork) => fork,
        None if gitea => gitea::fork(forge, &original.slug())
            .map_err(|e| request_failed(e, &original.qualified(), &address(&original)))?,
        None => {
            let mut create = api(
                forge,
                &format!("{}/{fork_path}", endpoint(forge, &original.slug())),
            )?;
            create.args(["--method", "POST"]);
            response(create)
                .map_err(|e| request_failed(e, &original.qualified(), &address(&original)))?
        }
    };
    ensure!(
        !gitea || is_fork(&fork, source_id, user)?,
        "Gitea returned {}, which is not a fork of {} in your namespace",
        printable(remote_slug(&fork)?),
        original.qualified()
    );
    let slug = remote_slug(&fork)?;
    let fork = resolve(ctx, alias, slug)?;
    let line = format!("Fork of {}: {}", original.qualified(), fork.qualified());
    Mark::Success.say(printable(&line));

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
            is_fork(&repo, source_id, user)?,
            "GitHub returned {}, which is not a fork of {} in your namespace",
            fork.qualified(),
            original.qualified()
        );
    }
    // Gitea answers after it has copied the repository.
    if !gitea {
        wait_until_available(forge, slug, deadline).with_context(retry)?;
    }
    let cloned = git::clone_one(
        ctx,
        &address(&fork),
        a,
        git::CloneMode::Single,
        git::CloneIo::Terminal,
    )
    .with_context(retry)?;
    set_upstream(ctx, &cloned.repo, &original, cloned.created).with_context(retry)?;
    hooks.run(ctx, &cloned)?;
    crate::t3::register(ctx, std::iter::once(cloned.repo.path.as_path()));
    crate::output::path(a, &cloned.repo.path)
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
    fn only_a_timed_out_request_asks_for_a_retry() {
        let timeout = anyhow::Error::from(io::Error::from(io::ErrorKind::TimedOut));
        let error = request_failed(timeout.context("API"), "hub:a/tool", "git@work:a/tool.git");
        assert!(
            error
                .to_string()
                .contains("run forgemap fork git@work:a/tool.git")
        );
        let error = request_failed(anyhow::anyhow!("denied"), "hub:a/tool", "hub:a/tool");
        assert_eq!(error.to_string(), "Could not fork hub:a/tool");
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
