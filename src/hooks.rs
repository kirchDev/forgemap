use crate::{
    color::Mark,
    config::{
        self, AZURE_HOST, BITBUCKET_SSH_HOST, Config, Forge, Hook, Loaded, bitbucket_host, flag,
    },
    exec, git,
    layout::{self, Slug},
    output::printable,
    platform,
    update_files::open_plain,
};
use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use serde_json::Value;
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

/// The user-level config. Its hooks run programs, so the active config has no say:
/// a checkout or a parent folder may have supplied that one.
pub struct Hooks(Config);

impl Hooks {
    /// Call this before anything is created, so that an invalid hook changes nothing.
    pub fn load(ctx: &Loaded, a: &ArgMatches) -> Result<Self> {
        if flag(a, "no-hooks") {
            return Ok(Self(Config::default()));
        }
        let user = read().context(
            "Cannot read the hooks in your user-level config. Fix it or pass --no-hooks",
        )?;
        // For the user-level config itself, `read` has given the reason.
        if ctx.source != "global" && !ctx.cfg.hooks.is_empty() && ctx.cfg.hooks != user.hooks {
            let file = ctx.file.as_deref().unwrap_or(&ctx.dir);
            let own = config::global_dir().map_or_else(
                |_| "your home directory".to_owned(),
                |dir| dir.display().to_string(),
            );
            ignored(file, &format!("Only a config in {own} can define hooks"));
        }
        Ok(Self(user))
    }

    /// Run the matching hooks in order, if this invocation created the checkout.
    /// The first failure ends them and keeps the checkout.
    pub fn run(&self, ctx: &Loaded, checkout: &git::Checkout) -> Result<()> {
        if !checkout.created || checkout.mirror || self.0.hooks.is_empty() {
            return Ok(());
        }
        let repo = &checkout.repo;
        let label = repo.qualified();
        let origin = git::checkout_git(&repo.path, &["remote", "get-url", "origin"])?;
        let Ok(address) = layout::parse_remote(&origin) else {
            return Ok(());
        };
        let hooks: Vec<_> = self
            .0
            .hooks
            .iter()
            .filter(|hook| self.applies(hook, &origin, &address))
            .collect();
        let forge = &ctx.cfg.forges[&repo.forge];
        // The SSH host of Bitbucket Cloud is a real host, even if a config lists it as an alias.
        let alias = checkout.ssh_alias.as_ref().filter(|alias| {
            forge.ssh_host() != BITBUCKET_SSH_HOST
                || !alias.eq_ignore_ascii_case(BITBUCKET_SSH_HOST)
        });
        if let Some(alias) = alias {
            let host = &forge.host;
            let same_host =
                |other: &str| bitbucket_host(other).eq_ignore_ascii_case(bitbucket_host(host));
            let listed = self.0.forges.values().any(|forge| {
                same_host(&forge.host)
                    && forge.aliases.iter().any(|a| a.eq_ignore_ascii_case(alias))
            });
            if !listed {
                if !hooks.is_empty() || self.0.hooks.iter().any(|hook| same_host(&hook.host)) {
                    let line = format!(
                        "{label}: Skipped the hooks. Your user-level config does not list the SSH alias {alias} for {host}"
                    );
                    Mark::Warning.say(printable(&line));
                }
                return Ok(());
            }
        }
        if hooks.is_empty() {
            return Ok(());
        }
        git::verify_clone_path(ctx, repo)?;
        for hook in hooks {
            let line = format!("{label}: Running {}", hook.run.join(" "));
            Mark::Info.say(printable(&line));
            let mut program = exec::program(&repo.path, &hook.run);
            git::own_environment(&mut program);
            let problem = match platform::collect(&mut program, usize::MAX) {
                Ok(out) => {
                    let mut lines = exec::labelled(&label, &out.stdout);
                    lines.extend(exec::labelled(&label, &out.stderr));
                    // A closed stderr must not decide whether the next hook runs.
                    let _ = io::stderr().write_all(&lines);
                    if out.status.success() {
                        continue;
                    }
                    format!("Hook {} failed ({})", hook.run[0], out.status)
                }
                Err(e) => format!("Cannot run hook {}: {e}", hook.run[0]),
            };
            bail!("{problem}. The checkout stays at {}", repo.path.display());
        }
        Ok(())
    }

    /// Only the user-level forges may say which host an SSH alias stands for.
    fn applies(&self, hook: &Hook, text: &str, origin: &Slug) -> bool {
        let azure = hook.host.eq_ignore_ascii_case(AZURE_HOST);
        let host = bitbucket_host(&hook.host);
        let unlisted = Forge {
            kind: if azure { "azure-devops" } else { "git" }.into(),
            host: host.into(),
            ..Forge::default()
        };
        self.0
            .forges
            .values()
            .filter(|forge| bitbucket_host(&forge.host).eq_ignore_ascii_case(host))
            .chain([&unlisted])
            .filter(|forge| origin.matches_host(forge))
            .filter_map(|forge| Some((forge, origin.address_for(forge).ok()?)))
            .filter(|(forge, (owner, name))| forge.is_azure() || literal(text, owner, name))
            .any(|(forge, (owner, _))| {
                let mut parts = owner.split('/');
                hook.namespace.iter().flat_map(|n| n.split('/')).all(|n| {
                    parts.next().is_some_and(|part| {
                        part == n || forge.case_insensitive_slugs() && part.eq_ignore_ascii_case(n)
                    })
                })
            })
    }
}

/// Whether an origin names the repository as it is written. A server may read an
/// address differently if a parser had to change it.
fn literal(origin: &str, owner: &str, name: &str) -> bool {
    let path = match origin.split_once("://") {
        Some((_, rest)) => rest.split_once('/'),
        None => origin.split_once(':'),
    };
    path.is_some_and(|(authority, path)| {
        let path = path.trim_matches('/');
        !authority.contains(['\\', '?', '#'])
            && path.strip_suffix(".git").unwrap_or(path) == format!("{owner}/{name}")
    })
}

fn ignored(file: &Path, reason: &str) {
    let path = printable(&file.to_string_lossy());
    Mark::Warning.say(format!("Ignored the hooks in {path}. {reason}"));
}

fn read() -> Result<Config> {
    let Ok(dir) = config::global_dir() else {
        return Ok(Config::default());
    };
    // A project config works without a usable user-level config, so this is no error.
    let path = match config::discover(&dir) {
        Ok(Some(path)) => path,
        Ok(None) => return Ok(Config::default()),
        Err(e) => {
            Mark::Warning.say(format!("No hooks are used. {e}"));
            return Ok(Config::default());
        }
    };
    if !matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("toml" | "json" | "yaml" | "yml")
    ) {
        let path = printable(&path.to_string_lossy());
        Mark::Warning.say(format!(
            "No hooks are used. {path} is not a YAML or JSON config or a TOML file"
        ));
        return Ok(Config::default());
    }
    let has_hooks = |value: &Value| value.get("hooks").is_some();
    let Some(file) = open_plain(&path, false) else {
        // Read only to tell the user what is missing.
        let value = fs::read_to_string(&path)
            .map_err(Into::into)
            .and_then(|text| config::read(&path, &text));
        if value.is_ok_and(|value| has_hooks(&value)) {
            ignored(
                &path,
                "The config must be a regular file, not a symbolic link",
            );
        }
        return Ok(Config::default());
    };
    let exposed = platform::file_exposed(&file)? || platform::dir_exposed(&dir)?;
    let value = config::read(&path, &io::read_to_string(file)?)?;
    if !has_hooks(&value) {
        return Ok(Config::default());
    }
    if exposed {
        ignored(
            &path,
            &format!(
                "Other users can write to the file or its directory. Review both, then {} them",
                platform::PROTECT
            ),
        );
        return Ok(Config::default());
    }
    let cfg: Config = serde_json::from_value(value)?;
    for hook in &cfg.hooks {
        // A URL or a trailing slash would never match and skip the hook unnoticed.
        ensure!(
            !hook.host.is_empty() && !hook.host.contains(['/', '@']),
            "Invalid hook host {:?}",
            hook.host
        );
        ensure!(
            hook.namespace
                .iter()
                .all(|n| n.split('/').all(|part| !part.is_empty())),
            "Invalid hook namespace {:?}",
            hook.namespace.as_deref().unwrap_or_default()
        );
        ensure!(
            hook.run.first().is_some_and(|program| !program.is_empty()),
            "A hook for {} names no program",
            hook.host
        );
    }
    Ok(cfg)
}
