use crate::{
    color::{self, Mark, out},
    config::{Loaded, flag},
    git, gitea, layout, moves,
    output::printable,
    tags,
};
use anyhow::{Result, bail};
use clap::ArgMatches;
use serde_json::{Value, json};
use std::{collections::HashMap, env, path::Path};

pub fn info(a: &ArgMatches) -> Result<()> {
    let config = match Loaded::load(a) {
        Ok(ctx) => {
            json!({"source":ctx.source,"file":ctx.file.as_deref().and_then(Path::to_str),"root":ctx.root()?.to_str(),"forges":ctx.cfg.forges.iter().map(|(k,f)|Ok(json!({"name":k,"type":f.kind,"dir":f.dir,"root":ctx.forge_root(f)?.to_str()}))).collect::<Result<Vec<_>>>()?,"error":null})
        }
        Err(e) => {
            json!({"source":"error","file":null,"root":null,"forges":[],"error":e.to_string()})
        }
    };
    let version = env!("FORGEMAP_VERSION");
    let exe = env::current_exe()?;
    let build = if version.contains("-dev.") {
        "linked"
    } else {
        "release"
    };
    let data = json!({"version":version,"build":{"kind":build},"binary":{"invoked":env::args_os().next().as_deref().and_then(|s| s.to_str()),"resolved":exe.to_str()},"config":config});
    if flag(a, "json") || crate::output::structured(a) {
        crate::output::report(a, data)
    } else {
        println!(
            "forgemap v{version} ({build})\n  binary    {}\n  config    {}\n  root      {}",
            exe.display(),
            config["file"].as_str().unwrap_or("none"),
            config["root"].as_str().unwrap_or("unknown")
        );
        for forge in config["forges"].as_array().into_iter().flatten() {
            if forge["root"] != config["root"] {
                println!(
                    "  root      {} ({})",
                    forge["root"].as_str().unwrap_or("unknown"),
                    forge["name"].as_str().unwrap_or_default()
                );
            }
        }
        if let Some(e) = config["error"].as_str() {
            Mark::Error.say(e);
        }
        Ok(())
    }
}
fn left_frozen(plan: &moves::Plan) -> String {
    format!("{}: frozen, not moved", plan.from.path.display())
}
pub fn validate(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let mut checks = vec![];
    let mut push = |name: &str, severity: &str, message: String| {
        checks.push(json!({"name":name,"severity":severity,"message":message}))
    };
    for (name, f) in &ctx.cfg.forges {
        let (s, m) = if ![
            "git",
            "gitlab",
            "github",
            "azure-devops",
            "codeberg",
            "gitea",
        ]
        .contains(&f.kind.as_str())
        {
            ("fail", format!("unknown type \"{}\"", f.kind))
        } else if f.host.trim().is_empty() {
            ("fail", "host is empty".into())
        } else if f.dir.trim().is_empty() {
            ("fail", "dir is empty".into())
        } else {
            ("ok", format!("{} at {}", f.kind, f.host))
        };
        push(&format!("forge \"{name}\""), s, m);
    }
    for overlap in ctx.overlaps()? {
        push("forge directories", "warn", overlap);
    }
    let def = &ctx.cfg.default_forge;
    if ctx.cfg.forges.contains_key(def) {
        push("defaultForge", "ok", format!("→ {def}"))
    } else {
        push(
            "defaultForge",
            "fail",
            format!("\"{def}\" is not in forges"),
        )
    }
    for path in ctx.roots()? {
        let root = path.display();
        if path.exists() {
            push("root directory", "ok", root.to_string())
        } else {
            push(
                "root directory",
                "fail",
                format!("{root} does not exist (mkdir -p it or fix root in config)"),
            )
        }
    }
    for (cmd, kind, url) in [
        ("git", "", "https://git-scm.com/"),
        ("gh", "github", "https://cli.github.com/"),
        ("glab", "gitlab", "https://gitlab.com/gitlab-org/cli"),
        ("gt", "gitea", gitea::CLI_URL),
    ] {
        let mut targets = ctx
            .cfg
            .forges
            .iter()
            .filter(|(_, f)| kind.is_empty() || f.kind == kind)
            .peekable();
        if targets.peek().is_none() {
            continue;
        }
        let name = format!("{cmd} CLI");
        if !git::installed(cmd) {
            push(&name, "fail", format!("install from {url}"));
            continue;
        }
        if cmd == "gt"
            && let Err(e) = gitea::check_cli()
        {
            push(&name, "fail", e.to_string());
            continue;
        }
        push(&name, "ok", "on PATH".into());
        if flag(a, "fix") {
            continue;
        }
        if cmd == "gt" {
            for (alias, f) in targets {
                let name = format!("gt auth ({alias})");
                match gitea::login(f) {
                    Ok(_) => push(&name, "ok", format!("authenticated at {}", f.host)),
                    Err(e) => push(&name, "warn", format!("{e:#}")),
                }
            }
        } else if matches!(cmd, "gh" | "glab") {
            // Keep the original check name for a single GitHub forge.
            let single_github = cmd == "gh" && targets.clone().nth(1).is_none();
            // Aliases can share a host. Cache only this client's exact hostname
            // (including any port) for this run, and still report every alias.
            let mut logins = HashMap::new();
            for (alias, f) in targets {
                if f.host.trim().is_empty() {
                    continue;
                }
                let name = if single_github {
                    "gh auth".to_owned()
                } else {
                    format!("{cmd} auth ({alias})")
                };
                let mut client = git::adapter(f)?;
                let authenticated = logins.entry(&f.host).or_insert_with(|| {
                    git::success(
                        client
                            .args(["auth", "status", "--hostname", &f.host])
                            .output(),
                    )
                });
                if *authenticated {
                    push(&name, "ok", format!("authenticated at {}", f.host))
                } else {
                    push(
                        &name,
                        "warn",
                        format!(
                            "not logged in — run `{cmd} auth login --hostname {}`",
                            f.host
                        ),
                    )
                }
            }
        }
    }
    let mut layout = layout::scan_quietly(ctx)?;
    for (_, message) in &layout.unavailable {
        push("layout", "fail", message.clone());
    }
    for forge in ctx.cfg.forges.values() {
        let dir = ctx.forge_dir(forge)?;
        let marker = dir.join(".git");
        if marker.symlink_metadata().is_ok() {
            layout.hints.retain(|(path, _)| *path != dir);
            push(
                "layout",
                "fail",
                format!(
                    "{} hides every repository in {}. Look at what it contains, and move it away \
                     if it does not belong there",
                    marker.display(),
                    dir.display()
                ),
            );
        }
    }
    for warning in crate::profile::validate(ctx, &layout.repos) {
        push("Git profiles", "warn", warning);
    }
    let n = layout.repos.len();
    let mut count = format!("{n} repo{}", if n == 1 { "" } else { "s" });
    if layout.hints.is_empty() {
        push("layout", "ok", count)
    } else {
        count += &format!(
            "; {}",
            layout
                .hints
                .iter()
                .take(5)
                .map(|(p, s)| format!("{} {s}", p.display()))
                .collect::<Vec<_>>()
                .join(", ")
        );
        if layout.hints.len() > 5 {
            count += &format!(" (+{} more)", layout.hints.len() - 5);
        }
        push("layout", "warn", count)
    }
    let mut plans = vec![];
    for repo in &layout.repos {
        if let Err(err) = moves::verify_checkout_root(&repo.path) {
            push(
                "origin layout",
                "fail",
                format!("Cannot inspect {}: {err:#}", repo.path.display()),
            );
            continue;
        }
        if moves::linked(repo) {
            continue;
        }
        let message = match moves::plan(ctx, repo, false) {
            Ok(None) => continue,
            Ok(Some(p)) => {
                let reason = if repo.qualified().eq_ignore_ascii_case(&p.to.qualified()) {
                    "case-only mismatch"
                } else {
                    "folder disagrees with origin"
                };
                let detail = format!(
                    "{}: {reason}; expected {}",
                    repo.path.display(),
                    p.to.path.display()
                );
                plans.push(p);
                detail
            }
            Err(err) => format!("{}: {err}", repo.path.display()),
        };
        push("origin layout", "warn", message);
    }
    let mut destinations = std::collections::HashMap::new();
    for p in &plans {
        *destinations.entry(p.to.path.clone()).or_insert(0) += 1;
    }
    plans.retain(|p| {
        if destinations[&p.to.path] == 1 {
            true
        } else {
            push(
                "origin layout",
                "warn",
                format!(
                    "{}: multiple checkouts target {}",
                    p.from.path.display(),
                    p.to.path.display()
                ),
            );
            false
        }
    });
    if flag(a, "fix") {
        plans.retain(|p| match tags::frozen(&p.from.path) {
            Ok(false) => true,
            Ok(true) => {
                push("layout repair", "warn", left_frozen(p));
                false
            }
            Err(e) => {
                push("layout repair", "fail", format!("{e:#}"));
                false
            }
        });
    }
    if flag(a, "fix") && !plans.is_empty() {
        for p in &plans {
            let line = format!("{} → {}", p.from.path.display(), p.to.path.display());
            eprintln!("{}", printable(&line));
        }
        if moves::confirm(a)? {
            for p in plans {
                let (severity, message) =
                    match p.apply(false, true, flag(a, "agents"), &mut std::io::stderr()) {
                        Ok(false) => ("warn", left_frozen(&p)),
                        Ok(true) => (
                            "ok",
                            format!("moved {} to {}", p.from.path.display(), p.to.path.display()),
                        ),
                        Err(e) => ("fail", format!("{}: {e:#}", p.from.path.display())),
                    };
                push("layout repair", severity, message);
            }
        }
    }
    let ok = checks.iter().all(|c| c["severity"] != "fail");
    if flag(a, "json") || crate::output::structured(a) {
        crate::output::report(a, json!({"ok":ok,"checks":checks}))?
    } else {
        for c in checks {
            let text = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or("");
            println!(
                "{} {:22} {}",
                match text("severity") {
                    "ok" => out(color::GOOD, "✓"),
                    "warn" => out(color::WARN, "!"),
                    _ => out(color::BAD, "✗"),
                },
                printable(text("name")),
                printable(text("message"))
            );
        }
        println!(
            "\n{}",
            if ok {
                out(color::GOOD, "All checks passed.")
            } else {
                out(color::BAD, "Validation failed.")
            }
        );
    }
    if !ok {
        bail!("Validation failed.")
    }
    Ok(())
}
