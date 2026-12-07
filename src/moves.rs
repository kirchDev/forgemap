use crate::{
    agents,
    color::{self, Mark},
    config::{Loaded, check_placement, flag, strarg},
    git::{checkout_command, checkout_git, create_parents, remote},
    layout::{self, Repo},
    output::printable,
    tags,
};
use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use serde_json::Value;
use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    path::Path,
};

pub struct Plan {
    pub from: Repo,
    pub to: Repo,
    base: std::path::PathBuf,
    origin: String,
    new_url: Option<String>,
}
pub fn plan(ctx: &Loaded, r: &Repo, check: bool) -> Result<Option<Plan>> {
    let origin =
        checkout_git(&r.path, &["remote", "get-url", "origin"]).context("no origin remote")?;
    let forge_dir = ctx.forge_dir(&ctx.cfg.forges[&r.forge])?;
    let preferred = r.path.starts_with(forge_dir).then_some(r.forge.as_str());
    let mut to = layout::resolve_remote(ctx, &origin, preferred)?;
    let mut new_url = None;
    if check
        && let Ok(Some(slug)) = remote(&ctx.cfg.forges[&to.forge], &to.slug(), &origin)
        && slug != to.slug()
    {
        to = layout::parse(&format!("{}:{slug}", to.forge))?.resolve(ctx)?;
        let suffix = if origin.ends_with(".git") { ".git" } else { "" };
        new_url = Some(if origin.starts_with("git@") {
            format!(
                "{}:{slug}{suffix}",
                origin.split_once(':').context("Invalid origin")?.0
            )
        } else {
            let mut u = url::Url::parse(&origin)?;
            u.set_path(&format!("/{slug}{suffix}"));
            u.to_string()
        });
    }
    if r.path == to.path && new_url.is_none() {
        return Ok(None);
    }
    let base = ctx.forge_dir(&ctx.cfg.forges[&to.forge])?;
    if r.path != to.path {
        layout::check_root(ctx, &to.forge)?;
        ctx.check_placement(&to.path)?;
        check_destination(&base, &r.path, &to.path)?;
        crate::worktrees::nested_to_repair(&r.path)?;
    }
    Ok(Some(Plan {
        from: r.clone(),
        base,
        origin,
        to,
        new_url,
    }))
}
pub fn linked(r: &Repo) -> bool {
    fs::read_to_string(r.path.join(".git"))
        .is_ok_and(|s| s.starts_with("gitdir: ") && s.contains("/worktrees/"))
}

fn explicit_path(q: &str) -> bool {
    let path = Path::new(q);
    path.is_absolute() || path.starts_with(".") || path.starts_with("..")
}

pub fn verify_checkout_root(path: &Path) -> Result<()> {
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "Expected a checkout directory: {}",
        path.display()
    );
    checkout_command(path)?;
    Ok(())
}

fn checkout_at(ctx: &Loaded, path: &Path, scanned: &[Repo]) -> Result<Repo> {
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "Expected a checkout directory: {}",
        path.display()
    );
    let path = path.canonicalize()?;
    ensure!(
        path.join(".git").symlink_metadata().is_ok(),
        "Missing .git marker in {}",
        path.display()
    );
    if let Some(repo) = scanned
        .iter()
        .find(|r| same_file::is_same_file(&r.path, &path).unwrap_or(false))
    {
        return Ok(repo.clone());
    }
    verify_checkout_root(&path)?;
    let origin =
        checkout_git(&path, &["remote", "get-url", "origin"]).context("no origin remote")?;
    Ok(Repo {
        path,
        ..layout::resolve_remote(ctx, &origin, None)?
    })
}

pub fn run(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let all = flag(a, "all");
    let dry = flag(a, "dry-run");
    let layout = layout::scan_quietly(ctx)?;
    if all {
        layout.report_unavailable(None);
    }
    let repos = layout.repos;
    let selected = match (all, strarg(a, "repo")) {
        (true, Some(_)) => bail!("Pass either a repo or --all"),
        (true, None) => repos,
        (false, Some(q)) if explicit_path(q) => vec![checkout_at(ctx, Path::new(q), &repos)?],
        (false, Some(q)) => {
            let path = layout::locate_to_change(ctx, q)?.path;
            vec![
                repos
                    .into_iter()
                    .find(|r| r.path == path)
                    .context("No cloned repo found")?,
            ]
        }
        (false, None) => {
            let cwd = env::current_dir()?;
            vec![
                repos
                    .into_iter()
                    .find(|r| cwd.starts_with(&r.path))
                    .context("Not inside a cloned repo")?,
            ]
        }
    };
    let mut out = crate::output::progress(a);
    let mark = |style, mark| color::progress(a, style, mark);
    let mut skipped = vec![];
    let mut moves = vec![];
    let mut plans = vec![];
    for r in selected {
        let inspected = verify_checkout_root(&r.path);
        if inspected.is_ok() && linked(&r) {
            skipped.push(serde_json::json!({"path":r.path.to_str(),"reason":"linked"}));
            if !all {
                writeln!(
                    out,
                    "{} {}  linked worktree — not moved by origin",
                    mark(color::DIM, "–"),
                    printable(&r.qualified())
                )?;
            }
            continue;
        }
        let frozen = inspected.and_then(|()| Ok(all && tags::frozen(&r.path)?));
        if matches!(frozen, Ok(true)) {
            writeln!(
                out,
                "{} {}  frozen — not moved by --all",
                mark(color::DIM, "–"),
                printable(&r.qualified())
            )?;
            skipped.push(serde_json::json!({"path":r.path.to_str(),"reason":"frozen"}));
            continue;
        }
        match frozen.and_then(|_| plan(ctx, &r, !flag(a, "no-remote-check"))) {
            Err(e) => {
                skipped.push(serde_json::json!({"path":r.path.to_str(),"error":e.to_string()}));
                let line = printable(&format!("{}  {e}", r.qualified()));
                writeln!(out, "{} {line}", mark(color::WARN, "!"))?;
                if !all {
                    return Err(e);
                }
            }
            Ok(None) => {
                skipped.push(serde_json::json!({"path":r.path.to_str(),"reason":"unchanged"}));
                if !all {
                    writeln!(
                        out,
                        "{} {}  already where origin points",
                        mark(color::GOOD, "✓"),
                        printable(&r.qualified())
                    )?;
                }
            }
            Ok(Some(p)) => {
                writeln!(
                    out,
                    "{} → {}\n  {} → {}",
                    printable(&r.qualified()),
                    printable(&p.to.qualified()),
                    printable(&r.path.to_string_lossy()),
                    printable(&p.to.path.to_string_lossy())
                )?;
                if p.new_url.is_some() {
                    let to = printable(&p.to.qualified());
                    writeln!(out, "  remote moved  origin → {to}")?;
                }
                moves.push(serde_json::json!({"from":r.path.to_str(),"to":p.to.path.to_str(),"newOrigin":p.new_url}));
                plans.push(p)
            }
        }
    }
    let report = |applied: bool, moves: &[Value], skipped: &[Value]| {
        crate::output::result(
            a,
            serde_json::json!({"dryRun":dry,"applied":applied,"moves":moves,"skipped":skipped}),
        )
    };
    if plans.is_empty() {
        Mark::Info.say("Nothing to move.");
        return report(false, &moves, &skipped);
    }
    if all && !dry && !confirm(a)? {
        return report(false, &moves, &skipped);
    }
    let mut done = vec![];
    for (p, row) in plans.into_iter().zip(moves) {
        if !p.apply(dry, all, flag(a, "agents"), &mut out)? {
            writeln!(
                out,
                "{} {}  frozen — not moved by --all",
                mark(color::DIM, "–"),
                printable(&p.from.qualified())
            )?;
            skipped.push(serde_json::json!({"path":p.from.path.to_str(),"reason":"frozen"}));
            continue;
        }
        done.push(row);
        if !dry && p.from.path != p.to.path {
            let base = ctx.forge_dir(&ctx.cfg.forges[&p.from.forge])?;
            for dir in p
                .from
                .path
                .parent()
                .unwrap()
                .ancestors()
                .take_while(|dir| dir.starts_with(&base) && *dir != base)
            {
                if fs::remove_dir(dir).is_err() {
                    break;
                }
            }
        }
    }
    if dry {
        Mark::Info.say("Dry run — nothing moved.");
    }
    report(!dry && !done.is_empty(), &done, &skipped)
}

pub fn confirm(a: &ArgMatches) -> Result<bool> {
    if flag(a, "yes") {
        return Ok(true);
    }
    ensure!(
        io::stdin().is_terminal(),
        "Refusing to move without --yes: nobody to confirm."
    );
    Ok(dialoguer::Confirm::with_theme(&*color::theme())
        .with_prompt("Move these repos?")
        .default(false)
        .interact()?)
}

impl Plan {
    /// Returns false if the checkout stays because `keep_frozen` is set and it is frozen.
    pub fn apply(
        &self,
        dry: bool,
        keep_frozen: bool,
        carry_agents: bool,
        out: &mut impl Write,
    ) -> Result<bool> {
        let from = &self.from.path;
        let to = &self.to.path;
        if !dry {
            verify_checkout_root(from)?;
            ensure!(
                !linked(&self.from),
                "Checkout became a linked worktree: {}",
                from.display()
            );
            ensure!(
                checkout_git(from, &["remote", "get-url", "origin"])? == self.origin,
                "origin changed since planning: {}",
                from.display()
            );
            let nested = if from != to {
                check_destination(&self.base, from, to)?;
                crate::worktrees::nested_to_repair(from)?
            } else {
                vec![]
            };
            if keep_frozen && tags::frozen(from)? {
                return Ok(false);
            }
            if from != to {
                relocate(from, to)?;
                let finish = repair(to, &nested).and_then(|()| self.update_origin());
                if let Err(failure) = finish {
                    if let Err(undo) = relocate(to, from) {
                        bail!(
                            "Move failed: {failure:#}; checkout at {}, could not restore {}: {undo:#}",
                            to.display(),
                            from.display()
                        );
                    }
                    repair(from, &nested).with_context(|| format!("Checkout restored to {} from {}, but repairing its registrations failed after {failure:#}", from.display(), to.display()))?;
                    return Err(failure.context(format!(
                        "Restored {} from {}",
                        from.display(),
                        to.display()
                    )));
                }
            } else {
                self.update_origin()?;
            }
            layout::invalidate()?;
        }
        if carry_agents && from != to {
            if dry {
                writeln!(out, "\n{} agents:", printable(&self.from.qualified()))?;
            }
            agents::migrate(from, to, dry, out)?;
        }
        Ok(true)
    }

    fn update_origin(&self) -> Result<()> {
        if let Some(url) = &self.new_url {
            checkout_git(&self.to.path, &["remote", "set-url", "origin", url])?;
        }
        Ok(())
    }
}

fn repair(root: &Path, nested: &[std::path::PathBuf]) -> Result<()> {
    let paths = nested.iter().map(|rel| root.join(rel)).collect::<Vec<_>>();
    let mut args = vec![
        std::ffi::OsStr::new("worktree"),
        std::ffi::OsStr::new("repair"),
    ];
    args.extend(paths.iter().map(|path| path.as_os_str()));
    checkout_git(root, &args)?;
    Ok(())
}

fn check_destination(base: &Path, from: &Path, to: &Path) -> Result<()> {
    check_placement(to)?;
    ensure!(
        !to.strip_prefix(base)?
            .components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case(".git")),
        "target enters Git metadata: {}",
        to.display()
    );
    for dir in to
        .parent()
        .unwrap()
        .ancestors()
        .take_while(|dir| dir.starts_with(base))
    {
        ensure!(
            !dir.is_symlink(),
            "target directory is a symbolic link: {}",
            dir.display()
        );
        ensure!(
            dir.join(".git").symlink_metadata().is_err(),
            "target lies inside a repo: {}",
            dir.display()
        );
    }
    match to.symlink_metadata() {
        Ok(meta) => ensure!(
            meta.is_dir() && case_only(from, to) && same_file::is_same_file(from, to)?,
            "target already exists: {}",
            to.display()
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn rename_unused(from: &Path, to: &Path) -> Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let result = {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(io::Error::from)
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let result = {
        ensure!(
            to.symlink_metadata().is_err(),
            "target already exists: {}",
            to.display()
        );
        fs::rename(from, to)
    };
    result.map_err(|error| {
        let hint = if error.kind() == io::ErrorKind::CrossesDevices {
            ". The checkout stays where it is, because forgemap does not move between file systems"
        } else {
            ""
        };
        anyhow::Error::new(error).context(format!(
            "Could not rename {} to {}{hint}",
            from.display(),
            to.display()
        ))
    })
}

fn relocate(from: &Path, to: &Path) -> Result<()> {
    let created = create_parents(to)?;
    let moved = rename_checkout(from, to);
    if moved.is_err() {
        for dir in created {
            // Fails on a folder with content, which stays.
            let _ = fs::remove_dir(dir);
        }
    }
    moved
}

fn rename_checkout(from: &Path, to: &Path) -> Result<()> {
    let parent = to.parent().context("missing target parent")?;
    // A case-insensitive filesystem resolves either spelling to the same entry.
    // Recase a namespace only if this checkout is its sole occupant. Moving the
    // directory itself preserves its permissions and other metadata.
    let mut renames = vec![];
    let mut source = from.to_owned();
    for desired in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let Some(original) = source.ancestors().find(|p| case_only(p, desired)) else {
            continue;
        };
        if original == desired || !same_file::is_same_file(original, desired)? {
            continue;
        }
        let mut child = from;
        for dir in from.parent().unwrap().ancestors() {
            let entries = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
            ensure!(
                entries.len() == 1 && entries[0].path() == child,
                "Cannot change the case of a shared namespace: {}",
                dir.display()
            );
            if case_only(dir, desired) {
                break;
            }
            child = dir;
        }
        renames.push((original.to_owned(), desired.to_owned()));
        source = desired.join(source.strip_prefix(original)?);
    }
    if source != to {
        renames.push((source, to.to_owned()));
    }
    for (index, (src, dst)) in renames.iter().enumerate() {
        if let Err(failure) = rename_step(src, dst) {
            for (prev, current) in renames[..index].iter().rev() {
                rename_step(current, prev).with_context(|| {
                    format!(
                        "Could not restore {} from {} after move of {} to {} failed: {failure:#}",
                        prev.display(),
                        current.display(),
                        from.display(),
                        to.display()
                    )
                })?;
            }
            return Err(failure);
        }
    }
    Ok(())
}

fn rename_step(from: &Path, to: &Path) -> Result<()> {
    if !case_only(from, to) {
        return rename_unused(from, to);
    }
    // Cleanup must never recursively remove a checkout, even on failed rollback.
    let stage = tempfile::Builder::new()
        .prefix(".forgemap-move-")
        .tempdir_in(from.parent().unwrap())?
        .keep();
    let staged = stage.join("checkout");
    let result = rename_unused(from, &staged).and_then(|()| {
        if let Err(failure) = rename_unused(&staged, to) {
            rename_unused(&staged, from).with_context(|| format!(
                "Checkout or namespace at {}; could not restore {} after move to {} failed: {failure:#}",
                staged.display(), from.display(), to.display()))?;
            return Err(failure);
        }
        Ok(())
    });
    let _ = fs::remove_dir(stage);
    result
}

fn case_only(from: &Path, to: &Path) -> bool {
    from.as_os_str().eq_ignore_ascii_case(to.as_os_str())
}
