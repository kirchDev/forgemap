use crate::{
    color::{self, Mark, out},
    config::{self, AZURE_HOST, AZURE_SSH_HOST, Config, Forge, bitbucket_host, flag, strarg},
    git::{checkout_git, remote},
    layout::{self, Repo},
    output::printable,
    platform, tree,
    worktrees::is_bare,
};
use anyhow::{Context, Result, ensure};
use clap::ArgMatches;
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn dirs(p: &Path) -> Result<Vec<PathBuf>> {
    let mut list = Vec::new();
    for e in fs::read_dir(p)? {
        let e = e?;
        if e.file_type()?.is_dir() && !e.file_name().as_encoded_bytes().starts_with(b".") {
            list.push(e.path());
        }
    }
    list.sort();
    Ok(list)
}
fn discover(server: &Path, p: &Path, out: &mut Vec<Repo>) -> Result<()> {
    let rel = p.strip_prefix(server)?;
    let depth = rel.components().count();
    if depth > layout::MAX_DEPTH {
        return Ok(());
    }
    let marker = p.join(".git").symlink_metadata().is_ok();
    let children = if marker { vec![] } else { dirs(p)? };
    if depth >= 2 && (marker || children.is_empty()) {
        out.push(Repo {
            forge: server.file_name().unwrap().to_string_lossy().into(),
            owner: layout::slashed(rel.parent().unwrap()),
            name: p.file_name().unwrap().to_string_lossy().into(),
            path: p.into(),
        });
    } else {
        for c in children {
            discover(server, &c, out)?;
        }
    }
    Ok(())
}
fn finding(kind: &str, message: impl ToString) -> Value {
    json!({"kind":kind,"severity":if kind=="remote-check-skipped"{"ok"}else{"warn"},"message":message.to_string()})
}
fn local(r: &Repo) -> (Value, Option<layout::Slug>) {
    let mut findings = vec![];
    let mut remotes = vec![];
    let mut origin = None;
    let mut parsed = None;
    if checkout_git(&r.path, &["rev-parse", "--is-inside-work-tree"]).is_ok_and(|s| s == "true") {
        for line in checkout_git(&r.path, &["config", "--get-regexp", r"^remote\..*\.url$"])
            .unwrap_or_default()
            .lines()
        {
            if let Some((key, url)) = line.split_once(' ')
                && let Some(n) = key
                    .strip_prefix("remote.")
                    .and_then(|k| k.strip_suffix(".url"))
            {
                remotes.push(json!({"name":n,"url":url}));
            }
        }
        origin = checkout_git(&r.path, &["remote", "get-url", "origin"]).ok();
        if let Some(url) = &origin {
            if remotes.len() > 1 {
                findings.push(finding(
                    "multiple-remotes",
                    format!("{} remotes configured; comparing origin", remotes.len()),
                ));
            }
            parsed = layout::parse_remote(url).ok();
            if parsed.is_none() {
                findings.push(finding("origin-mismatch", "could not parse origin URL"));
            }
        } else {
            let names = remotes
                .iter()
                .filter_map(|v| v["name"].as_str())
                .collect::<Vec<_>>()
                .join(", ");
            findings.push(finding(
                "no-origin",
                if names.is_empty() {
                    "no origin remote".into()
                } else {
                    format!("no origin remote (other remotes: {names})")
                },
            ));
        }
    } else {
        findings.push(finding("not-a-git-repo", "not a git repository"));
    }
    (
        json!({"serverDir":r.forge,"owner":r.owner,"repo":r.name,"localPath":r.path.to_str(),"originUrl":origin,"remotes":remotes,"findings":findings}),
        parsed,
    )
}
fn is_repository(dir: &Path) -> bool {
    let has = |name| dir.join(name).symlink_metadata().is_ok();
    // A namespace can hold repositories named objects and refs.
    has(".git") || has("HEAD") && is_bare(dir)
}
enum Fix<'a> {
    Move(&'a Path, PathBuf),
    SetOrigin(&'a Path, String),
}

impl Fix<'_> {
    fn report(&self) -> Value {
        match self {
            Self::Move(from, to) => {
                json!({"action":"move-folder","from":from.to_str(),"to":to.to_str()})
            }
            Self::SetOrigin(path, url) => {
                json!({"action":"set-origin-url","localPath":path.to_str(),"url":url})
            }
        }
    }

    fn apply(&self, root: &Path, configured: &config::Loaded) -> Result<bool> {
        match self {
            Self::Move(from, to) => {
                if to.exists() {
                    return Ok(false);
                }
                config::check_placement(to)?;
                // A link in the collection can lead into a repository as well.
                for (to, root) in [(to, root), (&config::physical(to), &config::physical(root))] {
                    let parents = to.ancestors().skip(1);
                    for dir in parents.take_while(|dir| !root.starts_with(dir)) {
                        ensure!(
                            !is_repository(dir),
                            "Cannot put a checkout at {}: {} is a repository",
                            printable(&to.to_string_lossy()),
                            printable(&dir.to_string_lossy())
                        );
                    }
                }
                // The imported directory decides the place, not a config.
                ensure!(
                    !config::enters_settings(to, root),
                    "Cannot put a checkout at {}: the path leaves {} for a hidden folder of your home directory \
                     or your config directory{}. Move the repository yourself, or import without --fix",
                    to.display(),
                    root.display(),
                    platform::MORE_SETTINGS
                );
                fs::create_dir_all(to.parent().context("missing parent")?)?;
                let previous = config::physical(from);
                fs::rename(from, to)?;
                crate::t3::moved(configured, &previous, to);
            }
            Self::SetOrigin(path, url) => {
                checkout_git(path, &["remote", "set-url", "origin", url])?;
            }
        }
        Ok(true)
    }
}

pub fn run(a: &ArgMatches) -> Result<()> {
    ensure!(
        strarg(a, "type").is_none_or(|v| v == "forgemap"),
        "Unknown import type"
    );
    let format = strarg(a, "format").unwrap_or("pretty");
    ensure!(
        matches!(format, "json" | "yaml" | "pretty"),
        "Invalid format"
    );
    let root = platform::native(std::path::absolute(a.get_one::<PathBuf>("path").unwrap())?);
    let configured = if config::discover(&root)?.is_some() {
        config::Loaded::load_from(a, &root)?
    } else {
        config::Loaded::load(a)?
    };
    let mut repos = vec![];
    for s in dirs(&root)? {
        discover(&s, &s, &mut repos)?;
    }
    let mut tallies = IndexMap::<String, (usize, IndexMap<String, usize>)>::new();
    let locals = crate::git::parallel(&repos, 16, local);
    for (r, (_, parsed)) in repos.iter().zip(&locals) {
        let (count, hosts) = tallies.entry(r.forge.clone()).or_default();
        *count += 1;
        if let Some(h) = parsed.as_ref().and_then(|s| s.host.as_ref()) {
            // Both Azure DevOps hosts serve the same repositories.
            let h = if h.eq_ignore_ascii_case(AZURE_SSH_HOST) {
                AZURE_HOST
            } else {
                bitbucket_host(h)
            };
            *hosts.entry(h.to_owned()).or_default() += 1;
        }
    }
    let mut cfg = Config {
        root: ".".into(),
        default_forge: String::new(),
        forges: IndexMap::new(),
        ..Config::default()
    };
    let mut best = None;
    for (name, (n, hosts)) in tallies {
        let host = hosts
            .into_iter()
            .rev()
            .max_by_key(|(_, n)| *n)
            .map(|(h, _)| h)
            .unwrap_or_default();
        let target = root.join(&name);
        let mut known = configured
            .cfg
            .forges
            .iter()
            // A plain Git forge on an Azure DevOps host keeps its own layout.
            .filter(|(_, f)| {
                f.dir == name
                    && (!f.aliases.is_empty() || [AZURE_HOST, AZURE_SSH_HOST].contains(&&*f.host))
            })
            .collect::<Vec<_>>();
        // Forges in different roots can use the same directory name.
        known.sort_by_key(|(_, f)| configured.forge_dir(f).ok().as_ref() != Some(&target));
        let (key, forge) = if let Some((key, f)) = known.first() {
            let mut forge = (*f).clone();
            // The derived config has the imported directory as its root.
            forge.root = None;
            ((*key).clone(), forge)
        } else {
            (
                name.clone(),
                Forge {
                    kind: match host.as_str() {
                        "github.com" => "github",
                        AZURE_HOST => "azure-devops",
                        _ => "git",
                    }
                    .into(),
                    host,
                    dir: name,
                    ..Forge::default()
                },
            )
        };
        let rank = (forge.host == "github.com", n);
        if best.is_none_or(|b| rank > b) {
            cfg.default_forge = key.clone();
            best = Some(rank);
        }
        ensure!(
            !cfg.forges.contains_key(&key),
            "Forge key {key} identifies more than one imported directory"
        );
        for name in forge.profile_names() {
            let profile = configured
                .cfg
                .profiles
                .get(name)
                .with_context(|| format!("Unknown profile {name}"))?;
            cfg.profiles.insert(name.clone(), profile.clone());
        }
        cfg.forges.insert(key, forge);
    }
    let mut reports = vec![];
    let mut fixes = vec![];
    let mut issues = 0;
    let mut pretty = vec![];
    for ((mut report, parsed), r) in locals.into_iter().zip(&repos) {
        let f = cfg
            .forges
            .values()
            .find(|f| f.dir == r.forge)
            .context("Forge directory is not configured")?;
        let origin = report["originUrl"].as_str().unwrap_or("").to_string();
        let findings = report["findings"].as_array_mut().unwrap();
        if let Some(s) = parsed {
            let slug = s
                .address_for(f)
                .ok()
                .map(|(owner, name)| format!("{owner}/{name}"));
            match &slug {
                Some(slug) if *slug != r.slug() => {
                    let fix = Fix::Move(&r.path, platform::native(root.join(&r.forge).join(slug)));
                    let mut msg = finding(
                        "origin-mismatch",
                        format!("folder {} != origin {slug}", r.slug()),
                    );
                    msg["fix"] = fix.report();
                    findings.push(msg);
                    fixes.push(fix);
                }
                Some(_) => {}
                None => findings.push(finding("origin-mismatch", "could not parse origin URL")),
            }
            if let Some(h) = &s.host
                && !s.matches_host(f)
            {
                findings.push(finding(
                    "host-unmatched",
                    format!("origin host {h} differs from forge host {}", f.host),
                ));
            }
            if flag(a, "no-remote-check") {
                findings.push(finding(
                    "remote-check-skipped",
                    "remote check skipped (--no-remote-check)",
                ));
            } else if let Some(slug) = slug {
                match remote(f, &slug, &origin) {
                    Ok(Some(other)) if other != slug => {
                        let mut msg = finding("remote-moved", format!("remote moved to {other}"));
                        let fix =
                            Fix::SetOrigin(&r.path, format!("https://{}/{other}.git", f.host));
                        msg["fix"] = fix.report();
                        fixes.push(fix);
                        findings.push(msg)
                    }
                    Ok(None) => findings.push(finding(
                        "remote-gone",
                        format!("remote {slug} no longer exists"),
                    )),
                    Err(e) => findings.push(finding(
                        "remote-check-unknown",
                        format!("remote check inconclusive: {e}"),
                    )),
                    _ => {}
                }
            }
        }
        let warnings = findings
            .iter()
            .filter(|v| v["severity"] != "ok")
            .filter_map(|v| v["message"].as_str())
            .collect::<Vec<_>>()
            .join("; ");
        if !warnings.is_empty() {
            issues += 1;
        }
        pretty.push(tree::Row::new(
            r,
            if warnings.is_empty() {
                format!("{} {}", out(color::GOOD, "✓"), out(color::NAME, &r.name))
            } else {
                let (mark, name) = (out(color::WARN, "!"), out(color::NAME, &r.name));
                format!("{mark} {name}  {}", printable(&warnings))
            },
        ));
        reports.push(report);
    }
    let mut doc = json!({"path":root.to_str(),"type":"forgemap","derived":cfg,"repos":reports});
    doc["derived"]["root"] = json!(root.to_str());
    let mut moved = std::collections::HashMap::new();
    if flag(a, "fix") {
        let mut applied = vec![];
        // Update origins at their current location before moving any folders.
        fixes.sort_by_key(|fix| matches!(fix, Fix::Move(..)));
        for fix in &fixes {
            if fix.apply(&root, &configured)? {
                if let Fix::Move(from, to) = fix {
                    moved.insert(*from, to.as_path());
                }
                applied.push(fix.report());
            }
        }
        doc["applied"] = json!(applied);
    }
    doc["summary"] = json!({"repos":repos.len(),"withFindings":issues,"fixable":fixes.len()});
    if crate::output::structured(a) {
        crate::output::report(a, doc)?
    } else {
        println!("Scanned {} (forgemap)\n", root.display());
        if pretty.is_empty() {
            Mark::Info.say("No repos found.");
        } else {
            tree::print(&pretty);
            println!();
        }
        println!("Derived config");
        for (i, (name, forge)) in cfg.forges.iter().enumerate() {
            let branch = if i + 1 == cfg.forges.len() {
                "└──"
            } else {
                "├──"
            };
            let host = if forge.host.is_empty() {
                "(unknown host)"
            } else {
                &forge.host
            };
            println!("{branch} {name}  {} @ {host} → {}", forge.kind, forge.dir);
        }
        let fixed = doc["applied"]
            .as_array()
            .map(|a| format!(", {} fixed", a.len()))
            .unwrap_or_default();
        println!();
        println!(
            "{} repos, {issues} with findings, {} fixable{fixed}",
            repos.len(),
            fixes.len()
        );
    }
    if !flag(a, "no-write-config") && (!repos.is_empty() || flag(a, "force")) {
        let out = a
            .get_one::<PathBuf>("out")
            .map(std::path::absolute)
            .transpose()?
            .unwrap_or(root.clone());
        if out != root {
            cfg.root = root;
        }
        config::save_derived(&cfg, &out, flag(a, "force"), true)?;
    }
    let paths = repos.iter().map(|repo| {
        moved
            .get(repo.path.as_path())
            .copied()
            .unwrap_or(&repo.path)
    });
    crate::t3::register(&configured, paths.filter(|path| path.join(".git").exists()));
    Ok(())
}
