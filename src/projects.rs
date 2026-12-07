//! Linked worktrees and the projects they belong to, found without starting Git.
use crate::{
    color::{self, out},
    config::{Loaded, flag, strarg},
    git,
    layout::{self, Repo},
    output, tags, tree,
    worktrees::{self, Checkout},
};
use anstyle::Style;
use anyhow::{Context, Result, ensure};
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
    Some(checkout.join(read_path(&marker, "gitdir: ")?))
}

/// The Git directory that a linked worktree shares with its main checkout, and
/// whether Git has this checkout registered there.
fn common_dir(checkout: &Path) -> Option<(PathBuf, bool)> {
    let marker = checkout.join(".git");
    if !marker.is_file() {
        return None;
    }
    let dir = git_dir(checkout)?;
    let common = dir.join(read_path(&dir.join("commondir"), "")?);
    let registered = dir.join(read_path(&dir.join("gitdir"), "")?);
    Some((common.canonicalize().ok()?, same(&registered, &marker)))
}

pub fn same(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// The number of linked worktrees, wherever they are.
fn registered(checkout: &Path) -> usize {
    let entries = git_dir(checkout).and_then(|dir| fs::read_dir(dir.join("worktrees")).ok());
    entries
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            // Git skips an entry without this file, too.
            fs::metadata(entry.path().join("gitdir")).is_ok_and(|file| file.len() > 0)
        })
        .count()
}

/// What stands for the worktrees of a project that are not shown.
pub fn hidden(checkout: &Path, shown: usize) -> Option<String> {
    match registered(checkout).saturating_sub(shown) {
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
pub struct Projects(HashMap<Key, Main>);

impl Projects {
    pub fn read(repos: &[Repo]) -> Self {
        let linked: Vec<_> = repos
            .iter()
            .filter_map(|repo| Some((repo, common_dir(&repo.path)?)))
            .collect();
        let mut mains = HashMap::<PathBuf, Vec<&Repo>>::new();
        if !linked.is_empty() {
            for repo in repos {
                if let Some(dir) = git_dir(&repo.path).and_then(|dir| dir.canonicalize().ok()) {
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
        Self(linked.into_iter().map(owner).collect())
    }

    /// The project of a linked worktree, if its main checkout is in the layout.
    pub fn project(&self, repo: &Repo) -> Option<&Repo> {
        match self.0.get(&key(repo))? {
            Main::Project(main) => Some(main),
            _ => None,
        }
    }

    pub fn is_unregistered(&self, repo: &Repo) -> bool {
        matches!(self.0.get(&key(repo)), Some(Main::Unregistered))
    }

    /// What a worktree is that has a line of its own.
    pub fn origin(&self, repo: &Repo) -> Option<String> {
        let main = match self.0.get(&key(repo))? {
            Main::Project(main) => main.qualified(),
            Main::Outside(common) if common.ends_with(".git") => {
                common.parent()?.display().to_string()
            }
            Main::Outside(common) => common.display().to_string(),
            Main::Unregistered => return Some("unregistered worktree".into()),
        };
        Some(format!("worktree of {main}"))
    }

    /// The selection of `list` and `status`. A selected project stands for its worktrees,
    /// except for one that the query names exactly.
    pub fn select(
        &self,
        repos: Vec<Repo>,
        a: &ArgMatches,
        query: Option<&str>,
    ) -> Result<Vec<Repo>> {
        let mut selected = tags::select(repos, a, query)?;
        let keys: HashSet<_> = selected.iter().map(key).collect();
        let named = |repo: &Repo| {
            query.is_some_and(|q| {
                [repo.name.clone(), repo.slug(), repo.qualified()]
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(q))
            })
        };
        selected.retain(|repo| {
            self.project(repo)
                .is_none_or(|main| !keys.contains(&key(main)) || named(repo))
        });
        Ok(selected)
    }

    /// One checkout for each selected project. Worktrees of a main checkout outside the
    /// layout are represented by the first of them.
    pub fn heads(&self, selected: &[Repo]) -> Vec<Repo> {
        let mut seen = HashSet::new();
        let mut heads = Vec::new();
        for repo in selected {
            let (id, head) = match self.0.get(&key(repo)) {
                Some(Main::Project(main)) => (key(main), main),
                Some(Main::Outside(common)) => ((String::new(), common.clone()), repo),
                _ => (key(repo), repo),
            };
            if seen.insert(id) {
                heads.push(head.clone());
            }
        }
        heads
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

    /// The project and every registered checkout of it.
    fn expanded(&self, head: &Repo) -> Result<tree::Row> {
        let outside = matches!(self.0.get(&key(head)), Some(Main::Outside(_)));
        // Only Git knows the branches, but most projects have a single checkout.
        if !outside && registered(&head.path) == 0 {
            return Ok(tree::Row::new(head, self.head_line(head, None)));
        }
        let trees = worktrees::records(&head.path)?;
        let (main, trees) = trees.split_first().context("No main checkout")?;
        let path = if outside { &main.path } else { &head.path };
        let mut row = tree::Row::new(head, line(color::NAME, path, main.details()));
        row.nested = trees
            .iter()
            .map(|tree| line(color::WORKTREE, &tree.path, tree.details()))
            .collect();
        Ok(row)
    }

    /// The project with those of its worktrees that the query names.
    fn collapsed(&self, head: &Repo, named: &[Repo]) -> tree::Row {
        let trees = if named.is_empty() {
            Vec::new()
        } else {
            worktrees::records(&head.path).unwrap_or_default()
        };
        let mut row = tree::Row::new(head, self.head_line(head, hidden(&head.path, named.len())));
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

fn line(name: Style, path: &Path, details: impl IntoIterator<Item = (Style, String)>) -> String {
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

pub fn list(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let format = match strarg(a, "format").unwrap_or("auto") {
        "auto" if std::io::stdout().is_terminal() => "pretty",
        "auto" => "path",
        format => format,
    };
    ensure!(
        ["pretty", "path", "slug", "json", "yaml"].contains(&format),
        "Invalid format {format}"
    );
    let all = flag(a, "worktrees");
    if all && format != "pretty" {
        return worktrees::collection(ctx, a, "list");
    }
    let limit = strarg(a, "limit").map(str::parse).transpose()?;
    let repos = layout::scan(ctx)?.repos;
    let projects = Projects::read(&repos);
    let query = strarg(a, "query");
    if all {
        let heads = projects.heads(&tags::select(repos, a, query)?);
        let rows = git::pool(&heads, 16, |head| projects.expanded(head));
        let mut rows = rows.into_iter().collect::<Result<Vec<_>>>()?;
        // The limit counts checkouts, as in the other formats.
        let mut left = limit.unwrap_or(usize::MAX);
        rows.retain_mut(|row| {
            let Some(below) = left.checked_sub(1) else {
                return false;
            };
            row.nested.truncate(below);
            left = below - row.nested.len();
            true
        });
        show(&rows);
        return Ok(());
    }
    let mut rows = projects.select(repos, a, query)?;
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
            for repo in rows {
                let head = projects.project(&repo).unwrap_or(&repo).clone();
                let linked = key(&head) != key(&repo);
                let (_, named) = groups.entry(key(&head)).or_insert((head, Vec::new()));
                named.extend(linked.then_some(repo));
            }
            let groups: Vec<_> = groups.into_values().collect();
            show(&git::pool(&groups, 16, |(head, named)| {
                projects.collapsed(head, named)
            }));
        }
    }
    Ok(())
}

fn show(rows: &[tree::Row]) {
    if !rows.is_empty() {
        tree::print(rows);
    }
}
