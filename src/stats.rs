use crate::{
    color::{self, Mark, out},
    config::{Loaded, strarg},
    git,
    layout::{self, Repo},
    output::{self, printable},
    platform, tree,
};
use anyhow::{Context, Result, ensure};
use clap::ArgMatches;
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::{collections::HashSet, fs, io::ErrorKind, path::Path};

/// The allocated space below a checkout. One unreadable entry makes the whole size unknown.
pub fn disk_usage(root: &Path) -> Result<u64> {
    let unreadable = |path: &Path| format!("Cannot read {}", path.display());
    let (mut bytes, _) = root
        .symlink_metadata()
        .and_then(|meta| platform::usage(root, &meta))
        .with_context(|| unreadable(root))?;
    let mut links = HashSet::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries = match fs::read_dir(&dir) {
            // Git and build tools may remove entries during the walk.
            Err(e) if e.kind() == ErrorKind::NotFound && dir != root => continue,
            entries => entries.with_context(|| unreadable(&dir))?,
        };
        for entry in entries {
            let entry = entry.with_context(|| unreadable(&dir))?;
            let usage = |meta: fs::Metadata| {
                let (size, link) = platform::usage(&entry.path(), &meta)?;
                Ok((meta.is_dir(), size, link))
            };
            let (is_dir, size, link) = match entry.metadata().and_then(usage) {
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                usage => usage.with_context(|| unreadable(&entry.path()))?,
            };
            if is_dir {
                pending.push(entry.path());
            } else if link.is_some_and(|link| !links.insert(link)) {
                continue;
            }
            bytes += size;
        }
    }
    Ok(bytes)
}

fn human(bytes: Option<u64>) -> String {
    let Some(bytes) = bytes else {
        return "unknown size".into();
    };
    let mut value = bytes as f64;
    let mut unit = "B";
    for next in ["KiB", "MiB", "GiB", "TiB"] {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    if unit == "B" {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {unit}")
    }
}

#[derive(Default)]
struct Total {
    repositories: usize,
    known: Option<u64>,
    incomplete: bool,
}

impl Total {
    fn add(&mut self, size: Option<u64>) {
        self.repositories += 1;
        match size {
            Some(bytes) => *self.known.get_or_insert(0) += bytes,
            None => self.incomplete = true,
        }
    }
    /// Unknown when nothing could be measured, zero only for an empty selection.
    fn bytes(&self) -> Option<u64> {
        self.known.or((!self.incomplete).then_some(0))
    }
    fn label(&self) -> String {
        format!(
            "{} {}  {}{}",
            self.repositories,
            if self.repositories == 1 {
                "repository"
            } else {
                "repositories"
            },
            human(self.bytes()),
            if self.incomplete {
                format!(" {}", out(color::WARN, "(incomplete)"))
            } else {
                String::new()
            }
        )
    }
    fn report(&self) -> Value {
        json!({
            "repositories": self.repositories,
            "bytes": self.bytes(),
            "complete": !self.incomplete
        })
    }
}

#[derive(Default)]
struct Namespace {
    total: Total,
    repos: Vec<(Repo, Result<u64>)>,
}

#[derive(Default)]
struct ForgeStats {
    total: Total,
    namespaces: IndexMap<String, Namespace>,
}

struct Stats {
    total: Total,
    forges: IndexMap<String, ForgeStats>,
    unreadable: Vec<layout::Unreadable>,
}

/// The report of `stats --format json`.
pub fn measure(ctx: &Loaded, a: &ArgMatches) -> Result<Value> {
    Ok(report(&collect(ctx, a)?))
}

fn collect(ctx: &Loaded, a: &ArgMatches) -> Result<Stats> {
    // Reports unreadable folders itself, including the root of a forge.
    let mut scan = layout::scan_quietly(ctx)?;
    scan.unreadable.retain(|folder| folder.may_match(a));
    let repos = crate::tags::select(scan.repos, a, strarg(a, "query"))?;
    let sizes = git::pool(&repos, 16, |repo| disk_usage(&repo.path));
    let mut rows: Vec<_> = repos.into_iter().zip(sizes).collect();
    rows.sort_by_key(|(_, size)| std::cmp::Reverse(size.as_ref().ok().copied()));

    let mut total = Total::default();
    let mut forges = IndexMap::<String, ForgeStats>::new();
    for (repo, size) in rows {
        let bytes = size.as_ref().ok().copied();
        let forge = forges.entry(repo.forge.clone()).or_default();
        let namespace = forge.namespaces.entry(repo.owner.clone()).or_default();
        for sum in [&mut total, &mut forge.total, &mut namespace.total] {
            sum.add(bytes);
        }
        namespace.repos.push((repo, size));
    }
    for folder in &scan.unreadable {
        total.incomplete = true;
        let forge = forges.entry(folder.forge.clone()).or_default();
        forge.total.incomplete = true;
        if let Some(namespace) = folder
            .parent()
            .and_then(|owner| forge.namespaces.get_mut(owner))
        {
            namespace.total.incomplete = true;
        }
    }
    forges.sort_by(|_, a, _, b| b.total.known.cmp(&a.total.known));
    for forge in forges.values_mut() {
        forge
            .namespaces
            .sort_by(|_, a, _, b| b.total.known.cmp(&a.total.known));
    }
    Ok(Stats {
        total,
        forges,
        unreadable: scan.unreadable,
    })
}

pub fn run(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let stats = collect(ctx, a)?;
    for folder in &stats.unreadable {
        let line = format!("Cannot read {}: {}", folder.path.display(), folder.error);
        Mark::Error.say(printable(&line));
    }
    let Stats { total, forges, .. } = &stats;
    if output::structured(a) {
        output::report(a, report(&stats))?;
    } else if total.repositories == 0 && !total.incomplete {
        Mark::Info.say("No repos to report on.");
    } else {
        print(total, forges);
    }
    ensure!(
        !total.incomplete,
        "Unable to measure all selected repositories"
    );
    Ok(())
}

fn report(stats: &Stats) -> Value {
    let mut out = stats.total.report();
    out["forges"] = stats
        .forges
        .iter()
        .map(|(alias, forge)| {
            let mut row = forge.total.report();
            row["forge"] = json!(alias);
            row["namespaces"] = forge
                .namespaces
                .iter()
                .map(|(owner, namespace)| {
                    let mut row = namespace.total.report();
                    row["owner"] = json!(owner);
                    row["repos"] = namespace
                        .repos
                        .iter()
                        .map(|(repo, size)| {
                            let mut row = repo.report(&repo.path);
                            row["bytes"] = json!(size.as_ref().ok());
                            row["error"] = json!(size.as_ref().err().map(|e| format!("{e:#}")));
                            row
                        })
                        .collect();
                    row
                })
                .collect();
            row
        })
        .collect();
    out["unreadable"] = stats
        .unreadable
        .iter()
        .map(|f| json!({"forge": f.forge, "localPath": f.path.to_str(), "error": f.error}))
        .collect();
    out
}

fn print(total: &Total, forges: &IndexMap<String, ForgeStats>) {
    let mut rows = vec![];
    for forge in forges.values() {
        for namespace in forge.namespaces.values() {
            for (repo, size) in &namespace.repos {
                let mut line = format!(
                    "{}  {}",
                    out(color::NAME, &repo.name),
                    human(size.as_ref().ok().copied())
                );
                if let Err(error) = size {
                    line += &format!("  {}", out(color::BAD, format!("{error:#}")));
                }
                let mut row = tree::Row::new(repo, line);
                // Every row of a group carries the same totals, so they stay one group.
                row.forge += &format!("  {}", forge.total.label());
                row.owner += &format!("  {}", namespace.total.label());
                rows.push(row);
            }
        }
    }
    if !rows.is_empty() {
        tree::print(&rows);
    }
    println!("  {}  {}", out(color::NAME, "Total"), total.label());
}
