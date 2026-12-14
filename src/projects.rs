//! Linked worktrees and the projects they belong to, found without starting Git.
use crate::{
    color::{self, out},
    config::{Loaded, flag, strarg},
    git,
    layout::{self, Repo},
    output, platform, tags, tree,
    worktrees::{self, Checkout},
};
use anstyle::Style;
use anyhow::{Result, ensure};
use clap::ArgMatches;
use indexmap::IndexMap;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::IsTerminal,
    path::{Path, PathBuf},
};

/// A path from one of Git's own files. A path that is not UTF-8 is not read, and its
/// worktree stays an entry of its own.
fn read_path(file: &Path, prefix: &str) -> Option<PathBuf> {
    let text = fs::read_to_string(file).ok()?;
    let path = text.strip_prefix(prefix)?.trim_end_matches(['\n', '\r']);
    (!path.is_empty()).then(|| path.into())
}

fn git_dir(checkout: &Path) -> Option<PathBuf> {
    let marker = checkout.join(".git");
    if marker.is_dir() {
        return Some(marker);
    }
    Some(platform::native(
        checkout.join(read_path(&marker, "gitdir: ")?),
    ))
}

/// The Git directory that a linked worktree shares with its main checkout, and
/// whether Git has this checkout registered there. Only then does the project count it.
fn common_dir(checkout: &Path) -> Option<(PathBuf, bool)> {
    let marker = checkout.join(".git");
    if !marker.is_file() {
        return None;
    }
    let dir = git_dir(checkout)?;
    let common = dir.join(read_path(&dir.join("commondir"), "")?);
    let common = platform::canonicalize(&common).ok()?;
    let registered = read_path(&dir.join("gitdir"), "")
        .is_some_and(|path| same(&dir.join(path), &marker))
        && same(dir.parent()?, &common.join("worktrees"));
    Some((common, registered))
}

/// Whether Git can probably use a checkout. This reads only what is cheap to read: a bare
/// repository or a damaged Git directory fails, but not every problem shows up here.
fn usable(checkout: &Path) -> bool {
    let Some(dir) = git_dir(checkout) else {
        return false;
    };
    let head = fs::read_to_string(dir.join("HEAD")).unwrap_or_default();
    let commit = |text: &str| text.len() >= 40 && text.bytes().all(|b| b.is_ascii_hexdigit());
    let branch = head.strip_prefix("ref:").map(str::trim_start);
    (branch.is_some_and(|name| name.starts_with("refs/")) || commit(head.trim_end()))
        && dir.join("objects").is_dir()
        && dir.join("refs").is_dir()
        && !bare(&dir)
}

/// Whether Git's own files make this a bare repository.
fn bare(dir: &Path) -> bool {
    let config = dir.join("config");
    let local = switch(&config, "extensions", "worktreeConfig")
        .unwrap_or_default()
        .then(|| switch(&dir.join("config.worktree"), "core", "bare"));
    let bare = local.flatten().or_else(|| switch(&config, "core", "bare"));
    bare.unwrap_or_default()
}

/// The last value of a setting that is on or off, without included files.
fn switch(file: &Path, section: &str, name: &str) -> Option<bool> {
    let text = fs::read(file).ok()?;
    let mut inside = false;
    let mut found = None;
    for line in String::from_utf8_lossy(&text).lines() {
        let mut line = line.trim();
        if let Some((header, rest)) = line.strip_prefix('[').and_then(|l| l.split_once(']')) {
            inside = header.trim().eq_ignore_ascii_case(section);
            line = rest.trim();
        }
        let line = line.split(['#', ';']).next().unwrap_or_default();
        let (key, value) = line.split_once('=').unwrap_or((line, "true"));
        if inside && key.trim().eq_ignore_ascii_case(name) {
            let value = value.trim().trim_matches('"').to_ascii_lowercase();
            found = Some(["true", "yes", "on", "1"].contains(&value.as_str()));
        }
    }
    found
}

pub fn same(a: &Path, b: &Path) -> bool {
    a == b
        || matches!((platform::canonicalize(a), platform::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// The `.git` files of all linked worktrees, wherever they are.
fn registered(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir.join("worktrees")).into_iter().flatten();
    entries
        .flatten()
        .filter_map(|entry| {
            // Git skips an entry without this file, too.
            let file = fs::read(entry.path().join("gitdir")).ok()?;
            let marker = String::from_utf8_lossy(&file);
            (!file.is_empty()).then(|| entry.path().join(marker.trim_end_matches(['\n', '\r'])))
        })
        .collect()
}

/// The project `app` for a path below a folder `app.worktrees` next to it.
fn beside(path: &Path) -> impl Iterator<Item = PathBuf> {
    path.ancestors().skip(1).filter_map(|folder| {
        let name = folder.file_name()?.to_str()?.strip_suffix(".worktrees")?;
        (!name.is_empty()).then(|| folder.with_file_name(name))
    })
}

/// What stands for the worktrees of a project that are not shown.
pub fn hidden(checkout: &Path, shown: usize) -> Option<String> {
    let count = git_dir(checkout).map_or(0, |dir| registered(&dir).len());
    match count.saturating_sub(shown) {
        0 => None,
        1 => Some("+1 worktree".into()),
        n => Some(format!("+{n} worktrees")),
    }
}

/// Two forges can share a directory, so a path alone does not identify an entry.
type Key = (String, PathBuf);

fn key(repo: &Repo) -> Key {
    (repo.forge.clone(), repo.path.clone())
}

enum Main {
    Project(Repo),
    /// The shared Git directory of a main checkout outside the layout.
    Outside(PathBuf),
    /// Git does not list a copied worktree, so it stays an entry of its own.
    Unregistered,
}

/// The linked worktrees among the checkouts of a layout.
pub struct Projects {
    linked: HashMap<Key, Main>,
    /// Repositories of their own in the worktree folder of a project, with that project.
    stray: HashMap<Key, Key>,
    /// Projects that cannot stand for their worktrees.
    unusable: HashSet<Key>,
}

/// A checkout that Git is asked about, and what was selected of its project.
pub struct Head {
    pub repo: Repo,
    pub selected: Vec<Repo>,
}

impl Projects {
    pub fn read(repos: &[Repo]) -> Self {
        let linked: Vec<_> = repos
            .iter()
            .filter_map(|repo| Some((repo, common_dir(&repo.path)?)))
            .collect();
        let mut mains = HashMap::<PathBuf, Vec<&Repo>>::new();
        if !linked.is_empty() {
            for repo in repos {
                if let Some(dir) =
                    git_dir(&repo.path).and_then(|dir| platform::canonicalize(&dir).ok())
                {
                    mains.entry(dir).or_default().push(repo);
                }
            }
        }
        let owner = |(repo, (common, registered)): (&Repo, (PathBuf, bool))| {
            let main = mains.get(&common).map(|mains| {
                let same_forge = mains.iter().find(|main| main.forge == repo.forge);
                *same_forge.unwrap_or(&mains[0])
            });
            let main = match main {
                _ if !registered => Main::Unregistered,
                Some(main) => Main::Project(main.clone()),
                None => Main::Outside(common),
            };
            (key(repo), main)
        };
        let linked: HashMap<_, _> = linked.into_iter().map(owner).collect();
        let known: HashSet<_> = repos.iter().map(key).collect();
        let stray: HashMap<_, _> = repos
            .iter()
            .filter(|repo| !linked.contains_key(&key(repo)))
            .filter_map(|repo| {
                let mains = beside(&repo.path)
                    .map(|path| (repo.forge.clone(), path))
                    .filter(|main| known.contains(main));
                // The outermost project is in no such folder itself.
                Some((key(repo), mains.last()?))
            })
            .collect();
        let projects: HashSet<_> = linked
            .values()
            .filter_map(|main| match main {
                Main::Project(main) => Some(key(main)),
                _ => None,
            })
            .chain(stray.values().cloned())
            .collect();
        let unusable = projects
            .into_iter()
            .filter(|(_, path)| !usable(path))
            .collect();
        Self {
            linked,
            stray,
            unusable,
        }
    }

    /// The project of a linked worktree, if its main checkout is in the layout.
    pub fn project(&self, repo: &Repo) -> Option<&Repo> {
        match self.linked.get(&key(repo))? {
            Main::Project(main) => Some(main),
            _ => None,
        }
    }

    /// Whether a repository of its own is in the worktree folder of this project.
    pub fn is_stray_of(&self, repo: &Repo, main: &Repo) -> bool {
        self.stray.get(&key(repo)) == Some(&key(main))
    }

    pub fn is_unregistered(&self, repo: &Repo) -> bool {
        matches!(self.linked.get(&key(repo)), Some(Main::Unregistered))
    }

    /// What to say about a copied worktree next to its branch.
    pub fn copy_note(&self, repo: &Repo) -> Option<(Style, String)> {
        let copy = self.is_unregistered(repo);
        copy.then(|| self.origin(repo))
            .flatten()
            .map(|note| (color::WORKTREE, note))
    }

    /// What a worktree is that has a line of its own.
    pub fn origin(&self, repo: &Repo) -> Option<String> {
        let main = match self.linked.get(&key(repo))? {
            Main::Project(main) => main.qualified(),
            Main::Outside(common) if common.file_name().is_some_and(platform::is_git_marker) => {
                common.parent()?.display().to_string()
            }
            Main::Outside(common) => common.display().to_string(),
            Main::Unregistered => return Some("unregistered worktree".into()),
        };
        Some(format!("worktree of {main}"))
    }

    /// The selection of `list` and `status`, and the worktrees that it leaves out. A
    /// selected project stands for its worktrees and for everything else in its worktree
    /// folder, except for one that the query names exactly. A project that Git cannot use stands only for itself.
    pub fn select(
        &self,
        repos: Vec<Repo>,
        a: &ArgMatches,
        query: Option<&str>,
    ) -> Result<(Vec<Repo>, Vec<Repo>)> {
        let selected = tags::select(repos, a, query)?;
        let keys: HashSet<_> = selected.iter().map(key).collect();
        let named = |repo: &Repo| {
            query.is_some_and(|q| {
                [repo.name.clone(), repo.slug(), repo.qualified()]
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(q))
            })
        };
        Ok(selected.into_iter().partition(|repo| {
            let main = self.project(repo).map(key);
            main.or_else(|| self.stray.get(&key(repo)).cloned())
                .is_none_or(|main| {
                    !keys.contains(&main) || self.unusable.contains(&main) || named(repo)
                })
        }))
    }

    /// The number of hidden worktrees of a project, if `shown` has some of them.
    pub fn hidden(&self, main: &Repo, shown: &[Repo]) -> Option<String> {
        let below = |repo: &&Repo| self.project(repo).is_some_and(|m| key(m) == key(main));
        hidden(&main.path, shown.iter().filter(below).count())
    }

    /// One checkout for each selected project. Worktrees of a main checkout outside the
    /// layout, or outside the selected forge, are represented by the first of them.
    pub fn heads(&self, selected: Vec<Repo>, forge: Option<&str>) -> Vec<Head> {
        let mut heads = IndexMap::<Key, Head>::new();
        for repo in selected {
            let (id, head) = match self.linked.get(&key(&repo)) {
                Some(Main::Project(main)) if forge.is_some_and(|f| f != main.forge) => {
                    (key(main), &repo)
                }
                Some(Main::Project(main)) => (key(main), main),
                Some(Main::Outside(common)) => ((String::new(), common.clone()), &repo),
                _ => (key(&repo), &repo),
            };
            let head = heads.entry(id).or_insert_with(|| Head {
                repo: head.clone(),
                selected: Vec::new(),
            });
            head.selected.push(repo);
        }
        heads.into_values().collect()
    }

    /// Whether this is a linked worktree that Git has registered.
    pub fn is_linked(&self, repo: &Repo) -> bool {
        matches!(
            self.linked.get(&key(repo)),
            Some(Main::Project(_) | Main::Outside(_))
        )
    }

    /// The shared Git directory of a checkout and the linked worktrees registered there.
    pub fn registered(&self, repo: &Repo) -> Option<(PathBuf, Vec<PathBuf>)> {
        let common = match self.linked.get(&key(repo)) {
            Some(Main::Outside(common)) => common.clone(),
            Some(Main::Project(main)) => platform::canonicalize(&git_dir(&main.path)?).ok()?,
            _ => platform::canonicalize(&git_dir(&repo.path)?).ok()?,
        };
        let markers = registered(&common);
        let paths = markers.iter().filter_map(|m| Some(m.parent()?.to_owned()));
        let paths = paths.collect();
        Some((common, paths))
    }

    /// A checkout directly below its namespace, with the number of hidden worktrees.
    fn head_line(&self, head: &Repo, hidden: Option<String>) -> String {
        let origin = self.origin(head);
        let name = match origin {
            Some(_) => color::WORKTREE,
            None => color::NAME,
        };
        let note = origin.or(hidden).map(|note| (color::WORKTREE, note));
        line(name, &head.path, note)
    }

    /// The project with those of its worktrees that the query names.
    fn collapsed(&self, head: &Repo, named: &[Repo], shown: &[Repo]) -> tree::Row {
        let trees = named.first().and_then(|r| worktrees::records(&r.path).ok());
        let trees = trees.unwrap_or_default();
        let mut row = tree::Row::new(head, self.head_line(head, self.hidden(head, shown)));
        row.nested = named
            .iter()
            .map(|repo| {
                let tree = trees.iter().find(|tree| same(&tree.path, &repo.path));
                let details = tree.map_or_else(Vec::new, Checkout::details);
                line(color::WORKTREE, &repo.path, details)
            })
            .collect();
        row
    }
}

pub fn folder(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

pub fn line(
    name: Style,
    path: &Path,
    details: impl IntoIterator<Item = (Style, String)>,
) -> String {
    let mut line = out(name, folder(path));
    for (style, text) in [(color::DIM, path.display().to_string())]
        .into_iter()
        .chain(details)
    {
        line += "  ";
        line += &out(style, text);
    }
    line
}

pub fn list_format(a: &ArgMatches) -> Result<&str> {
    let format = match strarg(a, "format").unwrap_or("auto") {
        "auto" if std::io::stdout().is_terminal() => "pretty",
        "auto" => "path",
        format => format,
    };
    ensure!(
        ["pretty", "path", "slug", "json", "yaml"].contains(&format),
        "Invalid format {format}"
    );
    Ok(format)
}

pub fn list(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let format = list_format(a)?;
    if flag(a, "gone") {
        return crate::gone::list(ctx, a, format);
    }
    if flag(a, "worktrees") {
        return worktrees::collection(ctx, a, "list");
    }
    let limit = a.get_one::<usize>("limit").copied();
    let repos = layout::scan(ctx)?.repos;
    let projects = Projects::read(&repos);
    let query = strarg(a, "query");
    let (mut rows, _) = projects.select(repos, a, query)?;
    let mut slugs = HashMap::new();
    for repo in &rows {
        *slugs.entry(repo.slug()).or_insert(0) += 1;
    }
    rows.truncate(limit.unwrap_or(usize::MAX));
    match format {
        "json" | "yaml" => {
            let entries: Vec<_> = rows.iter().map(|repo| repo.report(&repo.path)).collect();
            output::report(a, serde_json::json!(entries))?;
        }
        "slug" => {
            for r in rows {
                if slugs[&r.slug()] > 1 {
                    println!("{}", r.qualified());
                } else {
                    println!("{}", r.slug());
                }
            }
        }
        "path" => {
            for r in rows {
                layout::write_path(&r.path)?;
            }
        }
        _ => {
            let mut groups = IndexMap::<Key, (Repo, Vec<Repo>)>::new();
            for repo in rows.clone() {
                let main = projects.project(&repo);
                // Git could not say more about the worktrees of an unusable project.
                let main = main.filter(|main| !projects.unusable.contains(&key(main)));
                let head = main.unwrap_or(&repo).clone();
                let linked = key(&head) != key(&repo);
                let (_, named) = groups.entry(key(&head)).or_insert((head, Vec::new()));
                named.extend(linked.then_some(repo));
            }
            let groups: Vec<_> = groups.into_values().collect();
            tree::print(&git::pool(&groups, 16, |(head, named)| {
                projects.collapsed(head, named, &rows)
            }));
        }
    }
    Ok(())
}
