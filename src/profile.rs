use crate::{
    color::{self, Mark},
    config::{self, Loaded, Profile, flag, strarg},
    git, layout, platform,
};
use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
};

fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

fn quote(s: &str) -> Result<String> {
    ensure!(
        !s.contains(['\0', '\r', '\n']),
        "Invalid newline or NUL in Git profile configuration"
    );
    Ok(format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\t', "\\t")
    ))
}

/// The config only the user controls, whichever config is active.
fn user_config() -> Result<Option<serde_json::Value>> {
    let Ok(dir) = config::global_dir() else {
        return Ok(None);
    };
    let Some(path) = config::discover(&dir)? else {
        return Ok(None);
    };
    let Some(file) = crate::update_files::open_plain(&path, false) else {
        return Ok(None);
    };
    config::read(&path, &std::io::read_to_string(file)?).map(Some)
}

fn trusted_values() -> Result<Profile> {
    Ok(user_config()?
        .as_ref()
        .and_then(|value| value.get("allowUnsafeKeys"))
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()?
        .unwrap_or_default())
}

fn render_profile(name: &str, values: &Profile, consent: &Profile) -> Result<String> {
    ensure!(identifier(name), "Invalid profile name {name}");
    let mut result = String::new();
    for (key, value) in values {
        let lower = key.to_ascii_lowercase();
        let safe = lower.starts_with("user.")
            || matches!(
                lower.as_str(),
                "gpg.format"
                    | "gpg.mintrustlevel"
                    | "gpg.ssh.allowedsignersfile"
                    | "gpg.ssh.revocationfile"
                    | "commit.gpgsign"
                    | "tag.gpgsign"
            );
        ensure!(
            safe || consent.get(key) == Some(value),
            "Profile {name}: {key} needs exact user-level allowUnsafeKeys consent"
        );
        let (section, rest) = key
            .split_once('.')
            .context("Expected a Git section and variable")?;
        let (sub, var) = rest
            .rsplit_once('.')
            .map_or((None, rest), |(sub, v)| (Some(sub), v));
        let valid = |s: &str| {
            s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        };
        ensure!(
            valid(section) && valid(var),
            "Invalid Git profile key {key}"
        );
        result.push_str(&format!(
            "[{section}{}]\n\t{var} = {}\n",
            sub.map(quote)
                .transpose()?
                .map_or(String::new(), |s| format!(" {s}")),
            quote(value)?
        ));
    }
    Ok(result)
}

/// Each profile needs a file of its own, also where names ignore case or are reserved.
fn check_file_names(ctx: &Loaded) -> Result<()> {
    let mut files = BTreeMap::new();
    for name in ctx.cfg.profiles.keys() {
        let file = PathBuf::from(format!("{name}.inc"));
        platform::check_names(&file).with_context(|| format!("Invalid profile name {name}"))?;
        if let Some(other) = files.insert(platform::folded(&file), name) {
            bail!("Profiles {other} and {name} differ only in case. Rename one of them");
        }
    }
    Ok(())
}

fn files(ctx: &Loaded, generation: &Path) -> Result<BTreeMap<String, String>> {
    check_file_names(ctx)?;
    let mut result = BTreeMap::new();
    let consent = trusted_values()?;
    for (name, values) in &ctx.cfg.profiles {
        result.insert(
            format!("profiles/{name}.inc"),
            render_profile(name, values, &consent)?,
        );
    }
    let mut remote = String::new();
    let mut local = String::new();
    for forge in ctx.cfg.forges.values() {
        let mut rules = Vec::new();
        if let Some(name) = &forge.profile {
            rules.push(("", name))
        }
        for (prefix, ns) in &forge.namespaces {
            if let Some(name) = &ns.profile {
                rules.push((prefix.as_str(), name))
            }
        }
        rules.sort_by_key(|(prefix, _)| prefix.len());
        for (prefix, name) in rules {
            ensure!(
                ctx.cfg.profiles.contains_key(name),
                "Unknown profile {name}"
            );
            ensure!(
                prefix.is_empty()
                    || prefix.split('/').all(if forge.is_azure() {
                        layout::azure_name
                    } else {
                        identifier
                    }),
                "Invalid namespace prefix {prefix}"
            );
            ensure!(
                !forge.dir.is_empty()
                    && Path::new(&forge.dir)
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_))),
                "Invalid profile forge directory"
            );
            ensure!(
                !forge.host.is_empty()
                    && forge
                        .host
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-.:[]".contains(&c)),
                "Invalid profile forge host"
            );
            let root = ctx.forge_root(forge)?;
            let root = platform::canonicalize(&root).unwrap_or(root);
            let path = root.join(&forge.dir).join(prefix);
            let path = platform::git_text(path.to_str().context("Profile path is not UTF-8")?);
            let path = path.trim_end_matches('/');
            let escape = |s: &str| {
                s.replace('\\', "\\\\")
                    .replace('[', "\\[")
                    .replace('*', "\\*")
                    .replace('?', "\\?")
            };
            let append = |buf: &mut String, cond: String| -> Result<()> {
                buf.push_str(&format!(
                    "[includeIf {}]\n\tpath = {}\n",
                    quote(&cond)?,
                    quote(&platform::git_text(
                        generation
                            .join(format!("profiles/{name}.inc"))
                            .to_str()
                            .context("Profile path is not UTF-8")?
                    ))?
                ));
                Ok(())
            };
            for suffix in ["*/**/.git", "*/**/.git/worktrees/**"] {
                append(
                    &mut local,
                    format!("{}:{}/{suffix}", platform::GITDIR, escape(path)),
                )?;
            }
            let host = escape(&forge.host);
            let endpoint = url::Url::parse(&format!("https://{}/", forge.host))?;
            let ssh = escape(endpoint.host_str().context("Missing forge hostname")?);
            let scope = if prefix.is_empty() {
                "**".into()
            } else if forge.is_azure() {
                format!("{}/**", layout::percent_encode(prefix))
            } else {
                format!("{prefix}/**")
            };
            for url in [
                format!("https://{host}/{scope}"),
                format!("http://{host}/{scope}"),
                format!("https://*@{host}/{scope}"),
                format!("http://*@{host}/{scope}"),
            ] {
                append(&mut remote, format!("hasconfig:remote.*.url:{url}"))?;
            }
            // hasconfig matches raw URL strings case-sensitively. Bracket
            // expressions make only the SSH alias case-insensitive.
            let alias_patterns = forge.aliases.iter().map(|alias| {
                let mut pattern = String::new();
                for c in alias.chars() {
                    if c.is_ascii_alphabetic() {
                        pattern.extend(['[', c.to_ascii_lowercase(), c.to_ascii_uppercase(), ']']);
                    } else {
                        pattern.push(c);
                    }
                }
                pattern
            });
            let implied = ctx.cfg.implied_ssh_host(forge).map(str::to_owned);
            let scp_scope = if prefix.is_empty() { "*/**" } else { &scope };
            for ssh in std::iter::once(ssh).chain(implied).chain(alias_patterns) {
                for url in [
                    format!("ssh://{ssh}/{scope}"),
                    format!("ssh://*@{ssh}/{scope}"),
                    format!("ssh://{ssh}:*/{scope}"),
                    format!("ssh://*@{ssh}:*/{scope}"),
                    format!("*@{ssh}:{scp_scope}"),
                    format!("{ssh}:{scp_scope}"),
                ] {
                    append(&mut remote, format!("hasconfig:remote.*.url:{url}"))?;
                }
            }
        }
    }
    result.insert(
        "source".into(),
        ctx.file
            .as_deref()
            .unwrap_or(&ctx.dir)
            .display()
            .to_string(),
    );
    remote.push_str(&local);
    result.insert("rules.inc".into(), remote);
    Ok(result)
}

fn supported_git() -> Result<()> {
    let version = git::git(Path::new("."), &["--version"])?;
    let mut parts = version
        .split_whitespace()
        .nth(2)
        .unwrap_or_default()
        .split('.');
    let mut next = || {
        parts
            .next()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(0)
    };
    ensure!(
        (next(), next()) >= (2, 36),
        "Git 2.36 or newer is required for profiles ({version})"
    );
    Ok(())
}

fn validate_settings(name: &str, values: &Profile, staged: &Path) -> Result<()> {
    for (key, value) in values {
        let git_accepts = |kind: &str| {
            git::tool("git")
                .args(["config", "--file"])
                .arg(staged)
                .args(["--no-includes", "--type", kind, "--get-all", key])
                .output()
                .map(|out| out.status.success())
        };
        let valid = match key.to_ascii_lowercase().as_str() {
            "commit.gpgsign" | "tag.gpgsign" | "user.useconfigonly" => git_accepts("bool")?,
            "gpg.ssh.allowedsignersfile" | "gpg.ssh.revocationfile" => git_accepts("path")?,
            "gpg.format" => matches!(value.as_str(), "openpgp" | "x509" | "ssh"),
            "gpg.mintrustlevel" => matches!(
                value.to_ascii_lowercase().as_str(),
                "undefined" | "never" | "marginal" | "fully" | "ultimate"
            ),
            _ => true,
        };
        ensure!(valid, "Profile {name}: invalid value for {key}");
    }
    Ok(())
}

fn apply(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    check_file_names(ctx)?;
    // Git runs commands named in these files, so no other user may change them.
    let base = config::global_dir()?;
    let dir = base.join("git");
    let private = |path: &Path| -> Result<bool> {
        platform::create_dir(path, 0o700)?;
        Ok(!platform::dir_exposed(path)?)
    };
    ensure!(
        private(&base)?,
        "{} is writable by other users. First {} it. Then review its files and their permissions, delete its `git` directory if there is one and try again",
        base.display(),
        platform::PROTECT
    );
    ensure!(
        private(&dir)?,
        "{} is writable by other users. Delete it and run `forgemap profile apply` again",
        dir.display()
    );
    // The files inside follow the umask, so the directory has to keep others out.
    platform::restrict_dir(&dir)?;
    supported_git()?;
    let lock = crate::update_files::open_plain(&dir.join("apply.lock"), true)
        .context("Could not open the profile generation lock")?;
    lock.lock()?;
    let current = dir.join("current");
    let already_current = current.is_dir()
        && !stale(ctx)?
        && (configured(ctx)
            || fs::read_to_string(current.join("source")).ok().as_deref()
                == Some(
                    &ctx.file
                        .as_deref()
                        .unwrap_or(&ctx.dir)
                        .display()
                        .to_string(),
                ));
    let stage = tempfile::Builder::new()
        .prefix("generation-")
        .tempdir_in(&dir)?;
    let entries = files(ctx, stage.path())?;
    fs::create_dir(stage.path().join("profiles"))?;
    for (name, text) in &entries {
        fs::write(stage.path().join(name), text)?;
    }
    for (name, values) in &ctx.cfg.profiles {
        validate_settings(
            name,
            values,
            &stage.path().join(format!("profiles/{name}.inc")),
        )?;
    }
    let include = current.join("rules.inc");
    let value = platform::git_text(include.to_str().context("Profile path is not UTF-8")?);
    let value = value.as_str();
    let list = git::tool("git")
        .args([
            "config",
            "--global",
            "--no-includes",
            "--fixed-value",
            "--get-all",
            "include.path",
            value,
        ])
        .output()?;
    ensure!(
        list.status.success() || list.status.code() == Some(1),
        "Could not read global Git configuration"
    );
    let installed = list.status.success();
    let add = if installed {
        false
    } else {
        writeln!(
            crate::output::progress(a),
            "Proposed global Git include: include.path = {}",
            quote(value)?
        )?;
        flag(a, "yes")
            || ((crate::output::input_allowed() && std::io::stdin().is_terminal())
                && std::io::stderr().is_terminal()
                && dialoguer::Confirm::with_theme(&*color::theme())
                    .with_prompt("Add this include to your global Git configuration?")
                    .default(false)
                    .interact()?)
    };
    let activation = platform::Activation::prepare(stage, &current)?;
    if add {
        git::git(
            Path::new("."),
            &["config", "--global", "--add", "include.path", value],
        )?;
    }
    let report = || {
        crate::output::result(
            a,
            serde_json::json!({"include":value,"included":installed || add}),
        )
    };
    if already_current {
        return report();
    }
    if let Err(e) = activation.apply() {
        if add {
            git::git(
                Path::new("."),
                &[
                    "config",
                    "--global",
                    "--fixed-value",
                    "--unset-all",
                    "include.path",
                    value,
                ],
            )?;
        }
        return Err(e.into());
    }
    report()
}

fn configured(ctx: &Loaded) -> bool {
    !ctx.cfg.profiles.is_empty()
        || ctx
            .cfg
            .forges
            .values()
            .any(|f| f.profile.is_some() || f.namespaces.values().any(|n| n.profile.is_some()))
}

fn stale(ctx: &Loaded) -> Result<bool> {
    let Ok(dir) = config::global_dir() else {
        return Ok(configured(ctx));
    };
    let current = dir.join("git/current");
    if !configured(ctx)
        && fs::read_to_string(current.join("source")).ok().as_deref()
            != Some(
                &ctx.file
                    .as_deref()
                    .unwrap_or(&ctx.dir)
                    .display()
                    .to_string(),
            )
    {
        return Ok(false);
    }
    let Ok(generation) = platform::active_profile_dir(&current) else {
        return Ok(true);
    };
    let expected = files(ctx, &generation)?;
    let names = match fs::read_dir(generation.join("profiles")) {
        Ok(files) => files.count(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e.into()),
    };
    Ok(names != ctx.cfg.profiles.len()
        || expected.iter().any(|(file, text)| {
            fs::read_to_string(generation.join(file)).as_ref().ok() != Some(text)
        }))
}

const STALE: &str = "Git profile files are stale; run forgemap profile apply";

pub fn load(a: &ArgMatches) -> Result<Loaded> {
    let ctx = Loaded::load(a)?;
    match stale(&ctx) {
        Ok(true) => Mark::Warning.say(STALE),
        Err(e) if configured(&ctx) => Mark::Warning.say(format!("Git profiles: {e}")),
        _ => {}
    }
    Ok(ctx)
}

fn profile_path(name: &str) -> Result<PathBuf> {
    ensure!(identifier(name), "Invalid profile name");
    Ok(config::global_dir()?
        .join("git/current/profiles")
        .join(format!("{name}.inc")))
}

fn local_exception(repo: &Path, name: Option<&str>) -> Result<()> {
    let dir = profile_path("placeholder")?
        .parent()
        .context("Missing profile directory")?
        .to_owned();
    let prefix = platform::git_text(dir.to_str().context("Profile path is not UTF-8")?);
    let mut pattern = String::from("^");
    for c in prefix.chars() {
        if r"\.^$|()[]{}*+?".contains(c) {
            pattern.push('\\')
        }
        pattern.push(c);
    }
    pattern.push_str("/[A-Za-z0-9._-]+[.]inc$");
    if let Some(n) = name {
        let p = profile_path(n)?;
        ensure!(p.is_file(), "Profile {n} has not been applied");
        git::checkout_git(
            repo,
            &[
                "config",
                "--local",
                "--replace-all",
                "include.path",
                &platform::git_text(p.to_str().unwrap()),
                &pattern,
            ],
        )?;
    } else {
        let status = git::checkout_command(repo)?
            .args(["config", "--local", "--unset-all", "include.path", &pattern])
            .status()?;
        ensure!(
            status.success() || status.code() == Some(5),
            "Could not remove local profile"
        );
    }
    Ok(())
}

fn query(repo: &Path, args: &[&str]) -> Result<Vec<String>> {
    let out = git::checkout_command(repo)?
        .args(["config", "-z"])
        .args(args)
        .output()?;
    if out.status.code() == Some(1) {
        return Ok(Vec::new());
    }
    ensure!(
        out.status.success(),
        "Could not read Git configuration in {}",
        repo.display()
    );
    Ok(String::from_utf8(out.stdout)?
        .split_terminator('\0')
        .map(str::to_owned)
        .collect())
}

/// A folder in the form that compares like the `gitdir` condition of the rules. Git
/// ignores the case of ASCII letters only.
fn as_gitdir(path: &Path) -> PathBuf {
    match path.to_str() {
        Some(text) if platform::GITDIR.ends_with("/i") => text.to_ascii_lowercase().into(),
        _ => path.to_owned(),
    }
}

/// The profile of a namespace. `form` turns a prefix into the form that `owner` has.
fn selected<'a>(
    forge: &'a config::Forge,
    owner: &Path,
    form: fn(&Path) -> PathBuf,
) -> Option<&'a str> {
    forge
        .namespaces
        .iter()
        .filter_map(|(prefix, ns)| {
            let name = ns.profile.as_deref()?;
            owner
                .starts_with(form(Path::new(prefix)))
                .then_some((prefix.len(), name))
        })
        .max_by_key(|(length, _)| *length)
        .map(|(_, name)| name)
        .or(forge.profile.as_deref())
}

// Git's hasconfig predicates inspect raw remote URLs. Keep their authority and
// component boundaries when finding multiple matching profiles for diagnostics.
fn remote_parts(url: &str) -> Option<(&str, &str, bool)> {
    if let Some((scheme, rest)) = url.split_once("://") {
        if !matches!(scheme, "http" | "https" | "ssh") {
            return None;
        }
        let (authority, path) = rest.split_once('/')?;
        Some((authority.rsplit('@').next()?, path, scheme == "ssh"))
    } else {
        let (authority, path) = url.rsplit_once(':')?;
        Some((authority.rsplit('@').next()?, path, true))
    }
}

#[derive(serde::Serialize)]
struct IdentityValue {
    key: String,
    value: String,
    scope: String,
    origin: String,
}

#[derive(Default, serde::Serialize)]
struct Description {
    profiles: Vec<String>,
    settings: Vec<IdentityValue>,
    warnings: Vec<String>,
}

fn describe(ctx: &Loaded, repo: &Path) -> Result<Description> {
    let common = platform::canonicalize(&crate::worktrees::git_common(repo)?)?;
    let mut warnings = Vec::new();
    let mut names = BTreeSet::new();
    let mut managed = false;
    for forge in ctx.cfg.forges.values() {
        let root = ctx.forge_root(forge)?;
        let root = platform::canonicalize(&root).unwrap_or(root);
        if let Some(owner) = as_gitdir(&common)
            .strip_prefix(as_gitdir(&root.join(&forge.dir)))
            .ok()
            .and_then(Path::parent)
            .and_then(Path::parent)
            && let Some(n) = selected(forge, owner, as_gitdir)
        {
            managed = true;
            names.insert(n);
        }
    }
    if !managed {
        for entry in query(repo, &["--get-regexp", r"^remote\..*\.url$"])? {
            let Some((host, path, ssh)) = entry.split_once('\n').and_then(|(_, u)| remote_parts(u))
            else {
                continue;
            };
            let Some(owner) = Path::new(path).parent() else {
                continue;
            };
            for f in ctx.cfg.forges.values() {
                let matches = if ssh {
                    let actual = url::Url::parse(&format!("ssh://{host}"));
                    let configured = url::Url::parse(&format!("https://{}", f.host));
                    matches!((actual,configured),(Ok(a),Ok(b)) if a.host_str().is_some_and(|h|
                        b.host_str().is_some_and(|other| other.eq_ignore_ascii_case(h)) ||
                        ctx.cfg.implied_ssh_host(f).is_some_and(|other| other.eq_ignore_ascii_case(h)) ||
                        f.aliases.iter().any(|alias| alias.eq_ignore_ascii_case(h))))
                } else {
                    f.host == host
                };
                if !matches {
                    continue;
                }
                let decoded = owner
                    .to_str()
                    .filter(|_| f.is_azure())
                    .and_then(layout::percent_decode);
                if let Some(n) = selected(
                    f,
                    decoded.as_deref().map_or(owner, Path::new),
                    Path::to_owned,
                ) {
                    names.insert(n);
                }
            }
        }
        if names.len() > 1 {
            warnings.push(format!(
                "Conflicting remote profiles: {}",
                names.iter().copied().collect::<Vec<_>>().join(", ")
            ));
        }
    }
    let base = config::global_dir().ok().map(|dir| dir.join("git"));
    let exception_dir = base.as_ref().map(|base| base.join("current/profiles"));
    let includes = query(
        repo,
        &["--local", "--no-includes", "--get-all", "include.path"],
    )?;
    if let Some(n) = includes
        .iter()
        .rev()
        .map(Path::new)
        .find(|p| exception_dir.is_some() && p.parent() == exception_dir.as_deref())
        .and_then(Path::file_stem)
        .and_then(|s| s.to_str())
    {
        names.clear();
        let known = ctx.cfg.profiles.keys();
        let known = known
            .map(String::as_str)
            .find(|k| platform::same_name(k, n));
        names.insert(known.unwrap_or(n));
    }
    let mut keys: BTreeSet<&str> = ["user.name", "user.email", "user.signingkey"]
        .into_iter()
        .collect();
    let mut description = Description::default();
    let consent = trusted_values()?;
    for name in &names {
        if let Some(p) = ctx.cfg.profiles.get(*name) {
            render_profile(name, p, &consent)?;
            keys.extend(p.keys().map(String::as_str));
            description.profiles.push(name.to_string());
        } else {
            warnings.push(format!("Unknown selected profile {name}"));
        }
    }
    let selected = names.iter().copied().next().filter(|_| names.len() == 1);
    for key in keys {
        let expected = selected.and_then(|n| Some((n, ctx.cfg.profiles.get(n)?.get(key)?)));
        let result = query(repo, &["--show-origin", "--show-scope", "--get", key])?;
        match result.as_slice() {
            [scope, origin, value] => {
                description.settings.push(IdentityValue {
                    key: key.to_owned(),
                    value: value.clone(),
                    scope: scope.clone(),
                    origin: origin.clone(),
                });
                let generated = origin
                    .strip_prefix("file:")
                    .zip(base.as_ref())
                    .is_some_and(|(s, base)| Path::new(s).starts_with(base));
                if let Some((name, configured)) = expected {
                    if scope == "global" && !generated {
                        warnings.push(format!("Global {key} at {origin} shadows profile {name}"));
                    }
                    if configured != value {
                        warnings.push(format!(
                            "Identity drift for {key} at {origin} (expected profile {name})"
                        ));
                    }
                }
            }
            [] => {
                if let Some((name, _)) = expected {
                    warnings.push(format!("Identity drift: missing {key} from profile {name}"));
                }
            }
            _ => bail!("Unexpected Git config output for {key}"),
        }
    }
    description.warnings = warnings;
    Ok(description)
}

pub fn validate(ctx: &Loaded, repos: &[layout::Repo]) -> Vec<String> {
    let mut warnings = Vec::new();
    match stale(ctx) {
        Ok(true) => warnings.push("Git profile files are stale; run forgemap profile apply".into()),
        Err(e) if configured(ctx) => warnings.push(e.to_string()),
        _ => {}
    }
    if !configured(ctx) {
        return warnings;
    }
    if let Err(e) = supported_git() {
        warnings.push(e.to_string());
        return warnings;
    }
    let mut dirs: Vec<_> = repos.iter().map(|r| r.path.clone()).collect();
    // An external clone is not in the layout scan. Also diagnose the repository
    // validate was invoked in when a remote rule could apply to it.
    if let Ok(path) = git::git(Path::new("."), &["rev-parse", "--show-toplevel"]) {
        let path = platform::git_path(path.as_bytes());
        if !dirs.contains(&path) {
            dirs.push(path);
        }
    }
    for path in dirs {
        match describe(ctx, &path) {
            Ok(description) => warnings.extend(
                description
                    .warnings
                    .into_iter()
                    .map(|m| format!("{}: {m}", path.display())),
            ),
            Err(e) => warnings.push(format!("{}: {e}", path.display())),
        }
    }
    warnings
}

pub fn run(ctx: &Loaded, args: &ArgMatches) -> Result<()> {
    let (sub, a) = args.subcommand().unwrap();
    if sub == "apply" {
        return apply(ctx, a);
    }
    if stale(ctx)? {
        Mark::Warning.say(STALE);
    }
    let path = if let Some(s) = strarg(a, "slug") {
        if sub == "show" {
            layout::locate_named(ctx, s, true)?.path
        } else {
            layout::locate_to_change(ctx, s)?.path
        }
    } else {
        git::current_checkout()?
    };
    match sub {
        "set" => {
            let name = strarg(a, "profile").unwrap();
            ensure!(
                ctx.cfg.profiles.contains_key(name),
                "Unknown profile {name}"
            );
            local_exception(&path, Some(name))?;
            crate::output::result(a, serde_json::json!({"path":path.to_str(),"profile":name}))
        }
        "unset" => {
            local_exception(&path, None)?;
            crate::output::result(a, serde_json::json!({"path":path.to_str(),"profile":null}))
        }
        "show" => {
            let description = describe(ctx, &path)?;
            if crate::output::structured(a) {
                return crate::output::report(
                    a,
                    serde_json::json!({"path":path.to_str(),"identity":description}),
                );
            }
            for name in description.profiles {
                println!("Profile {name}");
            }
            for IdentityValue {
                key,
                value,
                scope,
                origin,
            } in description.settings
            {
                println!("{key} = {value} ({scope}, {origin})");
            }
            for warning in description.warnings {
                println!("{warning}");
            }
            Ok(())
        }
        _ => bail!("Unknown profile command"),
    }
}
