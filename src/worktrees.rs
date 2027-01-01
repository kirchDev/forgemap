use crate::{
    color::{self, Mark, out},
    config::{Loaded, link_out_of, physical, strarg},
    git::{checkout_bytes, checkout_git, checkout_path, git, pool},
    layout::{self, Repo},
    output::printable,
    platform,
    projects::{Head, Projects, line, same},
    tree,
};
use anstyle::Style;
use anyhow::{Context, Error, Result, bail, ensure};
use clap::ArgMatches;
use std::{
    collections::HashSet,
    env,
    ffi::OsStr,
    fs,
    io::{ErrorKind, IsTerminal},
    path::{Component, Path, PathBuf},
};

#[derive(Debug)]
pub struct Checkout {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub detached: bool,
    pub locked: bool,
    pub prunable: bool,
}

impl Checkout {
    fn label(&self) -> String {
        match &self.branch {
            Some(branch) => branch.clone(),
            None => format!("detached HEAD {}", self.head.as_deref().unwrap_or("?")),
        }
    }

    fn accessible(&self, common: &Path) -> bool {
        !self.prunable
            && self.path.is_dir()
            && git_common(&self.path).is_ok_and(|dir| dir == common)
    }
}

pub fn git_common(path: &Path) -> Result<PathBuf> {
    checkout_path(
        path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
}

/// Check the directories an operation would move or remove, including ignored ones.
/// A nested Git marker may belong to a repository outside the configured layout.
pub fn ensure_no_nested_checkouts(root: &Path, allowed: &[PathBuf]) -> Result<()> {
    walk_nested(root, allowed, false)
}

/// The same check before a removal. It also finds repositories without a Git marker,
/// and those inside the `.git` directory.
pub fn ensure_removable(root: &Path, allowed: &[PathBuf]) -> Result<()> {
    walk_nested(root, allowed, true)
}

/// Git's own data in `.git`. A branch name can make any folder in `refs` and `logs`,
/// and submodule data has its own check.
const GIT_DATA: [&str; 5] = ["logs", "modules", "objects", "refs", "worktrees"];

fn walk_nested(root: &Path, allowed: &[PathBuf], removal: bool) -> Result<()> {
    let nested = |dir: &Path| {
        format!(
            "{} contains another repository or checkout at {}. Move or delete it first",
            root.display(),
            dir.display()
        )
    };
    let known = |dir: &Path| dir == root || allowed.iter().any(|path| path == dir);
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        // Only the .git directory of a known checkout gets here.
        let metadata = dir.file_name().is_some_and(platform::is_git_marker);
        let mut bare_parts = 0;
        let entries = fs::read_dir(&dir)
            .with_context(|| format!("Cannot inspect {} for nested checkouts", dir.display()))?;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let is = |other: &&str| {
                name.to_str()
                    .is_some_and(|name| platform::same_name(name, other))
            };
            if platform::is_git_marker(&name) {
                ensure!(known(&dir), nested(&dir));
                if !removal {
                    continue;
                }
            }
            if ["HEAD", "objects", "refs"].iter().any(is) {
                bare_parts += 1;
            }
            if entry.file_type()?.is_dir() && !(metadata && GIT_DATA.iter().any(is)) {
                pending.push(entry.path());
            }
        }
        if removal && bare_parts == 3 && !metadata && is_bare(&dir) {
            let owner = allowed
                .iter()
                .map(PathBuf::as_path)
                .chain([root])
                .filter(|tree| dir.starts_with(tree))
                .max_by_key(|tree| tree.components().count())
                .unwrap_or(root);
            ensure!(
                is_committed(owner, &dir)?,
                if known(&dir) {
                    format!(
                        "{} also contains the files of a bare repository (HEAD, objects, refs and others). Move them out first",
                        dir.display()
                    )
                } else {
                    nested(&dir)
                }
            );
        }
    }
    Ok(())
}

/// Git may reach these folders through symbolic links.
pub fn is_bare(dir: &Path) -> bool {
    !dir.join("HEAD").is_dir() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

/// Whether there is a link at `path` or below it. Git records a junction as a folder.
fn has_links(path: &Path) -> Result<bool> {
    let mut pending = vec![path.to_owned()];
    while let Some(path) = pending.pop() {
        let meta = match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            meta => meta?,
        };
        if meta.is_symlink() {
            return Ok(true);
        }
        if meta.is_dir() {
            for entry in fs::read_dir(&path)? {
                pending.push(entry?.path());
            }
        }
    }
    Ok(false)
}

/// Whether a bare repository consists only of unchanged files of the current commit,
/// like the test data of a Git tool. The checkout around it then covers its content.
fn is_committed(checkout: &Path, dir: &Path) -> Result<bool> {
    // In the root of a checkout, the other files belong to the checkout.
    let parts: &[&str] = if dir == checkout {
        &["HEAD", "objects", "packed-refs", "refs", "reftable"]
    } else {
        &[""]
    };
    let mut specs = vec![std::ffi::OsString::from("--")];
    for part in parts {
        // A link can lead to data that is not committed.
        if has_links(&dir.join(part))? {
            return Ok(false);
        }
        let mut spec = std::ffi::OsString::from(":(literal)");
        let path = dir.strip_prefix(checkout)?.join(part);
        match path.to_str() {
            Some(text) => spec.push(platform::git_text(text)),
            None => spec.push(path),
        }
        specs.push(spec);
    }
    let run = |args: &[&str]| {
        let args = args.iter().map(OsStr::new);
        let args: Vec<_> = args.chain(specs.iter().map(|s| s.as_os_str())).collect();
        checkout_git(checkout, &args)
    };
    let files = run(&["ls-files", "--stage"])?;
    // Where links are not enabled, Git writes a committed one as a file.
    // Of a submodule, it does not record the files.
    let complete = !files.is_empty()
        && !files
            .lines()
            .any(|file| file.starts_with("120000 ") || file.starts_with("160000 "));
    Ok(complete
        && run(&[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignored",
        ])?
        .is_empty())
}

/// Return the relative paths of this repository's nested worktrees that can move with it.
pub fn nested_to_repair(root: &Path) -> Result<Vec<PathBuf>> {
    let root = platform::canonicalize(root)?;
    let common = git_common(&root)?;
    let allowed = records(&root)?
        .into_iter()
        .filter(|tree| {
            tree.path != root && tree.path.starts_with(&root) && tree.accessible(&common)
        })
        .map(|tree| tree.path)
        .collect::<Vec<_>>();
    ensure_no_nested_checkouts(&root, &allowed)?;
    allowed
        .into_iter()
        .map(|path| Ok(path.strip_prefix(&root)?.to_owned()))
        .collect()
}

pub fn records(repo: &Path) -> Result<Vec<Checkout>> {
    let list = checkout_bytes(repo, &["worktree", "list", "--porcelain", "-z"])?;
    ensure!(list.ends_with(b"\0\0"), "Cannot inspect worktrees");
    let fields = list.split(|byte| *byte == 0).collect::<Vec<_>>();
    fields
        .split(|field| field.is_empty())
        .filter(|record| !record.is_empty())
        .map(|record| {
            let path = record[0]
                .strip_prefix(b"worktree ")
                .context("Invalid worktree list")?;
            let path = platform::git_path(path);
            let mut tree = Checkout {
                path,
                branch: None,
                head: None,
                detached: false,
                locked: false,
                prunable: false,
            };
            for &s in &record[1..] {
                if let Some(branch) = s.strip_prefix(b"branch refs/heads/") {
                    tree.branch = Some(std::str::from_utf8(branch)?.into());
                } else if let Some(head) = s.strip_prefix(b"HEAD ") {
                    tree.head = Some(std::str::from_utf8(head)?.into());
                } else if s == b"detached" {
                    tree.detached = true;
                } else if s == b"locked" || s.starts_with(b"locked ") {
                    tree.locked = true;
                } else if s == b"prunable" || s.starts_with(b"prunable ") {
                    tree.prunable = true;
                }
            }
            Ok(tree)
        })
        .collect()
}

/// The checkout around the current folder.
fn current_root() -> Result<PathBuf> {
    let cwd = env::current_dir()?;
    let to_root = git(&cwd, &["rev-parse", "--show-cdup"])
        .context("Run this command inside a configured repository's checkout")?;
    Ok(cwd.join(to_root))
}

/// The repository of a checkout.
fn context(ctx: &Loaded, checkout: &Path) -> Result<Repo> {
    let trees = records(checkout)?;
    let main = &trees.first().context("No main checkout")?.path;
    let parent =
        layout_parent(ctx, &trees)?.context("The repository is outside the configured layout")?;
    Ok(Repo {
        path: main.clone(),
        ..parent
    })
}

/// Match registered checkout paths to a configured forge, preferring the main checkout.
pub fn layout_parent(ctx: &Loaded, trees: &[Checkout]) -> Result<Option<Repo>> {
    let repos = layout::scan_quietly(ctx)?.repos;
    Ok(trees.iter().find_map(|tree| {
        repos
            .iter()
            .find(|r| platform::canonicalize(&r.path).is_ok_and(|p| p == tree.path))
            .cloned()
    }))
}

fn select<'a>(
    repo: &Repo,
    trees: &'a [Checkout],
    filter: Option<&str>,
    navigating: bool,
) -> Result<&'a Checkout> {
    let common = git_common(&repo.path)?;
    let choices: Vec<_> = trees
        .iter()
        .filter(|t| !navigating || t.accessible(&common))
        .collect();
    let mut matched = choices;
    if let Some(q) = filter.filter(|q| !q.is_empty()) {
        let path = platform::canonicalize(Path::new(q)).ok();
        if let Some(t) = matched.iter().find(|t| {
            t.branch.as_deref() == Some(q)
                || t.path == Path::new(q)
                || path.as_ref() == Some(&t.path)
        }) {
            return Ok(t);
        }
        ensure!(navigating, "No linked worktree with this branch or path");
        let query = q.to_lowercase();
        matched.retain(|t| {
            t.label().to_lowercase().contains(&query)
                || t.path.to_string_lossy().to_lowercase().contains(&query)
        });
    }
    match matched.as_slice() {
        [] => bail!("No matching worktrees"),
        [one] => Ok(one),
        _ if (crate::output::input_allowed() && std::io::stdin().is_terminal())
            && std::io::stderr().is_terminal() =>
        {
            let names: Vec<_> = matched.iter().map(|t| t.description(repo)).collect();
            let index = dialoguer::Select::with_theme(&*color::theme())
                .with_prompt("Select a worktree")
                .items(&names)
                .interact()?;
            Ok(matched[index])
        }
        _ => bail!("Multiple matching worktrees. Pass a branch or checkout path."),
    }
}

pub fn path(ctx: &Loaded, query: &str) -> Result<PathBuf> {
    resolve_path(ctx, query, true)
}

fn resolve_path(ctx: &Loaded, query: &str, allow_slug_slashes: bool) -> Result<PathBuf> {
    let input = Path::new(query);
    if input.is_absolute() {
        let path = match platform::canonicalize(input) {
            Ok(path) => path,
            Err(error)
                if allow_slug_slashes
                    && error.kind() == ErrorKind::NotFound
                    && query.starts_with('/')
                    && !matches!(input.components().next(), Some(Component::Prefix(_)))
                    && fs::symlink_metadata(input)
                        .is_err_and(|e| e.kind() == ErrorKind::NotFound) =>
            {
                return Ok(layout::locate_named(ctx, query, true)?.path);
            }
            Err(error) => return Err(error.into()),
        };
        let layout = layout::scan_quietly(ctx)?;
        for repo in &layout.repos {
            if let Ok(trees) = records(&repo.path)
                && let Some(tree) = trees.iter().find(|t| t.path == path)
                && tree.accessible(&git_common(&repo.path)?)
            {
                return Ok(path);
            }
        }
        layout.report_unavailable(None);
        bail!("Path is not a configured checkout");
    }
    if let Some((slug, branch)) = query.split_once('@')
        && slug.contains('/')
        && !slug.contains("://")
        && (!allow_slug_slashes || !(query.starts_with('/') || query.ends_with('/')))
    {
        // An Azure DevOps name may contain @ itself.
        if let Ok(repo) = layout::locate(ctx, query, true) {
            return Ok(repo.path);
        }
        let (repo, branch) = match layout::locate(ctx, slug, true) {
            Ok(repo) => (repo, branch),
            Err(error) => query
                .match_indices('@')
                .skip(1)
                .find_map(|(i, _)| {
                    let repo = layout::locate(ctx, &query[..i], true).ok()?;
                    Some((repo, &query[i + 1..]))
                })
                .ok_or(error)?,
        };
        let trees = records(&repo.path)?;
        let common = git_common(&repo.path)?;
        let tree = trees
            .iter()
            .find(|t| t.branch.as_deref() == Some(branch))
            .context("Branch has no worktree")?;
        ensure!(tree.accessible(&common), "Worktree is inaccessible");
        return Ok(tree.path.clone());
    }
    let repo = if allow_slug_slashes {
        layout::locate_named(ctx, query, true)?
    } else {
        layout::locate(ctx, query, true)?
    };
    Ok(repo.path)
}

pub fn run(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    if let Some(("add", args)) = a.subcommand() {
        let from = match strarg(args, "repo") {
            Some(slug) => layout::locate_to_extend(ctx, slug)?.path,
            None => current_root()?,
        };
        let repo = context(ctx, &from)?;
        let branch = strarg(args, "branch").unwrap();
        let path = add(ctx, &repo, &from, branch, strarg(args, "base"))?;
        return crate::output::result(
            args,
            serde_json::json!({"branch":branch,"path":path.to_str()}),
        );
    }
    let repo = context(ctx, &current_root()?)?;
    let trees = records(&repo.path)?;
    if let Some(("remove", args)) = a.subcommand() {
        let linked = &trees[1..];
        let cwd = crate::git::current_checkout()?;
        if strarg(args, "target").is_none()
            && let Some(tree) = linked.iter().find(|tree| tree.path == cwd)
        {
            return crate::delete::remove_checkout(ctx, &repo, tree, args);
        }
        let filter = strarg(args, "target");
        let filter = filter.map(|target| {
            target
                .strip_prefix(&format!("{}@", repo.qualified()))
                .or_else(|| target.strip_prefix(&format!("{}@", repo.slug())))
                .unwrap_or(target)
        });
        let selected = select(&repo, linked, filter, false)?;
        return crate::delete::remove_checkout(ctx, &repo, selected, args);
    }
    let filter = strarg(a, "filter");
    if let Some(address) = filter.filter(|q| {
        !trees.iter().any(|t| t.branch.as_deref() == Some(q))
            && q.split_once('@')
                .is_some_and(|(slug, _)| slug.contains('/'))
    }) {
        return crate::output::path(a, &resolve_path(ctx, address, false)?);
    }
    let choice = select(&repo, &trees, filter, true)?;
    crate::output::path(a, &choice.path)
}

fn worktree_dir(ctx: &Loaded, repo: &Repo) -> Result<PathBuf> {
    let forge = &ctx.cfg.forges[&repo.forge];
    let setting = Path::new(&repo.owner)
        .ancestors()
        .filter_map(|owner| forge.namespaces.get(owner.to_str()?))
        .find_map(|ns| ns.worktrees.as_ref())
        .or(forge.worktrees.as_ref())
        .or(ctx.cfg.worktrees.as_ref());
    let dir = setting.map_or(Path::new(".worktrees"), |s| s.dir.as_path());
    ensure!(!dir.as_os_str().is_empty(), "Empty worktree directory");
    Ok(if let Ok(rest) = dir.strip_prefix("~") {
        crate::config::home()?.join(rest)
    } else {
        repo.path.join(dir)
    })
}

fn exclude_dir(repo: &Path, directory: &Path) -> Result<()> {
    use std::{fs, io::Write};
    let Ok(relative) = directory.strip_prefix(repo) else {
        return Ok(());
    };
    ensure!(
        !relative.as_os_str().is_empty(),
        "Worktree directory must differ from the main checkout"
    );
    let name = platform::git_text(
        relative
            .to_str()
            .context("Unsupported worktree directory")?,
    );
    ensure!(!name.contains(['\n', '\r']), "Invalid worktree directory");
    let mut pattern = String::from("/");
    for c in name.chars() {
        if "\\*?[] ".contains(c) {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('/');
    let exclude = checkout_path(
        repo,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "info/exclude",
        ],
    )?;
    let text = match fs::read_to_string(&exclude) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    if !text.lines().any(|line| line == pattern) {
        fs::create_dir_all(exclude.parent().context("Missing exclude directory")?)?;
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(exclude)?;
        if !text.is_empty() && !text.ends_with('\n') {
            writeln!(f)?;
        }
        writeln!(f, "{pattern}")?;
    }
    Ok(())
}

/// A worktree leaves the repository only where the config says so.
fn check_links(repo: &Path, dest: &Path) -> Result<()> {
    if let Some(link) = link_out_of(repo, dest) {
        bail!(
            "Cannot create a worktree at {}: the link {} leads out of the repository. \
             Remove the link, or set worktrees.dir to the folder that you want",
            printable(&dest.to_string_lossy()),
            printable(&link.to_string_lossy())
        );
    }
    Ok(())
}

/// Git creates the branch first and keeps it if it cannot use the folder.
fn check_free(dest: &Path) -> Result<()> {
    let existing = dest
        .ancestors()
        .find(|path| path.symlink_metadata().is_ok())
        .context("Worktree directory has no existing parent")?;
    ensure!(
        existing.is_dir(),
        "Cannot create a worktree at {}: {} is not a folder",
        printable(&dest.to_string_lossy()),
        printable(&existing.to_string_lossy())
    );
    ensure!(
        existing != dest || fs::read_dir(dest)?.next().is_none(),
        "Cannot create a worktree at {}: the folder already exists and is not empty. \
         Use another branch name, or change worktrees.dir",
        printable(&dest.to_string_lossy())
    );
    Ok(())
}

/// `from` is the checkout whose HEAD and revisions count.
fn add(
    ctx: &Loaded,
    repo: &Repo,
    from: &Path,
    branch: &str,
    base: Option<&str>,
) -> Result<PathBuf> {
    ensure!(
        !branch.starts_with('-')
            && checkout_git(from, &["check-ref-format", "--branch", branch])
                .is_ok_and(|s| s == branch),
        "Invalid branch name"
    );
    let local_ref = format!("refs/heads/{branch}");
    let existing = checkout_git(from, &["for-each-ref", "--format=%(refname)", &local_ref])?
        .lines()
        .any(|s| s == local_ref);
    let mut remote_refs = vec![];
    if !existing {
        for remote in checkout_git(from, &["remote"])?.lines() {
            let remote_ref = format!("refs/remotes/{remote}/{branch}");
            if checkout_git(from, &["for-each-ref", "--format=%(refname)", &remote_ref])?
                .lines()
                .any(|s| s == remote_ref)
            {
                remote_refs.push(remote_ref);
            }
        }
    }
    ensure!(
        remote_refs.len() < 2,
        "Several remotes have a branch named {branch}"
    );
    ensure!(
        base.is_none() || (!existing && remote_refs.is_empty()),
        "--base requires a new branch"
    );
    let start = if !existing && remote_refs.is_empty() {
        let rev = format!("{}^{{commit}}", base.unwrap_or("HEAD"));
        Some(
            checkout_git(from, &["rev-parse", "--verify", "--end-of-options", &rev])
                .context("Invalid base revision")?,
        )
    } else {
        None
    };
    let directory = worktree_dir(ctx, repo)?;
    let configured = directory.join(branch);
    ctx.check_placement(&configured)?;
    check_links(&repo.path, &configured)?;
    check_free(&physical(&configured))?;
    let metadata = git_common(&repo.path)?;
    let ancestor = directory
        .ancestors()
        .find(|p| p.exists())
        .context("Worktree directory has no existing parent")?;
    ensure!(
        !platform::canonicalize(ancestor)?.starts_with(&metadata),
        "Cannot create a worktree inside Git metadata"
    );
    std::fs::create_dir_all(&directory)?;
    let directory = platform::canonicalize(&directory)?;
    ensure!(
        !directory.starts_with(&metadata),
        "Cannot create a worktree inside Git metadata"
    );
    let dest = platform::native(directory.join(branch));
    ensure!(
        link_out_of(&directory, &dest).is_none(),
        "Branch path leaves the configured worktree directory"
    );
    exclude_dir(&platform::canonicalize(&repo.path)?, &directory)?;
    let mut args = vec![OsStr::new("worktree"), OsStr::new("add")];
    if !existing {
        if !remote_refs.is_empty() {
            args.push(OsStr::new("--track"));
        }
        args.extend([OsStr::new("-b"), OsStr::new(branch)]);
    }
    let reference = remote_refs
        .first()
        .or(start.as_ref())
        .map_or(branch, String::as_str);
    args.extend([OsStr::new("--"), dest.as_os_str(), OsStr::new(reference)]);
    check_links(&repo.path, &configured)?;
    check_free(&dest)?;
    checkout_git(&repo.path, &args)?;
    let path = printable(&dest.to_string_lossy());
    Mark::Success.say(format!("Created worktree at {path}"));
    Ok(dest)
}

impl Checkout {
    pub fn report(&self, repo: &Repo) -> serde_json::Value {
        let mut row = repo.report(&self.path);
        row["branch"] = serde_json::json!(self.branch);
        row["head"] = serde_json::json!(self.head);
        row["locked"] = serde_json::json!(self.locked);
        row["prunable"] = serde_json::json!(self.prunable);
        row
    }

    /// What to show after the path of a checkout.
    pub fn details(&self) -> Vec<(Style, String)> {
        let head = self.head.as_deref().unwrap_or("?");
        let position = match &self.branch {
            Some(branch) => branch.clone(),
            None => format!("detached {}", head.get(..7).unwrap_or(head)),
        };
        let mut details = vec![(color::PLAIN, position)];
        details.extend(self.locked.then(|| (color::WARN, "locked".into())));
        details.extend(self.prunable.then(|| (color::WARN, "prunable".into())));
        details
    }

    pub fn address(&self, repo: &Repo) -> String {
        match &self.branch {
            Some(branch) => format!("{}@{branch}", repo.qualified()),
            None => self.path.display().to_string(),
        }
    }

    fn description(&self, repo: &Repo) -> String {
        let mut line = format!(
            "{}  {}  {}",
            repo.qualified(),
            self.path.display(),
            self.label()
        );
        if self.locked {
            line.push_str("  locked");
        }
        if self.prunable {
            line.push_str("  prunable");
        }
        printable(&line)
    }
}

/// A worktree that Git does not list, for example a copied one.
fn unlisted(repo: &Repo) -> Result<Checkout> {
    let branch = checkout_git(&repo.path, &["branch", "--show-current"])?;
    Ok(Checkout {
        path: repo.path.clone(),
        detached: branch.is_empty(),
        branch: (!branch.is_empty()).then_some(branch),
        head: checkout_git(&repo.path, &["rev-parse", "HEAD"]).ok(),
        locked: false,
        prunable: false,
    })
}

/// The shared Git directory of a project, its checkouts with the main one first, and the
/// reason if Git cannot use that one and it is left out.
type Registration = (PathBuf, Vec<Checkout>, Option<Error>);

fn registration(projects: &Projects, head: &Repo) -> Result<Registration> {
    if projects.is_unregistered(head) {
        return Ok((git_common(&head.path)?, vec![unlisted(head)?], None));
    }
    let ask = |path: &Path| Ok((git_common(path)?, records(path)?));
    let error = match ask(&head.path) {
        Ok((common, trees)) => return Ok((common, trees, None)),
        Err(error) => error,
    };
    // Every linked worktree knows the others, too.
    let (dir, linked) = projects.registered(head).unwrap_or_default();
    for path in linked {
        let found: Result<(PathBuf, Vec<Checkout>)> = ask(&path);
        if let Ok((common, mut trees)) = found
            && same(&common, &dir)
        {
            if projects.is_linked(head) {
                return Ok((common, trees, None));
            }
            trees.remove(0);
            return Ok((common, trees, Some(error)));
        }
    }
    Err(error)
}

/// A checkout of a selected project, or the reason why Git cannot use it.
struct Entry<'a> {
    repo: &'a Repo,
    /// Whether the next entries of the same repository belong below this one.
    main: bool,
    tree: Result<(Checkout, PathBuf)>,
}

fn entries<'a>(projects: &Projects, heads: &'a [Head]) -> Vec<Entry<'a>> {
    let own: Vec<_> = heads
        .iter()
        .filter(|head| projects.is_unregistered(&head.repo))
        .map(|head| &head.repo.path)
        .collect();
    let mut seen = HashSet::new();
    let mut entries = vec![];
    let registrations = pool(heads, 16, |head| registration(projects, &head.repo));
    for (head, registration) in heads.iter().zip(registrations) {
        let repo = &head.repo;
        let failed = |repo: &'a Repo, error| Entry {
            repo,
            main: true,
            tree: Err(error),
        };
        let (common, trees, broken) = match registration {
            Ok(registration) => registration,
            Err(error) => {
                entries.push(failed(repo, error));
                // What Git can still tell about each selected worktree itself.
                let others = head.selected.iter().filter(|r| r.path != repo.path);
                let (mut usable, mut unusable) = (vec![], vec![]);
                for other in others {
                    match git_common(&other.path).and_then(|dir| Ok((unlisted(other)?, dir))) {
                        Ok(tree) => usable.push(Entry {
                            repo,
                            main: false,
                            tree: Ok(tree),
                        }),
                        Err(error) => unusable.push(failed(other, error)),
                    }
                }
                entries.extend(usable.into_iter().chain(unusable));
                continue;
            }
        };
        let copy = projects.is_unregistered(repo);
        // Two forges can share a directory.
        if !copy && !seen.insert(common.clone()) {
            continue;
        }
        let mut main = broken.is_none();
        entries.extend(broken.map(|error| failed(repo, error)));
        for tree in trees {
            if copy || !own.iter().any(|path| same(path, &tree.path)) {
                entries.push(Entry {
                    repo,
                    main,
                    tree: Ok((tree, common.clone())),
                });
            }
            main = false;
        }
    }
    entries
}

/// Put the lines of linked worktrees below the line of their main checkout, and then those
/// of other repositories in its worktree folder.
fn print_tree(projects: &Projects, lines: Vec<(&Entry, String)>) {
    let mut rows: Vec<(Option<&Repo>, tree::Row)> = vec![];
    for (entry, mut line) in lines {
        match rows.last_mut() {
            Some((Some(above), row)) if !entry.main && std::ptr::eq(*above, entry.repo) => {
                row.nested.push(line);
            }
            _ => {
                if !entry.main {
                    let note = format!("worktree of {}", entry.repo.qualified());
                    line += &format!("  {}", out(color::WORKTREE, note));
                }
                let above = entry.main.then_some(entry.repo);
                rows.push((above, tree::Row::new(entry.repo, line)));
            }
        }
    }
    let shown: Vec<_> = rows.iter().map(|(repo, _)| *repo).collect();
    let (mut kept, mut strays) = (vec![], vec![]);
    for (i, (repo, row)) in rows.into_iter().enumerate() {
        let is_project = |main: &Option<&Repo>| {
            main.zip(repo)
                .is_some_and(|(main, repo)| projects.is_stray_of(repo, main))
        };
        match shown.iter().position(is_project) {
            Some(project) => strays.push((project, row)),
            None => kept.push((i, row)),
        }
    }
    for (project, row) in strays {
        if let Some((_, main)) = kept.iter_mut().find(|(i, _)| *i == project) {
            let note = out(color::DIM, "separate repository");
            main.nested.push(format!("{}  {note}", row.line));
            main.nested.extend(row.nested);
        }
    }
    let rows: Vec<_> = kept.into_iter().map(|(_, row)| row).collect();
    tree::print(&rows);
}

pub fn collection(ctx: &Loaded, a: &ArgMatches, command: &str) -> Result<()> {
    use serde_json::json;
    let query = strarg(a, "query");
    let forge = strarg(a, "forge");
    let layout = layout::scan_for(ctx, forge)?.repos;
    let projects = Projects::read(&layout);
    let repos = if command == "pick" {
        layout::candidates_in(ctx, layout, query)
    } else {
        crate::tags::select(layout, a, query)?
    };
    let heads = projects.heads(repos, forge);
    let mut entries = entries(&projects, &heads);
    if command == "pick" {
        let mut rows: Vec<_> = entries
            .into_iter()
            .filter_map(|entry| Some((entry.repo, entry.tree.ok()?)))
            .collect();
        rows.retain(|(_, (tree, common))| tree.accessible(common));
        let index = match rows.len() {
            0 if heads.is_empty() => return Err(layout::no_match(ctx)?),
            0 => bail!("No matching worktrees"),
            1 => 0,
            _ if (crate::output::input_allowed() && std::io::stdin().is_terminal())
                && std::io::stderr().is_terminal() =>
            {
                let names: Vec<_> = rows.iter().map(|(r, (t, _))| t.description(r)).collect();
                dialoguer::Select::with_theme(&*color::theme())
                    .with_prompt("Select a checkout")
                    .items(&names)
                    .interact()?
            }
            _ => bail!("Multiple matching worktrees. Pass a worktree address."),
        };
        return crate::output::path(a, &rows[index].1.0.path);
    }
    if command == "list" {
        let mut failed = false;
        entries.retain(|entry| {
            if let Err(error) = &entry.tree {
                Mark::Error.say(printable(&error.to_string()));
                failed = true;
            }
            entry.tree.is_ok()
        });
        if let Some(&limit) = a.get_one::<usize>("limit") {
            entries.truncate(limit);
        }
        let rows = entries
            .iter()
            .filter_map(|entry| Some((entry, &entry.tree.as_ref().ok()?.0)));
        match crate::projects::list_format()? {
            "json" | "yaml" => {
                let records: Vec<_> = rows.map(|(entry, tree)| tree.report(entry.repo)).collect();
                crate::output::report(a, json!(records))?;
            }
            "slug" => rows.for_each(|(entry, tree)| println!("{}", tree.address(entry.repo))),
            "path" => {
                for (_, tree) in rows {
                    layout::write_path(&tree.path)?;
                }
            }
            _ => print_tree(
                &projects,
                rows.map(|(entry, tree)| {
                    let Entry { repo, main, .. } = *entry;
                    let (style, path) = match main {
                        // Git names the Git directory if it is not in the checkout.
                        true if !projects.is_linked(repo) => (color::NAME, &repo.path),
                        true => (color::NAME, &tree.path),
                        false => (color::WORKTREE, &tree.path),
                    };
                    let style = match projects.is_unregistered(repo) {
                        true => color::WORKTREE,
                        false => style,
                    };
                    let mut details = tree.details();
                    details.extend(projects.copy_note(repo));
                    (entry, line(style, path, details))
                })
                .collect(),
            ),
        }
        ensure!(!failed, "Could not inspect every checkout");
        return Ok(());
    }
    let format = crate::output::format().unwrap_or("pretty");
    ensure!(
        matches!(format, "pretty" | "json" | "yaml"),
        "Invalid status format"
    );
    let states = pool(&entries, 16, |entry| match &entry.tree {
        Ok((tree, common)) => {
            ensure!(tree.accessible(common), "Worktree is inaccessible");
            crate::git::status(&Repo {
                path: tree.path.clone(),
                ..entry.repo.clone()
            })
        }
        Err(error) => bail!("{error}"),
    });
    let dirty = states.iter().flatten().any(|s| s["dirty"] == true);
    let failed = states.iter().any(Result::is_err);
    if crate::output::structured(a) {
        let report = |(entry, state): (&Entry, Result<serde_json::Value>)| {
            let mut row = match &entry.tree {
                Ok((tree, _)) => tree.report(entry.repo),
                Err(_) => entry.repo.report(&entry.repo.path),
            };
            row["error"] = json!(state.as_ref().err().map(ToString::to_string));
            row["status"] = json!(state.ok());
            row
        };
        let rows: Vec<_> = entries.iter().zip(states).map(report).collect();
        crate::output::report(a, json!(rows))?;
    } else if entries.is_empty() {
        Mark::Info.say("No repos to report on.");
    } else {
        let mut lines = vec![];
        for (entry, state) in entries.iter().zip(&states) {
            let Entry { repo, main, tree } = entry;
            let name = match *main && !projects.is_unregistered(repo) {
                true => color::NAME,
                false => color::WORKTREE,
            };
            let path = tree.as_ref().map_or(&repo.path, |(tree, _)| &tree.path);
            let mut line = crate::git::summary(name, path, state);
            let mut notes = vec![];
            if let Ok((tree, _)) = tree {
                // The status names the branch already.
                notes.extend(tree.details().into_iter().skip(1));
            }
            notes.extend(projects.copy_note(repo));
            if !main || !same(path, &repo.path) {
                notes.push((color::DIM, path.display().to_string()));
            }
            for (style, note) in notes {
                line += &format!("  {}", out(style, note));
            }
            lines.push((entry, line));
        }
        print_tree(&projects, lines);
    }
    ensure!(!failed, "Could not inspect every checkout");
    ensure!(
        !(dirty && crate::config::flag(a, "strict")),
        "Dirty worktrees"
    );
    Ok(())
}
