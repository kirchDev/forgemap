use crate::{
    config::{AZURE_HOST, Config, Forge, Hook, Loaded, flag},
    exec, git,
    layout::{self, Slug},
    profile,
};
use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use std::io::{self, Write};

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
        if !ctx.cfg.hooks.is_empty() && ctx.cfg.hooks != user.hooks {
            let file = ctx.file.as_deref().unwrap_or(&ctx.dir);
            eprintln!(
                "Ignored the hooks in {}. Only a regular config file in {} can define hooks",
                file.display(),
                profile::user_dir()?.display()
            );
        }
        Ok(Self(user))
    }

    /// Run the matching hooks in order, if this invocation created the checkout.
    /// The first failure ends them and keeps the checkout.
    pub fn run(&self, ctx: &Loaded, checkout: &git::Checkout) -> Result<()> {
        if !checkout.created || self.0.hooks.is_empty() {
            return Ok(());
        }
        let repo = &checkout.repo;
        let origin = git::checkout_git(&repo.path, &["remote", "get-url", "origin"])?;
        let Ok(origin) = layout::parse_remote(&origin) else {
            return Ok(());
        };
        let hooks: Vec<_> = self
            .0
            .hooks
            .iter()
            .filter(|hook| self.applies(hook, &origin))
            .collect();
        if hooks.is_empty() {
            return Ok(());
        }
        git::verify_clone_path(ctx, repo)?;
        let label = repo.qualified();
        for hook in hooks {
            eprintln!("{label}: Running {}", hook.run.join(" "));
            let mut program = exec::program(&repo.path, &hook.run);
            program.env("PATH", git::search_path());
            let problem = match exec::collect(&mut program) {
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
    fn applies(&self, hook: &Hook, origin: &Slug) -> bool {
        let azure = hook.host.eq_ignore_ascii_case(AZURE_HOST);
        let unlisted = Forge {
            kind: if azure { "azure-devops" } else { "git" }.into(),
            host: hook.host.clone(),
            ..Forge::default()
        };
        self.0
            .forges
            .values()
            .filter(|forge| forge.host.eq_ignore_ascii_case(&hook.host))
            .chain([&unlisted])
            .filter(|forge| origin.matches_host(forge))
            .filter_map(|forge| Some((forge, origin.address_for(forge).ok()?.0)))
            .any(|(forge, owner)| {
                let mut parts = owner.split('/');
                hook.namespace.iter().flat_map(|n| n.split('/')).all(|n| {
                    parts.next().is_some_and(|part| {
                        part == n || forge.case_insensitive_slugs() && part.eq_ignore_ascii_case(n)
                    })
                })
            })
    }
}

fn read() -> Result<Config> {
    let Some(value) = profile::user_config()?.filter(|value| value.get("hooks").is_some()) else {
        return Ok(Config::default());
    };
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
