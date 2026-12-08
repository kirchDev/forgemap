use crate::{
    color::{self, Mark},
    config::{Loaded, flag, strarg},
    git::{checkout_path, git, look_up},
    layout::{self, Repo},
    output::printable,
    platform, tags,
};
use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use serde_json::json;
use std::{
    ffi::OsStr,
    fs,
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Default)]
struct Tree {
    path: PathBuf,
    external: bool,
    locked: bool,
    prunable: bool,
    inspection_failed: bool,
    dirty: bool,
    detached: bool,
    submodules: bool,
}
pub struct Evaluation {
    pub repo: Repo,
    trees: Vec<Tree>,
    unpushed: bool,
    stashes: usize,
    /// When the last commit was made, if that is known.
    last: Option<i64>,
    origin: String,
    /// The newest last commit that still counts as idle.
    cutoff: Option<i64>,
}

fn inspect(p: &Path) -> Result<Vec<Tree>> {
    let root = platform::canonicalize(p)?;
    let mut records = crate::worktrees::records(p)?;
    if records.first().is_none_or(|t| t.path != root) {
        // A linked checkout owns only its own working directory.
        records.retain(|t| t.path == root);
    }
    let common = crate::worktrees::git_common(p).ok();
    let out: Vec<_> = records
        .iter()
        .map(|record| inspect_one(record, !record.path.starts_with(&root), common.as_deref()))
        .collect();
    ensure!(!out.is_empty(), "Cannot inspect worktrees");
    Ok(out)
}
fn inspect_one(record: &crate::worktrees::Checkout, external: bool, common: Option<&Path>) -> Tree {
    let mut tree = Tree {
        path: record.path.clone(),
        external,
        locked: record.locked,
        prunable: record.prunable,
        ..Tree::default()
    };
    if !tree.prunable {
        tree.inspection_failed = tree.inspect_checkout(record, common).is_err();
    }
    tree
}

impl Tree {
    fn inspect_checkout(
        &mut self,
        record: &crate::worktrees::Checkout,
        common: Option<&Path>,
    ) -> Result<()> {
        let p = &self.path;
        ensure!(crate::worktrees::git_common(p)? == common.context("Unknown owner")?);
        ensure!(record.detached || record.branch.is_some());
        self.dirty = !git(p, &["status", "--porcelain", "--untracked-files=all"])?.is_empty();
        self.detached = record.detached
            && !git(
                p,
                &["log", "HEAD", "--not", "--remotes", "-1", "--format=%H"],
            )?
            .is_empty();
        self.submodules = has_submodules(p)?;
        Ok(())
    }
}

/// Whether .git holds submodule data, also of a submodule that was deinitialized
/// or belongs to another branch. It can hold commits that exist nowhere else.
fn has_submodules(checkout: &Path) -> Result<bool> {
    let modules = checkout_path(
        checkout,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "modules",
        ],
    )?;
    Ok(modules.try_exists()? && contains_file(&modules)?)
}

/// Removing submodule data by hand can leave empty folders, which hold no work.
fn contains_file(dir: &Path) -> Result<bool> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || contains_file(&entry.path())? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn evaluate(repo: Repo, cutoff: Option<i64>) -> Result<Option<Evaluation>> {
    let p = &repo.path;
    if git(p, &["rev-parse", "--is-inside-work-tree"])
        .ok()
        .as_deref()
        != Some("true")
    {
        return Ok(None);
    }
    let Ok(origin) = git(p, &["remote", "get-url", "origin"]) else {
        return Ok(None);
    };
    let last = git(p, &["log", "--branches", "-1", "--format=%ct"])
        .ok()
        .and_then(|s| s.parse::<i64>().ok());
    if cutoff.is_some_and(|c| last.is_none_or(|t| t > c)) {
        return Ok(None);
    }
    let trees = inspect(p)?;
    let stashes = git(p, &["stash", "list", "--format=%gd"])?.lines().count();
    let unpushed = trees.iter().any(|t| t.detached)
        || !git(
            p,
            &[
                "log",
                "--branches",
                "--not",
                "--remotes",
                "--format=%H",
                "-1",
            ],
        )?
        .is_empty();
    Ok(Some(Evaluation {
        repo,
        trees,
        unpushed,
        stashes,
        last,
        origin,
        cutoff,
    }))
}
impl Evaluation {
    fn details(&self) -> Vec<String> {
        let mut v = vec![];
        for t in &self.trees {
            let p = t.path.display();
            if t.prunable {
                v.push(format!("prunable worktree {p}; run git worktree prune"));
                continue;
            }
            if t.inspection_failed {
                v.push(format!("cannot inspect worktree {p}"));
                continue;
            }
            if t.external {
                v.push(format!("external worktree {p}"))
            }
            if t.dirty {
                v.push(format!("uncommitted changes in {p}"))
            }
            if t.detached {
                v.push(format!("unpushed detached HEAD in {p}"))
            }
        }
        v
    }
    fn local_gate(&self, a: &ArgMatches) -> Option<String> {
        let paths = |matches: fn(&Tree) -> bool| {
            self.trees
                .iter()
                .filter(|t| matches(t))
                .map(|t| t.path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let locked = paths(|t| t.external && t.locked);
        if !locked.is_empty() {
            return Some(format!(
                "locked external worktree: {locked}. Unlock with git worktree unlock before removing it"
            ));
        }
        let failed = paths(|t| t.inspection_failed);
        if !failed.is_empty() {
            return Some(format!("cannot inspect worktree: {failed}"));
        }
        if let Some(tree) = self.trees.iter().find(|t| t.prunable) {
            return Some(format!(
                "prunable worktree {}; run git worktree prune",
                tree.path.display()
            ));
        }
        let submodules = paths(|t| t.submodules);
        if !submodules.is_empty() {
            return Some(format!(
                "submodule data in {submodules}, which may hold commits that exist nowhere else"
            ));
        }
        if !flag(a, "include-worktrees") {
            let external = paths(|t| t.external);
            if !external.is_empty() {
                return Some(format!("external worktree: {external}"));
            }
        }
        if !flag(a, "include-dirty") {
            let dirty = paths(|t| t.dirty);
            if !dirty.is_empty() {
                return Some(format!("uncommitted changes in {dirty}"));
            }
        }
        if self.unpushed && !flag(a, "include-unpushed") {
            return Some("unpushed commits".into());
        }
        if self.stashes > 0 && !flag(a, "include-stashed") {
            return Some(format!(
                "stashed work ({} stash{})",
                self.stashes,
                if self.stashes == 1 { "" } else { "es" }
            ));
        }
        None
    }
    /// Find checkouts that deletion would remove although none of the other checks
    /// looked at them. Walks every folder, so it runs after the cheaper checks.
    fn nested_gate(&self) -> Option<String> {
        let inspected: Vec<_> = self.trees.iter().map(|t| t.path.clone()).collect();
        let check = || -> Result<()> {
            let root = platform::canonicalize(&self.repo.path)?;
            let external = self.trees.iter().filter(|t| t.external).map(|t| &t.path);
            for dir in std::iter::once(&root).chain(external) {
                crate::worktrees::ensure_removable(dir, &inspected)?;
            }
            Ok(())
        };
        check().err().map(|e| e.to_string())
    }
    fn check_remote(&self, ctx: &Loaded) -> Option<String> {
        let Ok(slug) = layout::parse_remote(&self.origin) else {
            return Some("remote unreachable".into());
        };
        let Some(f) = ctx.cfg.forges.get(&self.repo.forge) else {
            return Some("unknown forge".into());
        };
        // Gitea and GitLab say below which SSH addresses they have.
        let announces = matches!(f.kind.as_str(), "gitea" | "gitlab");
        if !slug
            .host
            .as_ref()
            .is_some_and(|host| host.eq_ignore_ascii_case(&f.host))
            && !((f.is_azure() || announces) && slug.matches_host(f))
            && !slug.on_bitbucket_ssh(f)
        {
            return Some("remote unreachable".into());
        }
        let Ok((owner, name)) = slug.address_for(f) else {
            return Some("remote unreachable".into());
        };
        let slug = format!("{owner}/{name}");
        match look_up(f, &slug, &self.origin) {
            Ok(Some(found)) => found
                .objection(f, &slug, &self.origin, || self.expanded())
                .or_else(|| {
                    (found.empty && self.has_commits())
                        .then(|| format!("the repository on {} is empty", f.host))
                }),
            Ok(None) => Some("remote no longer exists".into()),
            Err(_) => Some("remote unreachable".into()),
        }
    }
    /// Why a repository that was idle no longer is.
    fn revived(&self, now: &Self) -> Option<String> {
        let cutoff = self.cutoff?;
        now.last
            .is_none_or(|last| last > cutoff)
            .then(|| "no longer idle".into())
    }
    pub fn idle_days(&self) -> i64 {
        (unix_now() - self.last.unwrap_or_default()) / 86400
    }
    /// Delete one candidate of a cleanup, unless it no longer qualifies or `stopped` says
    /// so just before the removal.
    pub fn clean_up(
        &self,
        ctx: &Loaded,
        a: &ArgMatches,
        stopped: &dyn Fn() -> Option<String>,
    ) -> Outcome {
        match self.remove(ctx, a, true, stopped) {
            Ok(true) => Outcome::Deleted,
            Ok(false) => Outcome::Kept("frozen".into()),
            Err(error) if error.is::<Incomplete>() => Outcome::Incomplete(format!("{error:#}")),
            Err(error) => {
                let error = format!("{error:#}");
                let kept = format!("Kept {}: ", self.repo.path.display());
                Outcome::Kept(error.strip_prefix(&kept).unwrap_or(&error).into())
            }
        }
    }
    /// Whether Git reads the stored origin as another address.
    fn expanded(&self) -> bool {
        !git(
            &self.repo.path,
            &["config", "--get-all", "remote.origin.url"],
        )
        .is_ok_and(|stored| stored == self.origin)
    }
    /// Remote-tracking branches count too: they can outlive the content of the remote.
    fn has_commits(&self) -> bool {
        !git(&self.repo.path, &["rev-list", "--all", "--max-count=1"])
            .is_ok_and(|commit| commit.is_empty())
    }
    /// Returns false if the repository stays because it is frozen. A `delete` names
    /// one repository and ignores that state.
    fn remove(
        &self,
        ctx: &Loaded,
        a: &ArgMatches,
        keep_frozen: bool,
        stopped: &dyn Fn() -> Option<String>,
    ) -> Result<bool> {
        // Re-evaluate after confirmation. A user may have changed a checkout while the prompt was open.
        let current = layout::scan_quietly(ctx)?
            .repos
            .into_iter()
            .find(|r| {
                r.path == self.repo.path
                    && r.forge == self.repo.forge
                    && r.owner == self.repo.owner
                    && r.name == self.repo.name
            })
            .context("Repository moved or left the configured layout")?;
        let now = evaluate(current, None)?.context("Repository changed")?;
        if let Some(reason) = now
            .local_gate(a)
            .or_else(|| now.check_remote(ctx))
            .or_else(|| now.nested_gate())
            .or_else(|| self.revived(&now))
        {
            bail!("Kept {}: {reason}", self.repo.path.display())
        }
        if keep_frozen && tags::frozen(&self.repo.path)? {
            return Ok(false);
        }
        let mut external: Vec<_> = now.trees.iter().filter(|t| t.external).collect();
        // A worktree in another one goes first. Git may not find its registration after the
        // folder around it is gone.
        external.sort_by_key(|t| std::cmp::Reverse(t.path.components().count()));
        let inspected: Vec<_> = now.trees.iter().map(|t| t.path.clone()).collect();
        let force = |t: &Tree| t.dirty && flag(a, "include-dirty");
        for t in &external {
            check_worktree(&self.repo.path, &t.path, force(t))?;
        }
        for path in external.iter().map(|t| &t.path).chain([&self.repo.path]) {
            platform::ensure_unused(path)?;
        }
        for t in &external {
            remove_worktree(&self.repo.path, &t.path, force(t), &inspected)?;
        }
        if !platform::GIT_DELETES_LINKS {
            // The tests for use and the worktrees above can take a while.
            let root = platform::canonicalize(&self.repo.path)?;
            crate::worktrees::ensure_removable(&root, &inspected)?;
        }
        if let Some(reason) = stopped() {
            bail!("Kept {}: {reason}", self.repo.path.display())
        }
        let removed = platform::remove_tree(&self.repo.path);
        // The cache expires by itself, and the repository is gone either way.
        if let Err(error) = layout::invalidate() {
            let line = format!("Cannot refresh the list of repositories: {error}");
            let _ = writeln!(std::io::stderr(), "{}", Mark::Warning.err(line));
        }
        removed.with_context(|| Incomplete(self.repo.path.clone()))?;
        Ok(true)
    }
}
/// What became of one candidate of a cleanup.
pub enum Outcome {
    Deleted,
    Kept(String),
    Incomplete(String),
}

/// The removal of a repository failed after it had started.
#[derive(Debug)]
struct Incomplete(PathBuf);

impl std::fmt::Display for Incomplete {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "Cannot delete all of {}. Delete the rest of the folder yourself",
            self.0.display()
        )
    }
}

/// The refusals of `git worktree remove`, for systems where Git must not delete the files.
/// It also refuses submodules, which the checks for nested checkouts and submodule data
/// already do.
fn check_worktree(repo: &Path, path: &Path, force: bool) -> Result<()> {
    if platform::GIT_DELETES_LINKS {
        return Ok(());
    }
    let records = crate::worktrees::records(repo)?;
    let record = records.iter().skip(1).find(|record| record.path == path);
    let path = path.display();
    let record = record.with_context(|| format!("{path} is not a linked worktree"))?;
    ensure!(!record.locked, "Refusing to remove locked worktree {path}");
    if force {
        return Ok(());
    }
    let status = [
        "status",
        "--porcelain",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ];
    ensure!(
        git(&record.path, &status)?.is_empty(),
        "Refusing to remove worktree {path}: it contains uncommitted changes"
    );
    Ok(())
}

fn gone(path: &Path) -> bool {
    matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

fn remove_worktree(repo: &Path, path: &Path, force: bool, inspected: &[PathBuf]) -> Result<()> {
    if !platform::GIT_DELETES_LINKS {
        check_worktree(repo, path, force)?;
        crate::worktrees::ensure_removable(path, inspected)?;
        // Git then finds no folder and only drops the registration. Git for Windows up to
        // 2.45 needs the folder around it for that.
        platform::remove_tree(path).with_context(|| {
            format!(
                "Cannot delete all of {}. Delete the rest of the folder yourself, then run \
                 `git worktree prune` in {}",
                path.display(),
                repo.display()
            )
        })?;
    }
    let mut args = vec![OsStr::new("worktree"), OsStr::new("remove")];
    if force {
        args.push(OsStr::new("--force"));
    }
    args.extend([OsStr::new("--"), path.as_os_str()]);
    crate::git::checkout_git(repo, &args)?;
    ensure!(
        gone(path),
        "Git no longer knows the worktree {}, but the folder still exists",
        path.display()
    );
    Ok(())
}

/// Remove just one linked checkout, after the same local and remote checks as delete.
pub fn remove_checkout(
    ctx: &Loaded,
    repo: &Repo,
    selected: &crate::worktrees::Checkout,
    a: &ArgMatches,
) -> Result<()> {
    let evaluate_target = || -> Result<bool> {
        let records = crate::worktrees::records(&repo.path)?;
        let record = records
            .iter()
            .skip(1)
            .find(|r| r.path == selected.path)
            .context("Linked worktree disappeared")?;
        ensure!(
            record.branch == selected.branch && record.head == selected.head,
            "Worktree changed"
        );
        ensure!(
            !record.locked,
            "Refusing to remove locked worktree {}",
            record.path.display()
        );
        ensure!(
            !record.prunable,
            "Refusing to remove prunable worktree {}",
            record.path.display()
        );
        if let Some(nested) = records
            .iter()
            .find(|other| other.path != record.path && other.path.starts_with(&record.path))
        {
            bail!(
                "Refusing to remove {}: it contains registered worktree {}",
                record.path.display(),
                nested.path.display()
            );
        }
        crate::worktrees::ensure_removable(&record.path, &[])?;
        let common = crate::worktrees::git_common(&repo.path)?;
        let tree = inspect_one(record, false, Some(&common));
        ensure!(
            !tree.inspection_failed,
            "Cannot inspect worktree {}",
            record.path.display()
        );
        let dirty = tree.dirty;
        let unpushed = !git(
            &record.path,
            &["log", "HEAD", "--not", "--remotes", "-1", "--format=%H"],
        )?
        .is_empty();
        let evaluation = Evaluation {
            repo: repo.clone(),
            trees: vec![tree],
            unpushed,
            stashes: git(&record.path, &["stash", "list", "--format=%gd"])?
                .lines()
                .count(),
            last: None,
            cutoff: None,
            origin: git(&repo.path, &["remote", "get-url", "origin"])
                .context("Refusing to remove a worktree without an origin")?,
        };
        if let Some(reason) = evaluation
            .local_gate(a)
            .or_else(|| evaluation.check_remote(ctx))
        {
            bail!("Refusing to remove worktree: {reason}");
        }
        Ok(dirty)
    };
    evaluate_target()?;
    let mut removed = false;
    if flag(a, "dry-run") {
        let path = printable(&selected.path.to_string_lossy());
        Mark::Info.say(format!("Would remove worktree {path}"));
    } else if confirm(
        a,
        &format!("Type \"yes\" to remove {}", selected.path.display()),
    )? {
        let dirty = evaluate_target()?;
        platform::ensure_unused(&selected.path)?;
        remove_worktree(&repo.path, &selected.path, dirty, &[])?;
        layout::invalidate()?;
        removed = true;
    }
    crate::output::result(
        a,
        serde_json::json!({"path":selected.path.to_str(),"removed":removed}),
    )
}
pub fn empties(ctx: &Loaded) -> Result<Vec<PathBuf>> {
    fn visit(p: &Path, d: usize, out: &mut Vec<PathBuf>) -> Result<bool> {
        if d > layout::MAX_DEPTH || p.join(".git").symlink_metadata().is_ok() {
            return Ok(false);
        }
        let Ok(entries) = fs::read_dir(p) else {
            return Ok(false);
        };
        let mut paths = vec![];
        for e in entries {
            let e = e?;
            if !e.file_type()?.is_dir() {
                return Ok(false);
            }
            paths.push(e.path());
        }
        paths.sort();
        let mut empty = true;
        for child in paths {
            empty &= visit(&child, d + 1, out)?;
        }
        if empty {
            out.push(p.into());
        }
        Ok(empty)
    }
    let mut out = vec![];
    for f in ctx.cfg.forges.values() {
        visit(&ctx.forge_dir(f)?, 0, &mut out)?;
    }
    Ok(out)
}
pub fn prune(ctx: &Loaded) -> Result<()> {
    for p in empties(ctx)? {
        let _ = fs::remove_dir(p);
    }
    Ok(())
}
fn confirm(a: &ArgMatches, prompt: &str) -> Result<bool> {
    if flag(a, "yes") {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        Mark::Info.say("Aborted — nothing deleted.");
        return Ok(false);
    }
    let answer: String = dialoguer::Input::with_theme(&*color::theme())
        .with_prompt(printable(prompt))
        .interact_text()?;
    Ok(answer.trim() == "yes")
}
pub fn delete(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let r = layout::parse(strarg(a, "slug").unwrap())?
        .resolve(ctx)?
        .with_local_spelling(ctx)?;
    ensure!(
        r.path.join(".git").exists(),
        "No local repo at {}",
        r.path.display()
    );
    let e = evaluate(r, None)?.context("Refusing to delete a repository without an origin")?;
    let mut out = crate::output::progress(a);
    let line = format!("{}  {}", e.repo.qualified(), e.repo.path.display());
    writeln!(out, "{}", printable(&line))?;
    let mut details = e.details();
    if e.unpushed {
        let branches = git(
            &e.repo.path,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        )?;
        let branches = branches
            .lines()
            .filter(|b| {
                git(
                    &e.repo.path,
                    &["log", b, "--not", "--remotes", "-1", "--format=%H"],
                )
                .is_ok_and(|s| !s.is_empty())
            })
            .collect::<Vec<_>>();
        details.push(if branches.is_empty() {
            "unpushed commits".into()
        } else {
            format!("unpushed commits on {}", branches.join(", "))
        });
    }
    if e.stashes > 0 {
        details.push(format!(
            "{} stash{}",
            e.stashes,
            if e.stashes == 1 { "" } else { "es" }
        ));
    }
    let blocker = e
        .check_remote(ctx)
        .or_else(|| e.local_gate(a))
        .or_else(|| e.nested_gate());
    details.retain(|d| {
        !blocker.as_ref().is_some_and(|b| {
            b == d
                || (d.starts_with("cannot inspect worktree ")
                    && b.starts_with("cannot inspect worktree: "))
                || (d.starts_with("external worktree ") && b.starts_with("external worktree: "))
        })
    });
    if !details.is_empty() {
        let details = printable(&details.join("; "));
        writeln!(out, "  worktree and local state: {details}")?;
    }
    writeln!(out)?;
    if let Some(r) = blocker {
        bail!("Refusing to delete — {r}.")
    }
    let mut deleted = false;
    if flag(a, "dry-run") {
        Mark::Info.say("Dry run — nothing deleted.");
    } else if confirm(
        a,
        &format!("Type \"yes\" to delete {} locally", e.repo.slug()),
    )? {
        e.remove(ctx, a, false, &|| None)?;
        prune(ctx)?;
        deleted = true;
    }
    crate::output::result(
        a,
        serde_json::json!({"path":e.repo.path.to_str(),"details":details,"deleted":deleted}),
    )
}
fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |now| now.as_secs() as i64)
}
fn idle_limit(a: &ArgMatches) -> Result<u32> {
    Ok(strarg(a, "days").unwrap_or("365").parse()?)
}
/// What a cleanup would delete, and which idle repositories it keeps for which reason.
#[derive(Default)]
pub struct Plan {
    pub candidates: Vec<Evaluation>,
    pub kept: Vec<(Evaluation, String)>,
    pub failures: Vec<(Repo, anyhow::Error)>,
}
pub fn plan(ctx: &Loaded, a: &ArgMatches, repos: Vec<Repo>) -> Result<Plan> {
    let cutoff = unix_now() - i64::from(idle_limit(a)?) * 86400;
    let mut plan = Plan::default();
    let repos = tags::select(repos, a, None)?;
    let results = crate::git::parallel(&repos, 10, |r| -> Result<_> {
        let Some(e) = evaluate(r.clone(), Some(cutoff))? else {
            return Ok(None);
        };
        let reason = if tags::frozen(&r.path)? {
            Some("frozen".into())
        } else {
            e.local_gate(a)
                .or_else(|| e.check_remote(ctx))
                .or_else(|| e.nested_gate())
        };
        Ok(Some((e, reason)))
    });
    for (repo, result) in repos.into_iter().zip(results) {
        match result {
            Ok(Some((e, Some(reason)))) => plan.kept.push((e, reason)),
            Ok(Some((e, None))) => plan.candidates.push(e),
            Ok(None) => {}
            Err(error) => plan.failures.push((repo, error)),
        }
    }
    plan.candidates.sort_by_key(|e| e.last);
    plan.kept.sort_by_key(|(e, _)| e.last);
    Ok(plan)
}
pub fn cleanup(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let days = idle_limit(a)?;
    let Plan {
        candidates,
        kept,
        failures,
    } = plan(ctx, a, layout::cached(ctx, a)?)?;
    let mut out = crate::output::progress(a);
    let mut report = serde_json::json!({
        "candidates": candidates.iter().map(|e| e.repo.path.to_str()).collect::<Vec<_>>(),
        "kept": kept.iter().map(|(e, reason)| serde_json::json!({"path":e.repo.path.to_str(),"reason":reason})).collect::<Vec<_>>(),
        "errors": failures.iter().map(|(r, e)| serde_json::json!({"path":r.path.to_str(),"error":e.to_string()})).collect::<Vec<_>>(),
        "deleted": [],
    });
    if !candidates.is_empty() {
        writeln!(
            out,
            "{} repo(s) eligible for cleanup (idle {days}+ days, remote exists)\n",
            candidates.len()
        )?;
        for e in &candidates {
            let mut details = e.details();
            if e.unpushed {
                details.push("unpushed".into());
            }
            if e.stashes > 0 {
                details.push(format!("stashed:{}", e.stashes));
            }
            let flags = if details.is_empty() {
                String::new()
            } else {
                format!("  {}", printable(&details.join(" ")))
            };
            writeln!(
                out,
                "  {}  {}d idle{flags}  {}",
                color::progress(a, color::NAME, e.repo.qualified()),
                e.idle_days(),
                color::progress(a, color::DIM, e.repo.path.display())
            )?;
        }
        writeln!(out)?;
    }
    if !kept.is_empty() {
        writeln!(
            out,
            "{} idle repo(s) kept (frozen or not safe to delete):",
            kept.len()
        )?;
        for (e, mut reason) in kept {
            if !reason.starts_with("cannot inspect worktree: ") {
                for tree in e.trees.iter().filter(|t| t.inspection_failed) {
                    reason.push_str(&format!(
                        "; cannot inspect worktree {}",
                        tree.path.display()
                    ));
                }
            }
            writeln!(
                out,
                "  {}  {}d idle — {}",
                color::progress(a, color::NAME, e.repo.qualified()),
                e.idle_days(),
                printable(&reason)
            )?;
        }
        writeln!(out)?;
    }
    if !failures.is_empty() {
        writeln!(out, "{} repo(s) kept (evaluation failed):", failures.len())?;
        for (repo, error) in failures {
            writeln!(
                out,
                "  {} — {}",
                color::progress(a, color::NAME, repo.qualified()),
                printable(&error.to_string())
            )?;
        }
        writeln!(out)?;
    }
    if flag(a, "dry-run") {
        let dirs = empties(ctx)?;
        report["emptyFolders"] =
            serde_json::json!(dirs.iter().map(|p| p.to_str()).collect::<Vec<_>>());
        if !dirs.is_empty() {
            writeln!(out, "{} empty folder(s) would be removed:", dirs.len())?;
            for p in dirs {
                writeln!(out, "  {}", printable(&p.to_string_lossy()))?;
            }
            writeln!(out)?;
        }
        Mark::Info.say(if candidates.is_empty() {
            "Nothing to delete."
        } else {
            "Dry run — nothing deleted."
        });
        return crate::output::result(a, report);
    }
    if !candidates.is_empty() && !confirm(a, "Type \"yes\" to delete these repositories locally")? {
        return crate::output::result(a, report);
    }
    let mut deleted = vec![];
    for e in candidates {
        let path = e.repo.path.to_str();
        if e.remove(ctx, a, true, &|| None)? {
            deleted.push(json!(path));
        } else {
            let shown = printable(&e.repo.path.to_string_lossy());
            let line = format!("Kept {shown}: frozen");
            writeln!(out, "{}", Mark::Info.progress(a, line))?;
            let kept = report["kept"].as_array_mut().unwrap();
            kept.push(json!({"path":path,"reason":"frozen"}));
        }
    }
    prune(ctx)?;
    report["deleted"] = json!(deleted);
    crate::output::result(a, report)
}
