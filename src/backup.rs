use crate::{
    color::Mark,
    config::{Forge, Loaded, bitbucket_host, flag},
    discovery, git,
    layout::{self, Repo},
    output::printable,
    platform,
};
use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

const VERSION: u64 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    host: String,
    namespace: String,
    name: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Backup {
    version: u64,
    repositories: Vec<Entry>,
}

/// The forge's hostname, with a port only where it differs from the HTTPS default.
fn web_host(forge: &Forge) -> Result<String> {
    let url = url::Url::parse(&format!("https://{}", forge.host)).context("Invalid forge host")?;
    let host = url.host_str().context("Missing forge hostname")?;
    Ok(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.into(),
    })
}

impl Entry {
    /// Apply the slug rules of one forge. The names must survive them unchanged.
    fn resolve_in(&self, ctx: &Loaded, alias: &str) -> Result<Repo> {
        let path = format!("{}/{}", self.namespace, self.name);
        // A folder named .git would hide its neighbours from the layout scan, and
        // gh, glab and gt would read a leading dash as an option.
        ensure!(
            !path.starts_with('-') && !path.split('/').any(|s| s.eq_ignore_ascii_case(".git")),
            "Invalid repository path"
        );
        let repo = layout::parse(&format!("{alias}:{path}"))?.resolve(ctx)?;
        ensure!(
            repo.forge == alias && repo.owner == self.namespace && repo.name == self.name,
            "Invalid repository path"
        );
        Ok(repo)
    }

    /// The repository in every forge for this host.
    fn eligible(&self, ctx: &Loaded) -> Result<Vec<Repo>> {
        let mut eligible = Vec::new();
        let mut error = None;
        let on = |forge: &Forge, name: &str| {
            web_host(forge).is_ok_and(|host| host.eq_ignore_ascii_case(name))
        };
        let exact = ctx.cfg.forges.values().any(|forge| on(forge, &self.host));
        let host = if exact {
            &self.host
        } else {
            bitbucket_host(&self.host)
        };
        for (alias, forge) in &ctx.cfg.forges {
            if !on(forge, host) {
                continue;
            }
            match self.resolve_in(ctx, alias) {
                Ok(repo) => eligible.push(repo),
                Err(e) => error = error.or(Some(e)),
            }
        }
        if eligible.is_empty() {
            return Err(error.unwrap_or_else(|| {
                anyhow::anyhow!("No forge configured for the host {:?}", self.host)
            }));
        }
        Ok(eligible)
    }

    /// Where several forges share a host, a missing root may hold the checkout that decides.
    fn check_roots(&self, ctx: &Loaded) -> Result<()> {
        let eligible = self.eligible(ctx)?;
        if eligible.len() > 1 {
            for repo in eligible {
                layout::check_root(ctx, &repo.forge)
                    .context("Several forges match this host, and one may already have it")?;
            }
        }
        Ok(())
    }

    /// Find the forge for this host. Where several share it, an existing checkout
    /// decides, then the default forge.
    fn resolve(&self, ctx: &Loaded, cloned: &HashSet<(String, String)>) -> Result<Repo> {
        let mut eligible = self.eligible(ctx)?;
        let chosen = if eligible.len() == 1 {
            Some(0)
        } else {
            eligible
                .iter()
                .position(|repo| cloned.contains(&repo.identity(ctx)))
                .or_else(|| {
                    eligible
                        .iter()
                        .position(|repo| repo.forge == ctx.cfg.default_forge)
                })
        };
        let chosen = chosen.with_context(|| {
            let forges: Vec<_> = eligible.iter().map(|repo| repo.forge.as_str()).collect();
            format!(
                "Multiple forges match this host: {}. Set one of them as defaultForge",
                forges.join(", ")
            )
        })?;
        Ok(eligible.swap_remove(chosen))
    }
}

/// The scan passes over folders it cannot read, which would shorten the list unnoticed.
fn scan(ctx: &Loaded) -> Result<Vec<Repo>> {
    for key in ctx.cfg.forges.keys() {
        layout::check_root(ctx, key)?;
    }
    let layout = layout::scan(ctx)?;
    for folder in &layout.unreadable {
        let line = format!("Cannot read {}: {}", folder.path.display(), folder.error);
        Mark::Error.say(printable(&line));
    }
    ensure!(
        layout.unreadable.is_empty(),
        "Some folders may hold repositories that cannot be recorded"
    );
    for forge in ctx.cfg.forges.values() {
        let dir = ctx.forge_dir(forge)?;
        ensure!(
            !layout::dangling(&dir),
            "Cannot read {}: the target of a symbolic link is missing",
            dir.display()
        );
    }
    if layout.repos.is_empty() {
        return Err(layout::no_match(ctx)?);
    }
    Ok(layout.repos)
}

/// Origin names the repository; the folder may have drifted or be a linked worktree.
fn record(ctx: &Loaded, repo: &Repo) -> Result<((String, String), Entry)> {
    let origin = git::checkout_git(&repo.path, &["remote", "get-url", "origin"])?;
    let remote = layout::resolve_remote(ctx, &origin, Some(&repo.forge))?;
    let entry = Entry {
        host: web_host(&ctx.cfg.forges[&remote.forge])?,
        namespace: remote.owner.clone(),
        name: remote.name.clone(),
    };
    entry.resolve_in(ctx, &remote.forge)?;
    let (_, slug) = remote.identity(ctx);
    Ok(((entry.host.clone(), slug), entry))
}

/// Replace the file in one step, and the target of a symbolic link instead of the link.
fn write(path: &Path, text: &str) -> Result<()> {
    let exists = path.symlink_metadata().is_ok();
    let target = if exists {
        platform::canonicalize(path)?
    } else {
        std::path::absolute(path)?
    };
    let mut tmp = tempfile::NamedTempFile::new_in(target.parent().context("Missing parent")?)?;
    if exists {
        let current = fs::metadata(&target)?;
        ensure!(current.is_file(), "Not a regular file");
        tmp.as_file().set_permissions(current.permissions())?;
    }
    tmp.write_all(text.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(target)?;
    Ok(())
}

pub fn backup(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let file = a.get_one::<PathBuf>("file").unwrap();
    let repos = scan(ctx)?;
    let mut entries = BTreeMap::new();
    let mut failed = 0;
    for (repo, result) in repos
        .iter()
        .zip(git::parallel(&repos, 16, |r| record(ctx, r)))
    {
        match result {
            Ok((key, entry)) => {
                entries.entry(key).or_insert(entry);
            }
            Err(e) => {
                Mark::Error.say(printable(&format!("{}: {e:#}", repo.qualified())));
                failed += 1;
            }
        }
    }
    ensure!(
        failed == 0,
        "{failed} of {} repositories could not be recorded. {} was not written",
        repos.len(),
        file.display()
    );
    let backup = Backup {
        version: VERSION,
        repositories: entries.into_values().collect(),
    };
    let text = format!("{}\n", serde_json::to_string_pretty(&backup)?);
    write(file, &text).with_context(|| format!("Cannot write {}", file.display()))?;
    let count = backup.repositories.len();
    let path = printable(&file.to_string_lossy());
    Mark::Success.say(format!("Recorded {count} repositories in {path}"));
    crate::output::result(a, json!({"path":file.to_str(),"repositories":count}))
}

fn read(file: &Path) -> Result<Vec<Entry>> {
    let document: Value = serde_json::from_slice(&fs::read(file)?)?;
    // Check the version first: a later one may have fields this one rejects.
    match document["version"].as_u64() {
        Some(VERSION) => Ok(serde_json::from_value::<Backup>(document)?.repositories),
        Some(version) => bail!("Backup version {version} is not supported"),
        None => bail!("Not a forgemap backup: the version is missing"),
    }
}

pub fn restore(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let file = a.get_one::<PathBuf>("file").unwrap();
    let workers = git::worker_limit(a)?;
    let entries = read(file)
        .map_err(|e| anyhow::anyhow!(printable(&e.to_string())))
        .with_context(|| format!("Cannot restore {}", file.display()))?;
    let cloned: HashSet<_> = layout::scan(ctx)?
        .repos
        .iter()
        .map(|repo| repo.identity(ctx))
        .collect();
    let mut seen = HashSet::new();
    let mut repos = Vec::new();
    let mut invalid = 0;
    let mut undecided = 0;
    for (i, entry) in entries.iter().enumerate() {
        match entry.resolve(ctx, &cloned) {
            Ok(repo)
                if !cloned.contains(&repo.identity(ctx))
                    && let Err(e) = entry.check_roots(ctx) =>
            {
                let name = printable(&format!("{}/{}", entry.namespace, entry.name));
                Mark::Error.say(format!("{name}: {e:#}"));
                undecided += 1;
            }
            Ok(repo) if seen.insert(repo.identity(ctx)) => repos.push(repo),
            Ok(_) => {}
            Err(e) => {
                let error = printable(&e.to_string());
                Mark::Error.say(format!("Repository {}: {error}", i + 1));
                invalid += 1;
            }
        }
    }
    ensure!(
        invalid == 0,
        "{invalid} of {} entries in {} cannot be restored. Nothing was cloned",
        entries.len(),
        file.display()
    );
    let missing: Vec<_> = repos
        .iter()
        .filter(|repo| !cloned.contains(&repo.identity(ctx)))
        .cloned()
        .collect();
    let yes = flag(a, "yes");
    ensure!(
        yes || missing.is_empty() || (io::stdin().is_terminal() && io::stderr().is_terminal()),
        "Refusing to clone without --yes: nobody to confirm."
    );
    let confirmed = discovery::choose(&missing, &HashSet::new(), true, yes)?;
    let slugs = if confirmed.len() == missing.len() {
        repos.iter().map(Repo::qualified).collect()
    } else {
        Vec::new()
    };
    git::clone_batch(ctx, a, &slugs, git::CloneMode::Restore, workers)?;
    ensure!(
        undecided == 0,
        "{undecided} of {} repositories were not restored",
        entries.len()
    );
    Ok(())
}
