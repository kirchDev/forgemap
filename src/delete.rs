use crate::{
    color::{self, Mark},
    config::{Loaded, flag, strarg},
    git::{checkout_bytes, checkout_path, git, look_up},
    layout::{self, Repo},
    output::printable,
    platform,
    projects::Projects,
    tags,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::ArgMatches;
use serde_json::json;
use std::{
    cell::Cell,
    ffi::OsStr,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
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
    /// A folder with files that `git status` does not show.
    hidden: Option<PathBuf>,
    detached: bool,
    submodules: bool,
    branch: Option<String>,
    /// Only for a linked worktree of the repository.
    git_dir: Option<Identity>,
}
struct Evaluation {
    repo: Repo,
    trees: Vec<Tree>,
    unpushed: bool,
    stashes: usize,
    /// When the last commit was made, if that is known.
    last: Option<i64>,
    origin: String,
    /// The newest last commit that still counts as idle.
    cutoff: Option<i64>,
    git_dir: Identity,
}

/// Tells a folder from a later one at the same path. The number of a deleted folder can
/// return, so the time of its creation counts too, where the file system has one.
pub(crate) type Identity = (u64, Option<SystemTime>);

/// A removal that ended after some worktrees were gone.
#[derive(Debug)]
struct Stopped {
    reason: String,
    worktrees: Vec<PathBuf>,
}

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let paths = self.worktrees.iter();
        let paths: Vec<_> = paths.map(|p| printable(&p.to_string_lossy())).collect();
        let reason = self.reason.trim_end_matches('.');
        write!(f, "{reason}. Already removed: {}", paths.join(", "))
    }
}

impl std::error::Error for Stopped {}

impl Stopped {
    fn report(&self) -> serde_json::Value {
        self.worktrees.iter().map(|path| path.to_str()).collect()
    }
}

#[derive(Debug)]
struct Refusal {
    reason: String,
    message: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refusal {}

pub(crate) fn git_dir(checkout: &Path) -> Result<Identity> {
    let dir = checkout_path(
        checkout,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    )?;
    directory_identity(&dir)
}

pub(crate) fn directory_identity(dir: &Path) -> Result<Identity> {
    let mut number = DefaultHasher::new();
    same_file::Handle::from_path(dir)?.hash(&mut number);
    Ok((number.finish(), fs::metadata(dir)?.created().ok()))
}

fn inspect(p: &Path) -> Result<Vec<Tree>> {
    let root = platform::canonicalize(p)?;
    let mut records = crate::worktrees::records(p)?;
    if records.first().is_none_or(|t| t.path != root) {
        // A linked checkout owns only its own working directory.
        records.retain(|t| t.path == root);
    }
    let common = crate::worktrees::git_common(p).ok();
    let mut out: Vec<_> = records
        .iter()
        .map(|record| inspect_one(record, !record.path.starts_with(&root), common.as_deref()))
        .collect();
    ensure!(!out.is_empty(), "Cannot inspect worktrees");
    for tree in out.iter_mut().skip(1).filter(|tree| !tree.prunable) {
        tree.git_dir = git_dir(&tree.path).ok();
        tree.inspection_failed |= tree.git_dir.is_none();
    }
    Ok(out)
}
fn inspect_one(record: &crate::worktrees::Checkout, external: bool, common: Option<&Path>) -> Tree {
    let mut tree = Tree {
        path: record.path.clone(),
        external,
        locked: record.locked,
        prunable: record.prunable,
        branch: record.branch.clone(),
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
        let status = [
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ];
        self.dirty = !git(p, &status)?.is_empty();
        if !self.dirty {
            self.hidden = files_in_unused_submodule(p)?;
            self.dirty = self.hidden.is_some();
        }
        self.detached = record.detached
            && !git(
                p,
                &["log", "HEAD", "--not", "--remotes", "-1", "--format=%H"],
            )?
            .is_empty();
        self.submodules = has_submodules(p)?;
        Ok(())
    }
    fn changes(&self) -> String {
        match &self.hidden {
            Some(dir) => format!("{} (a submodule that is not checked out)", dir.display()),
            None => self.path.display().to_string(),
        }
    }
}

/// Git does not look into the folder of a submodule that is not checked out.
fn files_in_unused_submodule(checkout: &Path) -> Result<Option<PathBuf>> {
    let entries = checkout_bytes(checkout, &["ls-files", "--stage", "-z"])?;
    for entry in entries.split(|byte| *byte == 0) {
        let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        if !entry.starts_with(b"160000 ") {
            continue;
        }
        let dir = platform::native(checkout.join(platform::git_path(&entry[tab + 1..])));
        // The other checks cover a checkout, and a file or a link in its place.
        if dir.symlink_metadata().is_ok_and(|meta| meta.is_dir())
            && dir.join(".git").symlink_metadata().is_err()
            && contains_file(&dir)?
        {
            return Ok(Some(dir));
        }
    }
    Ok(None)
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
    // Last, so that it belongs to the repository that stays there.
    let git_dir = git_dir(p)?;
    Ok(Some(Evaluation {
        repo,
        trees,
        unpushed,
        stashes,
        last,
        origin,
        cutoff,
        git_dir,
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
                v.push(format!("uncommitted changes in {}", t.changes()))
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
            let dirty = self.trees.iter().filter(|t| t.dirty);
            let dirty: Vec<_> = dirty.map(Tree::changes).collect();
            if !dirty.is_empty() {
                return Some(format!("uncommitted changes in {}", dirty.join(", ")));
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
    /// The user confirmed the repository that was there before.
    fn replaced_by(&self, now: &Self) -> Option<String> {
        (self.origin != now.origin || self.git_dir != now.git_dir)
            .then(|| "another repository is there now, or its origin changed".into())
    }
    /// Whether the linked worktrees are still those of the report, except for the removed ones.
    fn same_worktrees(&self, now: &Self, removed: &[&PathBuf]) -> bool {
        let linked = |e: &Self| -> Vec<_> {
            let trees = e.trees.iter().skip(1);
            trees
                .map(|t| (t.path.clone(), t.branch.clone(), t.git_dir))
                .collect()
        };
        let mut shown = linked(self);
        shown.retain(|(path, ..)| !removed.contains(&path));
        let now = linked(now);
        shown.len() == now.len() && now.iter().all(|tree| shown.contains(tree))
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
    fn remove(&self, ctx: &Loaded, a: &ArgMatches, keep_frozen: bool) -> Result<bool> {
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
        let kept = |reason: String| {
            anyhow!(Refusal {
                message: format!("Kept {}: {reason}", self.repo.path.display()),
                reason,
            })
        };
        let recheck = |removed: &[&PathBuf]| -> Result<Self> {
            let now = evaluate(current.clone(), None)?.context("Repository changed")?;
            let changed = || {
                (!self.same_worktrees(&now, removed)).then(|| "its worktrees changed".to_owned())
            };
            let reason = self.replaced_by(&now).or_else(|| now.local_gate(a));
            let revived = || self.revived(&now);
            match reason.or_else(changed).or_else(revived) {
                Some(reason) => Err(kept(reason)),
                None => Ok(now),
            }
        };
        let now = recheck(&[])?;
        if let Some(reason) = now.check_remote(ctx) {
            return Err(kept(reason));
        }
        let mut targets: Vec<_> = now.trees.iter().filter(|t| t.external).collect();
        // A worktree in another one goes first. Git may not find its registration after the
        // folder around it is gone.
        targets.sort_by_key(|t| std::cmp::Reverse(t.path.components().count()));
        let mut targets: Vec<_> = targets.iter().map(|t| &t.path).collect();
        if !targets.is_empty()
            && let Some(reason) = now.nested_gate()
        {
            return Err(kept(reason));
        }
        targets.push(&self.repo.path);
        for path in &targets {
            platform::ensure_unused(path)?;
        }
        let inspected: Vec<_> = now.trees.iter().map(|t| t.path.clone()).collect();
        let started = Cell::new(0);
        let remove_next = |removed: usize| -> Result<bool> {
            let path = targets[removed];
            let finish =
                (path == &self.repo.path).then(|| crate::t3::before_delete(ctx, path, now.git_dir));
            // The forge and the steps above take time, so check again directly before the
            // removal. A short window remains. Git sees new files, so its part comes after
            // the search for repositories in ignored folders.
            crate::worktrees::ensure_removable(&platform::canonicalize(path)?, &inspected)
                .map_err(|e| kept(e.to_string()))?;
            if keep_frozen && tags::frozen(&self.repo.path)? {
                ensure!(removed == 0, kept("frozen".into()));
                return Ok(false);
            }
            let last = recheck(&targets[..removed])?;
            if let Some(tree) = last.trees.iter().find(|t| t.external && t.path == *path) {
                started.set(removed + 1);
                remove_worktree(&self.repo.path, path, tree.dirty)?;
                return Ok(true);
            }
            let deleted = platform::remove_tree(path);
            layout::invalidate();
            deleted.with_context(|| {
                format!(
                    "Cannot delete all of {}. Delete the rest of the folder yourself",
                    path.display()
                )
            })?;
            if let Some(finish) = finish {
                finish();
            }
            Ok(true)
        };
        for removed in 0..targets.len() {
            let result = remove_next(removed);
            // The last step can fail although its worktree is gone.
            let worktrees = targets[..started.get()].iter().filter(|path| gone(path));
            let worktrees: Vec<_> = worktrees.map(|path| path.to_path_buf()).collect();
            match result {
                Ok(true) => {}
                Err(e) if !worktrees.is_empty() => bail!(Stopped {
                    reason: format!("{e:#}"),
                    worktrees,
                }),
                result => return result,
            }
        }
        Ok(true)
    }
}
fn gone(path: &Path) -> bool {
    matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// Call this right after the checks. `force` is for changes that the user wants to lose.
fn remove_worktree(repo: &Path, path: &Path, force: bool) -> Result<()> {
    if !platform::GIT_DELETES_LINKS {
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
    let refuse = |reason: Option<String>| match reason {
        Some(reason) => bail!("Refusing to remove worktree: {reason}"),
        None => Ok(()),
    };
    let evaluate_target = || -> Result<Evaluation> {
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
            git_dir: git_dir(&record.path)?,
        };
        refuse(evaluation.local_gate(a))?;
        Ok(evaluation)
    };
    let first = evaluate_target()?;
    refuse(first.check_remote(ctx))?;
    let mut removed = false;
    if flag(a, "dry-run") {
        let path = printable(&selected.path.to_string_lossy());
        Mark::Info.say(format!("Would remove worktree {path}"));
    } else if confirm(
        a,
        &format!("Type \"yes\" to remove {}", selected.path.display()),
    )? {
        let now = evaluate_target()?;
        refuse(first.replaced_by(&now).or_else(|| now.check_remote(ctx)))?;
        platform::ensure_unused(&selected.path)?;
        // Once more after the slow steps. Only the removal may follow.
        let last = evaluate_target()?;
        refuse(first.replaced_by(&last))?;
        remove_worktree(&repo.path, &selected.path, last.trees[0].dirty)?;
        layout::invalidate();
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
    if !(crate::output::input_allowed() && std::io::stdin().is_terminal()) {
        Mark::Info.say("Aborted — nothing deleted.");
        return Ok(false);
    }
    let answer: String = dialoguer::Input::with_theme(&*color::theme())
        .with_prompt(printable(prompt))
        .interact_text()?;
    Ok(answer.trim() == "yes")
}
pub fn delete(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let input = strarg(a, "slug").unwrap();
    let r = match layout::parse(input) {
        Ok(slug) => slug.resolve(ctx)?.with_local_spelling(ctx)?,
        Err(error) => layout::find_refused(ctx, input)?.ok_or(error)?,
    };
    let path = r.path.clone();
    let mut details = vec![];
    let deleted = match delete_checkout(ctx, a, r, &mut details) {
        Ok(deleted) => deleted,
        Err(error) => {
            let stopped = error.downcast_ref::<Stopped>();
            let reason = if let Some(stopped) = stopped {
                stopped.reason.clone()
            } else if let Some(refusal) = error.downcast_ref::<Refusal>() {
                let reason = &refusal.reason;
                details.retain(|detail| !explains_refusal(detail, reason));
                reason.clone()
            } else {
                format!("{error:#}")
            };
            let mut report = json!({
                "path": path.to_str(), "details": details, "deleted": false, "error": reason,
            });
            if let Some(stopped) = stopped {
                report["removedWorktrees"] = stopped.report();
            }
            let _ = crate::output::result(a, report);
            return Err(error);
        }
    };
    if deleted {
        prune(ctx)?;
    }
    crate::output::result(
        a,
        json!({"path":path.to_str(),"details":details,"deleted":deleted}),
    )
}

fn explains_refusal(detail: &str, reason: &str) -> bool {
    detail == reason
        || [
            ("cannot inspect worktree ", "cannot inspect worktree: "),
            ("external worktree ", "external worktree: "),
            ("uncommitted changes in ", "uncommitted changes in "),
        ]
        .iter()
        .any(|(detail_prefix, reason_prefix)| {
            detail.starts_with(detail_prefix) && reason.starts_with(reason_prefix)
        })
        || (reason == "unpushed commits" && detail.starts_with("unpushed commits on "))
        || reason
            .strip_prefix("stashed work (")
            .and_then(|stash| stash.strip_suffix(')'))
            == Some(detail)
}

fn delete_checkout(
    ctx: &Loaded,
    a: &ArgMatches,
    r: Repo,
    details: &mut Vec<String>,
) -> Result<bool> {
    ensure!(
        r.path.join(".git").exists(),
        "No local repo at {}",
        r.path.display()
    );
    ensure!(
        !crate::git::is_mirror(&r.path),
        "{} is a mirror",
        r.path.display()
    );
    let e = evaluate(r, None)?.context("Refusing to delete a repository without an origin")?;
    let mut out = crate::output::progress(a);
    let line = format!("{}  {}", e.repo.qualified(), e.repo.path.display());
    writeln!(out, "{}", printable(&line))?;
    *details = e.details();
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
    if let Some(reason) = blocker {
        bail!(Refusal {
            message: format!("Refusing to delete — {reason}."),
            reason,
        });
    }
    if flag(a, "dry-run") {
        Mark::Info.say("Dry run — nothing deleted.");
        return Ok(false);
    }
    if confirm(
        a,
        &format!("Type \"yes\" to delete {} locally", e.repo.slug()),
    )? {
        return e.remove(ctx, a, false);
    }
    Ok(false)
}
pub fn cleanup(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let days = strarg(a, "days").unwrap_or("365").parse::<u32>()?;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_secs() as i64;
    let mut candidates = vec![];
    let mut kept = vec![];
    let mut mirrors = vec![];
    let mut repos = layout::cached(ctx, a)?;
    let projects = Projects::read(&repos);
    // A main checkout owns its worktrees even when a cleanup filter excludes it.
    repos.retain(|repo| {
        projects
            .project(repo)
            .is_none_or(|main| crate::git::checkout_command(&main.path).is_err())
    });
    let mut repos = tags::select(repos, a, None)?;
    repos.retain(|repo| {
        if crate::git::is_mirror(&repo.path) {
            mirrors.push(repo.clone());
            false
        } else {
            true
        }
    });
    let results = crate::git::parallel(&repos, 10, |r| -> Result<_> {
        let Some(e) = evaluate(r.clone(), Some(now - i64::from(days) * 86400))? else {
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
    let mut failures = vec![];
    for (repo, result) in repos.iter().zip(results) {
        match result {
            Ok(Some((e, Some(reason)))) => kept.push((e, reason)),
            Ok(Some((e, None))) => candidates.push(e),
            Ok(None) => {}
            Err(error) => failures.push((repo, error)),
        }
    }
    candidates.sort_by_key(|e| e.last);
    kept.sort_by_key(|(e, _)| e.last);
    let mut out = crate::output::progress(a);
    let mut report = serde_json::json!({
        "candidates": candidates.iter().map(|e| e.repo.path.to_str()).collect::<Vec<_>>(),
        "kept": kept.iter().map(|(e, reason)| serde_json::json!({"path":e.repo.path.to_str(),"reason":reason}))
            .chain(mirrors.iter().map(|repo| serde_json::json!({"path":repo.path.to_str(),"reason":"mirror"})))
            .collect::<Vec<_>>(),
        "errors": failures.iter().map(|(r, e)| serde_json::json!({"path":r.path.to_str(),"error":e.to_string()})).collect::<Vec<_>>(),
        "deleted": [],
    });
    for repo in mirrors {
        writeln!(out, "{} — mirror", printable(&repo.qualified()))?;
    }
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
                (now - e.last.unwrap_or_default()) / 86400,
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
                (now - e.last.unwrap_or_default()) / 86400,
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
        let removed = e.remove(ctx, a, true);
        if let Err(error) = &removed {
            // Repositories before this one can be gone already.
            let stopped = error.downcast_ref::<Stopped>();
            let reason = stopped.map_or_else(|| format!("{error:#}"), |s| s.reason.clone());
            let errors = report["errors"].as_array_mut().unwrap();
            errors.push(json!({"path":path,"error":reason}));
            report["deleted"] = json!(deleted);
            if let Some(stopped) = stopped {
                report["removedWorktrees"] = stopped.report();
            }
            crate::output::result(a, report)?;
            return removed.map(|_| ());
        }
        if removed? {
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
