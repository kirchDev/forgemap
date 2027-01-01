use crate::{
    address::Address,
    color::{self, Mark, out},
    config::{Forge, Loaded, flag, strarg},
    gitea,
    hooks::Hooks,
    layout::{self, Repo},
    output::printable,
    platform,
    projects::{Projects, folder},
    tree,
    version::Version,
};
use anstyle::Style;
use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::ArgMatches;
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::OnceLock,
};

/// Read independent repository state concurrently while retaining scan order in reports.
pub fn parallel<T: Sync, U: Send>(
    items: &[T],
    workers: usize,
    f: impl Fn(&T) -> U + Sync,
) -> Vec<U> {
    let size = items.len().div_ceil(workers.max(1)).max(1);
    std::thread::scope(|scope| {
        let jobs: Vec<_> = items
            .chunks(size)
            .map(|chunk| scope.spawn(|| chunk.iter().map(&f).collect::<Vec<_>>()))
            .collect();
        jobs.into_iter()
            .flat_map(|job| job.join().expect("repository worker panicked"))
            .collect()
    })
}

/// Hand out one item at a time, so a slow repository occupies a single worker.
/// Results keep the order of the items.
pub fn pool<T: Sync, U: Send>(items: &[T], workers: usize, f: impl Fn(&T) -> U + Sync) -> Vec<U> {
    let queue = std::sync::Mutex::new(items.iter().enumerate());
    let results = std::sync::Mutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|scope| {
        for _ in 0..workers.min(items.len()) {
            scope.spawn(|| {
                loop {
                    let Some((i, item)) = queue.lock().unwrap().next() else {
                        break;
                    };
                    let result = f(item);
                    results.lock().unwrap().push((i, result));
                }
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by_key(|(i, _)| *i);
    results.into_iter().map(|(_, result)| result).collect()
}

/// The worker limit shared by `sync`, `exec`, `restore` and batch clones.
pub fn worker_limit(a: &ArgMatches) -> Result<usize> {
    worker_limit_with_default(a, 4)
}

fn worker_limit_with_default(a: &ArgMatches, default: usize) -> Result<usize> {
    if flag(a, "sequential") {
        return Ok(1);
    }
    Ok(strarg(a, "concurrency")
        .map(str::parse::<usize>)
        .transpose()?
        .unwrap_or(default)
        .max(1))
}

pub fn current_checkout() -> Result<PathBuf> {
    let mut path = platform::current_dir()?;
    let ascent = git(&path, &["rev-parse", "--show-cdup"])?;
    // Git may step over a broken .git directory on its way to a valid parent.
    // Bind to the first marker within its discovery range, including gitfiles.
    for _ in Path::new(&ascent).components() {
        match path.join(".git").symlink_metadata() {
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                path.pop();
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(path)
}

/// The absolute entries of PATH. A relative or empty entry would find programs in
/// the checkout they run in.
pub fn search_path() -> OsString {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let entries = std::env::split_paths(&path).filter(|entry| entry.is_absolute());
    std::env::join_paths(entries)
        .ok()
        .filter(|path| !path.is_empty())
        .unwrap_or_else(platform::fallback_path)
}

/// Keep a program that runs in a checkout from finding programs or the user's
/// settings in there.
pub fn own_environment(command: &mut Command) {
    command.env("PATH", search_path());
    platform::protect_lookup(command);
    for name in ["HOME", "XDG_CONFIG_HOME"] {
        if std::env::var_os(name).is_some_and(|dir| !Path::new(&dir).is_absolute()) {
            command.env_remove(name);
        }
    }
}

/// Git or a forge client. All of them start here.
pub fn tool(name: &str) -> Command {
    let mut command = Command::new(platform::tool(name, &search_path()));
    own_environment(&mut command);
    // The forge clients would color the reports that forgemap reads.
    command.env_remove("CLICOLOR_FORCE");
    command
}

/// Whether `tool` finds the program.
pub fn installed(name: &str) -> bool {
    executable(name).is_some()
}

pub fn executable(name: &str) -> Option<PathBuf> {
    let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&search_path())
        .map(|dir| dir.join(&name))
        .find(|path| platform::is_executable(path))
}

/// Let Git discover the checkout and enforce ownership, then verify the exact root.
pub fn checkout_command(path: &Path) -> Result<Command> {
    let (cmd, mirror) = repository_command(path)?;
    ensure!(!mirror, "{} is a mirror", path.display());
    Ok(cmd)
}

pub fn is_mirror(path: &Path) -> bool {
    repository_command(path).is_ok_and(|(_, mirror)| mirror)
}

fn local_git(path: &Path) -> Command {
    let mut git = tool("git");
    git.current_dir(path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_DISCOVERY_ACROSS_FILESYSTEM");
    git
}

fn repository_command(path: &Path) -> Result<(Command, bool)> {
    let root = platform::canonicalize(path)
        .with_context(|| format!("Cannot resolve checkout {}", path.display()))?;
    let top = match git_stdout(
        &mut local_git(&root),
        path,
        &["rev-parse", "--show-toplevel"],
    ) {
        Ok(top) => top,
        Err(_)
            if root
                .join(".git")
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_dir())
                && verify_mirror(&root, &root.join(".git")).is_ok() =>
        {
            return Ok((local_git(&root), true));
        }
        Err(error) => return Err(error),
    };
    let top = path_line(&top);
    ensure!(
        top.is_absolute() && platform::canonicalize(&top)? == root,
        "Expected the root of a checkout: {}",
        path.display()
    );
    Ok((local_git(&root), false))
}

fn verify_mirror(path: &Path, git_dir: &Path) -> Result<()> {
    let mut cmd = local_git(path);
    let rev = git_stdout(
        &mut cmd,
        path,
        &["rev-parse", "--absolute-git-dir", "--is-bare-repository"],
    )?;
    let bare_dir = rev
        .strip_suffix(b"\ntrue\n")
        .context("Expected a bare Git repository")?;
    ensure!(
        platform::git_path(bare_dir) == git_dir,
        "Expected the mirror Git directory at {}",
        git_dir.display()
    );
    let mirror = |args: &[&str]| git_stdout(&mut local_git(path), path, args);
    ensure!(
        mirror(&[
            "config",
            "--local",
            "-z",
            "--bool",
            "--get",
            "remote.origin.mirror"
        ])? == b"true\0"
            && mirror(&[
                "config",
                "--local",
                "-z",
                "--get-all",
                "remote.origin.fetch"
            ])?
            .strip_suffix(b"\0")
                == Some(MIRROR_REFS.as_bytes()),
        "Expected a mirror of every origin ref"
    );
    Ok(())
}

/// A temporary gitfile lets Git discover the staged mirror with
/// `safe.bareRepository=explicit` and still check ownership. A marker inside
/// the staging folder would expose an unfinished mirror to the layout scanner.
fn mirror_check_dir(git_dir: &Path) -> Result<tempfile::TempDir> {
    use std::io::Write;
    let check = tempfile::tempdir()?;
    platform::restrict_dir(check.path())?;
    let dir = platform::private_dir(check.path())?;
    let mut marker = fs::File::create_new(dir.join(".git"))?;
    marker.write_all(b"gitdir: ")?;
    marker.write_all(git_dir.as_os_str().as_encoded_bytes())?;
    Ok(check)
}

/// Whether a checkout is a linked worktree. Fails if it is no checkout at all.
pub fn is_linked(path: &Path) -> Result<bool> {
    let dirs = checkout_bytes(
        path,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
        ],
    )?;
    // Only a main checkout prints the same line twice. A path can contain newlines.
    let (dir, common) = dirs.split_at(dirs.len() / 2);
    Ok(dir != common)
}

pub fn checkout_git(path: &Path, args: &[impl AsRef<OsStr>]) -> Result<String> {
    git_output(&mut checkout_command(path)?, path, args)
}

pub fn repository_origin(path: &Path) -> Result<String> {
    let (mut git, mirror) = repository_command(path)?;
    if mirror {
        mirror_origin(&mut git, path)
    } else {
        git_output(&mut git, path, &["remote", "get-url", "origin"])
    }
}

pub fn checkout_bytes(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    git_stdout(&mut checkout_command(path)?, path, args)
}

pub fn checkout_path(path: &Path, args: &[&str]) -> Result<PathBuf> {
    Ok(path_line(&checkout_bytes(path, args)?))
}

fn path_line(bytes: &[u8]) -> PathBuf {
    // Remove only Git's terminating LF. A Unix path can contain arbitrary other bytes.
    platform::git_path(bytes.strip_suffix(b"\n").unwrap_or(bytes))
}

pub fn git(p: &Path, args: &[&str]) -> Result<String> {
    git_output(tool("git").current_dir(p), p, args)
}

fn git_output(command: &mut Command, p: &Path, args: &[impl AsRef<OsStr>]) -> Result<String> {
    Ok(String::from_utf8(git_stdout(command, p, args)?)?
        .trim_end_matches(['\r', '\n'])
        .to_string())
}

fn git_stdout(command: &mut Command, p: &Path, args: &[impl AsRef<OsStr>]) -> Result<Vec<u8>> {
    // Inspecting a partial clone must not download missing file contents. Only
    // adding a worktree needs them.
    if args[0].as_ref() != "worktree" {
        command.env("GIT_NO_LAZY_FETCH", "1");
    }
    let out = command.env("GIT_OPTIONAL_LOCKS", "0").args(args).output()?;
    if !out.status.success() {
        if out.stderr.starts_with(b"fatal: detected dubious ownership") {
            bail!("Git refused {} because of dubious ownership", p.display());
        }
        bail!(
            "git {} failed in {}",
            Path::new(args[0].as_ref()).display(),
            p.display()
        );
    }
    Ok(out.stdout)
}

const BATCH_SSH: &str = "ssh -oBatchMode=yes -oConnectTimeout=5";
const MIRROR_REFS: &str = "+refs/*:refs/*";

/// The forge's CLI with the user's own Git and SSH environment, prompts included.
fn forge_command(f: &Forge) -> Result<Command> {
    Ok(match f.kind.as_str() {
        "github" => {
            let mut cmd = tool("gh");
            cmd.env("GH_HOST", &f.host);
            cmd
        }
        "gitlab" => {
            let mut cmd = tool("glab");
            cmd.env("GITLAB_HOST", &f.host);
            cmd
        }
        "gitea" => gitea::command(f)?,
        "git" | "azure-devops" => tool("git"),
        "codeberg" => {
            bail!("Codeberg runs Forgejo, which Gitea's CLI does not support. Use type: git.")
        }
        _ => bail!("Forge type {} has no adapter. Use type: git.", f.kind),
    })
}

pub fn adapter(f: &Forge) -> Result<Command> {
    let mut c = forge_command(f)?;
    c.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", BATCH_SSH);
    Ok(c)
}

fn quiet_glab(cmd: &mut Command) {
    cmd.env("GLAB_NO_PROMPT", "1")
        .env("GLAB_CHECK_UPDATE", "false")
        .env("GLAB_SEND_TELEMETRY", "false")
        .env("GLAB_NO_MINDER_PROMPT", "true");
}

/// Network commands must finish even when an SSH helper is hung.
pub(crate) fn network(command: &mut Command) -> std::io::Result<Output> {
    output_within(command, std::time::Duration::from_secs(30))
}

pub(crate) fn output_within(
    command: &mut Command,
    limit: std::time::Duration,
) -> std::io::Result<Output> {
    Captured::spawn(command)?.wait(limit)
}

/// Separate launch failures from errors after a command may have taken effect.
pub(crate) struct Captured {
    group: zunder_platform::OwnedChild,
    stdout: fs::File,
    stderr: fs::File,
}

impl Captured {
    pub(crate) fn spawn(command: &mut Command) -> std::io::Result<Self> {
        // Temporary files avoid a full pipe blocking the child before it exits.
        let stdout = tempfile::tempfile()?;
        let stderr = tempfile::tempfile()?;
        let group = zunder_platform::OwnedChild::spawn(
            command
                .stdin(Stdio::null())
                .stdout(stdout.try_clone()?)
                .stderr(stderr.try_clone()?),
        )?;
        Ok(Self {
            group,
            stdout,
            stderr,
        })
    }

    pub(crate) fn wait(mut self, limit: std::time::Duration) -> std::io::Result<Output> {
        use std::{
            io::{Read, Seek},
            time::{Duration, Instant},
        };
        let deadline = Instant::now() + limit;
        let status = loop {
            if self.group.exited()? {
                break self.group.finish()?;
            }
            if Instant::now() >= deadline {
                self.group.finish()?;
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        self.stdout.rewind()?;
        self.stderr.rewind()?;
        let mut out = Vec::new();
        let mut err = Vec::new();
        self.stdout.read_to_end(&mut out)?;
        self.stderr.read_to_end(&mut err)?;
        Ok(Output {
            status,
            stdout: out,
            stderr: err,
        })
    }
}

/// What a forge says about a repository.
pub struct Remote {
    pub path: String,
    /// The addresses it announces for Git, if its CLI returns them.
    pub addresses: Option<Vec<String>>,
    pub empty: bool,
}

/// The string values of these fields, without those the forge left out.
fn announced(repo: &Value, fields: [&str; 2]) -> Vec<String> {
    let url = |field| repo[field].as_str().map(str::to_owned);
    fields.into_iter().filter_map(url).collect()
}

impl Remote {
    /// Why Git does not reach this repository through the origin, whose path is `slug`.
    /// `expanded` says that an insteadOf rule already changed it. Git applies only one.
    pub fn objection(
        &self,
        f: &Forge,
        slug: &str,
        origin: &str,
        expanded: impl Fn() -> bool,
    ) -> Option<String> {
        // A path that is not the name of the repository belongs to a server below a subpath.
        let announced: Vec<_> = self
            .addresses
            .as_ref()?
            .iter()
            .filter_map(|address| Address::parse(address))
            .filter(|address| address.path.eq_ignore_ascii_case(&self.path))
            .collect();
        let origin = Address::parse(origin).filter(|origin| origin.path == slug);
        if let Some(origin) = &origin
            && announced.iter().any(|address| address.same_server(origin))
        {
            return None;
        }
        let setting = origin.and_then(|origin| {
            announced
                .iter()
                .find_map(|address| address.port_setting(&origin))
        });
        let hint = setting
            .filter(|_| !expanded())
            .map_or_else(String::new, |setting| {
                format!(" (if ~/.ssh/config sets its SSH port, run {setting})")
            });
        Some(format!(
            "origin is not an address that {} announces for the repository{hint}",
            f.host
        ))
    }
}

/// Whether this is an address of the repository on a host of its forge.
pub fn belongs_to(ctx: &Loaded, repo: &Repo, address: &Address) -> bool {
    layout::resolve_remote(ctx, &address.to_string(), Some(&repo.forge))
        .is_ok_and(|remote| remote.identity(ctx) == repo.identity(ctx))
}

/// The path of the repository on the forge, which differs from the slug after a rename.
pub fn remote(f: &Forge, slug: &str, origin: &str) -> Result<Option<String>> {
    Ok(look_up(f, slug, origin)?.map(|remote| remote.path))
}

pub fn look_up(f: &Forge, slug: &str, origin: &str) -> Result<Option<Remote>> {
    if f.kind == "gitea" {
        let Some(repo) = gitea::view(f, slug)? else {
            return Ok(None);
        };
        let path = repo["full_name"].as_str().context("missing Gitea path")?;
        gitea::check_slug(path)?;
        return Ok(Some(Remote {
            path: path.to_owned(),
            addresses: Some(announced(&repo, ["clone_url", "ssh_url"])),
            empty: repo["empty"].as_bool().context("missing Gitea state")?,
        }));
    }
    let mut cmd = adapter(f)?;
    let (endpoint, field) = match f.kind.as_str() {
        "github" => {
            cmd.env("GH_PROMPT_DISABLED", "1")
                .env("GH_NO_UPDATE_NOTIFIER", "1")
                .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1");
            (format!("repos/{slug}"), "full_name")
        }
        "gitlab" => {
            quiet_glab(&mut cmd);
            let project: String = url::form_urlencoded::byte_serialize(slug.as_bytes()).collect();
            (format!("projects/{project}"), "path_with_namespace")
        }
        _ => return git_remote(&mut cmd, slug, origin),
    };
    let out = network(cmd.args(["api", &endpoint, "--include"]))
        .context("Cannot run the forge client for the repository lookup")?;
    let (status, body) = http_answer(&out.stdout).with_context(|| {
        format!(
            "Forge client did not return an HTTP response ({})",
            out.status
        )
    })?;
    if status == 404 {
        return Ok(None);
    }
    ensure!(
        status == 200 && out.status.success(),
        "Repository lookup failed (HTTP {status})"
    );
    let project: Value = serde_json::from_slice(body).context("Invalid repository reply")?;
    let path = project[field]
        .as_str()
        .context("Missing canonical repository path")?;
    layout::parse(path)?;
    Ok(Some(Remote {
        path: path.to_owned(),
        addresses: (f.kind == "gitlab")
            .then(|| announced(&project, ["http_url_to_repo", "ssh_url_to_repo"])),
        empty: false,
    }))
}

fn http_answer(bytes: &[u8]) -> Option<(u16, &[u8])> {
    let mut lines = bytes.split_inclusive(|&byte| byte == b'\n');
    let first = lines.next()?;
    let mut parts = std::str::from_utf8(first).ok()?.split_ascii_whitespace();
    let version = parts.next()?.strip_prefix("HTTP/")?;
    let status = parts.next()?;
    if !matches!(version, "1.0" | "1.1" | "2" | "2.0" | "3" | "3.0") || status.len() != 3 {
        return None;
    }
    let status = status.parse().ok()?;
    let mut end = first.len();
    for line in lines {
        end += line.len();
        if matches!(line, b"\r\n" | b"\n") {
            return Some((status, &bytes[end..]));
        }
    }
    None
}

fn git_remote(cmd: &mut Command, slug: &str, origin: &str) -> Result<Option<Remote>> {
    // The URL already came from the checkout. Run the transport without its local config.
    let neutral = tempfile::tempdir()?;
    let out = network(
        cmd.current_dir(neutral.path())
            .env(
                "GIT_CEILING_DIRECTORIES",
                std::env::join_paths(neutral.path().parent())?,
            )
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_DISCOVERY_ACROSS_FILESYSTEM")
            .env("GIT_ALLOW_PROTOCOL", "ssh:https:http:git")
            .env(
                "GIT_SSH_COMMAND",
                format!("{BATCH_SSH} -oStrictHostKeyChecking=yes -oUpdateHostKeys=no"),
            )
            .env("GIT_ASKPASS", "")
            .env_remove("SSH_ASKPASS")
            .env("GCM_INTERACTIVE", "never")
            .env("LC_ALL", "C")
            .args([
                "-c",
                "credential.interactive=false",
                "ls-remote",
                "--",
                origin,
            ]),
    )
    .context("Cannot run git ls-remote")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        ensure!(
            !err.lines()
                .any(|line| line.starts_with("fatal: Authentication failed for ")
                    || line.starts_with("remote: HTTP Basic: Access denied")
                    || line.ends_with("Permission denied (publickey).")),
            "Git authentication or access was denied"
        );
        // Git omits HTTP userinfo from fatal diagnostics.
        let redacted = http_origin_without_userinfo(origin);
        let diagnostic_origin = redacted.as_deref().unwrap_or(origin);
        if let Some(status) = err
            .lines()
            .find_map(|line| git_http_status(line, diagnostic_origin))
        {
            if status == 404 {
                return Ok(None);
            }
            bail!("Git lookup failed (HTTP {status})");
        }
        if err.lines().any(|line| {
            line.strip_prefix("fatal: repository '")
                .and_then(|line| line.strip_suffix("' not found"))
                .is_some_and(|url| {
                    url.trim_end_matches('/') == diagnostic_origin.trim_end_matches('/')
                })
        }) {
            return Ok(None);
        }
        bail!("Git could not check the remote ({})", out.status);
    }
    let refs = std::str::from_utf8(&out.stdout).context("Invalid git ls-remote reply")?;
    ensure!(
        refs.lines().all(|line| {
            line.split_once('\t').is_some_and(|(oid, name)| {
                matches!(oid.len(), 40 | 64)
                    && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
                    && (name == "HEAD" || name.starts_with("refs/"))
            })
        }),
        "Invalid git ls-remote reply"
    );
    Ok(Some(Remote {
        path: slug.to_owned(),
        addresses: None,
        empty: false,
    }))
}

fn http_origin_without_userinfo(origin: &str) -> Option<String> {
    let (scheme, rest) = origin.split_once("://")?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let (authority, path) = rest.split_once('/')?;
    let (_, host) = authority.rsplit_once('@')?;
    Some(format!("{scheme}://{host}/{path}"))
}

fn git_http_status(line: &str, origin: &str) -> Option<u16> {
    let (address, status) = line
        .strip_prefix("fatal: unable to access '")?
        .rsplit_once("': The requested URL returned error: ")?;
    if matches!(origin.split_once("://"), Some(("https" | "http", _)))
        && origin.trim_end_matches('/') == address.trim_end_matches('/')
    {
        return status.parse().ok();
    }
    None
}
fn is_checkout(path: &Path) -> bool {
    // From the checkout root, --show-prefix adds an empty line after "true".
    let location = checkout_git(
        path,
        &["rev-parse", "--is-inside-work-tree", "--show-prefix"],
    );
    path.join(".git").exists() && location.is_ok_and(|value| value == "true")
}

/// Verify a single clone before offering its path for navigation.
pub fn verify_clone_path(ctx: &Loaded, repo: &Repo) -> Result<()> {
    let path = &repo.path;
    ensure!(is_checkout(path), "{} is not a checkout", path.display());
    let origin = checkout_git(path, &["remote", "get-url", "origin"])?;
    let remote = layout::resolve_remote(ctx, &origin, Some(&repo.forge))?;
    ensure!(remote.identity(ctx) == repo.identity(ctx), mismatch(repo));
    Ok(())
}

// Keep the API on the configured forge while Git uses the chosen SSH account.
// Git saves the URL it was passed, so clone restores the original alias afterward.
fn alias_clone_target(
    cmd: &mut Command,
    forge: &Forge,
    prefix: &str,
    repo: &Repo,
) -> Result<(String, Vec<String>)> {
    let path = repo.remote_path(forge, true);
    let (endpoint, sources) = match forge.kind.as_str() {
        "github" | "gitea" => {
            let web = url::Url::parse(&format!("https://{}", forge.host))?;
            let hostname = web.host_str().context("Missing forge hostname")?;
            (
                web.to_string(),
                vec![web.to_string(), format!("git@{hostname}:")],
            )
        }
        // glab only recognises the git@ form of SCP syntax. Give it an SSH
        // URL, then let Git use the original SCP path relative to the login home.
        "gitlab" if prefix.ends_with(':') && !prefix.starts_with("git@") => {
            let authority = prefix.trim_end_matches(':');
            let host = authority.rsplit('@').next().unwrap_or(authority);
            let endpoint = format!("ssh://{host}/");
            (endpoint.clone(), vec![endpoint])
        }
        _ => return Ok((format!("{prefix}{path}"), Vec::new())),
    };
    replace_urls(cmd, prefix, &sources)?;
    Ok((format!("{endpoint}{path}"), sources))
}

/// Let Git use `base` wherever an address starts with one of the sources.
fn replace_urls(cmd: &mut Command, base: &str, sources: &[String]) -> Result<()> {
    let key = format!("url.{base}.insteadOf");
    let settings: Vec<_> = sources.iter().map(|s| (&*key, s.as_str())).collect();
    add_settings(cmd, &settings)
}

/// Give Git settings that win over those of the user and of the repository.
fn add_settings(cmd: &mut Command, settings: &[(&str, &str)]) -> Result<()> {
    let count = std::env::var("GIT_CONFIG_COUNT")
        .unwrap_or_else(|_| "0".into())
        .parse::<usize>()?;
    let total = count
        .checked_add(settings.len())
        .context("Invalid Git configuration count")?;
    cmd.env("GIT_CONFIG_COUNT", total.to_string());
    for (i, (key, value)) in settings.iter().enumerate() {
        cmd.env(format!("GIT_CONFIG_KEY_{}", count + i), key)
            .env(format!("GIT_CONFIG_VALUE_{}", count + i), value);
    }
    Ok(())
}

fn github_mirror_credentials(cmd: &mut Command, forge: &Forge) -> Result<()> {
    if forge.kind == "github" && std::env::var_os("GH_TOKEN").is_some_and(|token| !token.is_empty())
    {
        // Git consults gh only for requests to this HTTPS host. The token stays in gh's environment.
        let key = format!("credential.https://{}.helper", forge.host);
        add_settings(cmd, &[(&key, ""), (&key, "!gh auth git-credential")])?;
    }
    Ok(())
}

/// Development builds can report `glab DEV ()`. Only a successful invocation
/// with no release number is an unknown version.
fn glab_version(forge: &Forge) -> Result<Option<&'static Version>> {
    static VERSION: OnceLock<Result<Option<Version>, String>> = OnceLock::new();
    let check = || -> Result<Option<Version>> {
        ensure!(
            installed("glab"),
            "glab is not installed. Install the GitLab CLI"
        );
        let mut cmd = adapter(forge)?;
        quiet_glab(&mut cmd);
        let out = network(cmd.arg("--version")).context("Cannot run glab --version")?;
        ensure!(
            out.status.success(),
            "glab --version failed ({})",
            out.status
        );
        let output = String::from_utf8_lossy(&out.stdout);
        Ok(["glab version ", "Current glab version: ", "glab "]
            .into_iter()
            .find_map(|prefix| output.strip_prefix(prefix))
            .and_then(|v| v.split_whitespace().next())
            .and_then(Version::parse))
    };
    VERSION
        .get_or_init(|| check().map_err(|e| format!("{e:#}")))
        .as_ref()
        .map(Option::as_ref)
        .map_err(|e| anyhow!(e.clone()))
}

/// glab reads a host like git:8443 as a URL, even without the two slashes.
fn glab_reads_as_url(host: &str) -> bool {
    host.split_once(':').is_some_and(|(name, _)| {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "git" | "ssh" | "http" | "https"
        )
    })
}

/// glab passes an explicit URL straight to Git. Use the project's own address
/// for the configured protocol, including the server's SSH port.
fn gitlab_announced_target(ctx: &Loaded, forge: &Forge, repo: &Repo) -> Result<String> {
    let mut cmd = adapter(forge)?;
    quiet_glab(&mut cmd);
    let protocol = network(cmd.args(["config", "get", "git_protocol", "--host", &forge.host]))?;
    ensure!(
        protocol.status.success(),
        "Cannot read the Git protocol of glab"
    );
    let ssh = match protocol.stdout.trim_ascii() {
        b"ssh" => true,
        b"https" => false,
        _ => bail!("Invalid Git protocol from glab"),
    };
    let remote = look_up(forge, &repo.slug(), "")?.context("Repository not found on GitLab")?;
    let url = remote.addresses.into_iter().flatten().find(|url| {
        Address::parse(url).is_some_and(|address| {
            address.is_ssh() == ssh && !address.has_web_login() && belongs_to(ctx, repo, &address)
        })
    });
    url.with_context(|| {
        format!(
            "{} did not announce a matching clone address for {}",
            forge.host,
            repo.qualified()
        )
    })
}

/// Prepare a forgemap process that nobody watches. Git asks nothing, runs no hooks of a
/// repository and gives up on a dead connection, also if nobody can end it any more.
pub fn unattended(cmd: &mut Command, ssh: &BatchSsh) -> Result<()> {
    refuse_prompts(cmd, ssh.program());
    let hooks = HOOK_EVENTS.map(|event| format!("hook.{event}.enabled"));
    let mut settings = vec![
        ("core.hooksPath", "/dev/null"),
        ("core.fsmonitor", "false"),
        // It would go on in the background.
        ("maintenance.auto", "false"),
        ("http.lowSpeedLimit", "1"),
        ("http.lowSpeedTime", "120"),
    ];
    settings.extend(hooks.iter().map(|key| (key.as_str(), "false")));
    add_settings(cmd, &settings)
}

/// The events of `git clone`, `fetch`, `worktree add` and what they call. Hooks for them can
/// also be in the Git config. Git 2.54 knows such hooks, but has no switch for an event yet.
const HOOK_EVENTS: [&str; 5] = [
    "post-checkout",
    "post-index-change",
    "post-merge",
    "pre-auto-gc",
    "reference-transaction",
];

/// Before origin gets the SSH alias: the client must have cloned the requested
/// repository, from an address that Git replaced with the alias. Git sends the
/// path as it is written, so this compares the text and parses nothing.
fn verify_alias_clone(ctx: &Loaded, repo: &Repo, sources: &[String]) -> Result<()> {
    let bytes = stored_origin(repo)?;
    let origin = std::str::from_utf8(&bytes)?
        .strip_suffix('\n')
        .unwrap_or("");
    let forge = &ctx.cfg.forges[&repo.forge];
    ensure!(
        alias_origin_matches(forge, repo, origin, sources),
        mismatch(repo)
    );
    Ok(())
}

fn alias_origin_matches(forge: &Forge, repo: &Repo, origin: &str, sources: &[String]) -> bool {
    let expected = repo.remote_path(forge, true);
    let bare = expected.strip_suffix(".git").unwrap_or(&expected);
    sources.iter().any(|source| {
        origin.strip_prefix(source).is_some_and(|path| {
            [&expected, bare].iter().any(|wanted| {
                path == *wanted
                    || forge.case_insensitive_slugs() && path.eq_ignore_ascii_case(wanted)
            })
        })
    })
}

fn mismatch(repo: &Repo) -> String {
    let path = repo.path.display();
    format!("Origin at {path} does not match {}", repo.qualified())
}

/// The error for a finished clone whose origin was refused.
fn refused_clone(ctx: &Loaded, repo: &Repo, reason: anyhow::Error) -> anyhow::Error {
    if !is_checkout(&repo.path) {
        return reason;
    }
    let name = stored_origin(repo)
        .ok()
        .and_then(|origin| Address::parse(std::str::from_utf8(&origin).ok()?.trim_end()))
        .and_then(|address| {
            layout::resolve_remote(ctx, &address.to_string(), Some(&repo.forge)).ok()
        })
        .filter(|other| other.identity(ctx) != repo.identity(ctx))
        .map(|other| {
            let name = other.qualified();
            format!(" The forge may have renamed the repository to {name}.")
        });
    anyhow!(
        "{reason:#}.{} The checkout stays at {}",
        name.unwrap_or_default(),
        repo.path.display()
    )
}

/// The value in the config, since get-url expands insteadOf rules.
fn stored_origin(repo: &Repo) -> Result<Vec<u8>> {
    checkout_bytes(
        &repo.path,
        &["config", "--local", "--get-all", "remote.origin.url"],
    )
}

pub fn alias_prefix(input: &str) -> Result<String> {
    if input.trim().starts_with("ssh://") {
        let mut url = url::Url::parse(input.trim())?;
        let _ = url.set_password(None);
        url.set_query(None);
        url.set_fragment(None);
        url.set_path("/");
        Ok(url.into())
    } else {
        let (authority, _) = input
            .trim()
            .split_once(':')
            .context("Missing SSH authority")?;
        Ok(format!("{authority}:"))
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CloneMode {
    Single,
    Batch,
    Discovery,
    Restore,
}

/// The result of a clone command for one repository.
pub struct Checkout {
    pub repo: Repo,
    /// False if the checkout was already there.
    pub created: bool,
    pub mirror: bool,
    /// The SSH alias it was cloned through.
    pub ssh_alias: Option<String>,
}

/// How a clone shares the terminal with the rest of its batch.
#[derive(Clone, Copy)]
pub enum CloneIo<'a> {
    /// The only clone running: progress and questions go to the terminal.
    Terminal,
    /// One of several: output is held until the clone ends, questions fail it.
    /// Carries the SSH program for users who configured none, and collects the folders that
    /// failed clones created. Other clones may still need those.
    Captured(&'a BatchSsh, &'a std::sync::Mutex<Vec<PathBuf>>),
}

fn mirror_requested(args: &ArgMatches, forge: &Forge) -> bool {
    // Only the clone command has this argument. Create, fork and restore use working checkouts.
    args.try_get_one::<bool>("mirror")
        .is_ok_and(|value| forge.mirror || value == Some(&true))
}

/// Git resolves GIT_SSH_COMMAND, then core.sshCommand, then GIT_SSH. Only Git can
/// look up core.sshCommand, since an includeIf may match the new repository alone.
/// So the non-interactive default takes the last place, which holds a program
/// without options. The name tells Git that it accepts OpenSSH options.
#[derive(Default)]
pub struct BatchSsh {
    program: Option<(tempfile::TempDir, PathBuf)>,
    /// Why there is no program, until a clone has reported it.
    problem: std::sync::Mutex<Option<anyhow::Error>>,
}

impl BatchSsh {
    fn new() -> Self {
        Self::with(BATCH_SSH)
    }

    /// For `unattended`: also ends a connection that broke down later.
    pub fn unattended() -> Self {
        Self::with(&format!("{BATCH_SSH} -oServerAliveInterval=15"))
    }

    fn with(command: &str) -> Self {
        if std::env::var_os("GIT_SSH").is_some() {
            return Self::default();
        }
        match platform::ssh_program(command) {
            Ok(program) => Self {
                program,
                ..Self::default()
            },
            Err(e) => Self {
                problem: Some(e).into(),
                ..Self::default()
            },
        }
    }

    fn program(&self) -> Option<&Path> {
        self.program.as_ref().map(|(_, program)| program.as_path())
    }

    /// Say once that a clone has no timeout, if it depends on the missing program.
    fn warn(&self, uses_ssh: impl Fn() -> bool) {
        let mut problem = self.problem.lock().unwrap();
        if problem.is_some()
            && uses_ssh()
            && !own_ssh_command()
            && let Some(e) = problem.take()
        {
            let message = format!("parallel SSH clones have no connect timeout. {e:#}");
            Mark::Warning.labelled("Warning:", message);
        }
    }
}

/// Git with the settings that a new repository gets, not those of the current one.
fn outside_git(args: &[&str]) -> Option<String> {
    let mut cmd = tool("git");
    // Who can create this folder can also change the Git settings of the user. The folder
    // around it has to exist, or Git fails on an includeIf.
    let missing = crate::config::home().ok()?.join(".forgemap-no-repository");
    cmd.env("GIT_DIR", missing);
    let out = cmd.args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    out.status.success().then_some(text)
}

/// Whether Git connects through SSH for a clone target, which can be a plain slug.
fn uses_ssh(f: &Forge, target: &str) -> bool {
    let mut url = target.to_owned();
    if !target.contains(':') {
        let host = if f.kind == "gitlab" { "--host" } else { "-h" };
        let asks_for_ssh = || {
            let protocol = forge_command(f).and_then(|mut cmd| {
                cmd.args(["config", "get", "git_protocol", host, &f.host]);
                Ok(cmd.output()?)
            });
            protocol.is_ok_and(|out| out.stdout.trim_ascii() == b"ssh")
        };
        // A Gitea clone already asked gt, and gets a slug only for HTTPS.
        url = if f.kind != "gitea" && asks_for_ssh() {
            format!("git@{}:{target}.git", f.host)
        } else {
            format!("https://{}/{target}.git", f.host)
        };
    }
    // `insteadOf` can turn the address into another one.
    let url = outside_git(&["ls-remote", "--get-url", "--", &url]).unwrap_or(url);
    match url.split_once("://") {
        Some((scheme, _)) => scheme.contains("ssh"),
        // One letter before the colon is a drive.
        None => url
            .split('/')
            .next()
            .and_then(|host| host.find(':'))
            .is_some_and(|end| end > 1),
    }
}

/// Whether the user has an SSH command, also one for some folders only.
fn own_ssh_command() -> bool {
    const KEY: &str = "core.sshCommand";
    if std::env::var_os("GIT_SSH_COMMAND").is_some() || outside_git(&["config", KEY]).is_some() {
        return true;
    }
    let conditional = [
        "config",
        "--includes",
        "--show-origin",
        "-z",
        "--type=path",
        "--get-regexp",
        r"^includeif\..*\.path$",
    ];
    let found = outside_git(&conditional).unwrap_or_default();
    let fields: Vec<_> = found.split('\0').collect();
    fields.as_chunks::<2>().0.iter().any(|entry| {
        let origin = Path::new(entry[0].trim_start_matches("file:"));
        let file = entry[1].split_once('\n').map(|(_, path)| path);
        // A relative path starts at the file that names it.
        let file = file.map(|path| origin.with_file_name("").join(path));
        file.is_some_and(|file| {
            file.to_str().is_some_and(|file| {
                outside_git(&["config", "--includes", "--file", file, KEY]).is_some()
            })
        })
    })
}

/// Make every question fail. Parallel clones cannot share one terminal.
fn refuse_prompts(cmd: &mut Command, ssh: Option<&Path>) {
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("GH_PROMPT_DISABLED", "1")
        // glab renamed the variable; older versions only read the short one.
        .env("GLAB_NO_PROMPT", "1")
        .env("NO_PROMPT", "1")
        // SSH opens /dev/tty itself. A failing askpass also stops a custom
        // SSH command, which may not accept OpenSSH options.
        .env("SSH_ASKPASS", "false")
        .env("SSH_ASKPASS_REQUIRE", "force");
    if let Some(program) = ssh {
        cmd.env("GIT_SSH", program);
    }
}

/// Messages of Git and OpenSSH when a prompt was needed but not allowed.
fn needed_prompt(output: &str) -> bool {
    let output = output.to_lowercase();
    [
        "terminal prompts disabled",
        "unable to read askpass response",
        "host key verification failed",
        // With the list of methods: a file system error has none.
        "permission denied (",
    ]
    .iter()
    .any(|message| output.contains(message))
}

fn captured_clone(cmd: &mut Command, label: &str, ssh: Option<&Path>) -> Result<()> {
    Mark::Info.say(format!("Cloning {}", printable(label)));
    let (success, output) = captured(cmd, label, ssh)?;
    ensure!(
        success || !needed_prompt(&output),
        "Clone failed. It may need a password, passphrase or host key confirmation: \
         run it again with --sequential to answer prompts"
    );
    ensure!(success, "Clone failed");
    Ok(())
}

/// Run a command without letting its output mix with the other workers'.
/// Returns whether it succeeded, and its output.
fn captured(cmd: &mut Command, label: &str, ssh: Option<&Path>) -> Result<(bool, String)> {
    use std::io::{Read, Seek, Write};
    refuse_prompts(cmd, ssh);
    // A file instead of a pipe: an SSH connection kept open in the background
    // would hold the pipe and block the worker after the command is done.
    let mut file = tempfile::tempfile()?;
    let status = cmd
        .stdin(Stdio::null())
        .stdout(file.try_clone()?)
        .stderr(file.try_clone()?)
        .status()?;
    file.rewind()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let output = String::from_utf8_lossy(&bytes).into_owned();
    let block: String = output
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with("Cloning into '"))
        .map(|line| format!("{label}: {line}\n"))
        .collect();
    std::io::stderr().lock().write_all(block.as_bytes())?;
    Ok((status.success(), output))
}

/// Create the missing parents of a destination. Returns the folders this call
/// made, deepest first, and leaves out any that another process made meanwhile.
pub fn create_parents(path: &Path) -> Result<Vec<PathBuf>> {
    let parent = path.parent().unwrap();
    let missing: Vec<_> = parent.ancestors().take_while(|p| !p.exists()).collect();
    let mut created = Vec::new();
    for dir in missing.into_iter().rev() {
        if fs::create_dir(dir).is_ok() {
            created.insert(0, dir.to_owned());
        }
    }
    fs::create_dir_all(parent)?;
    Ok(created)
}

/// Remove folders from `create_parents` that are still empty.
pub fn remove_created(mut created: Vec<PathBuf>) {
    created.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    for dir in created {
        // Windows would also remove a link that took the place of the folder.
        if dir.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            // Fails on a folder with content, which stays.
            let _ = fs::remove_dir(dir);
        }
    }
}

/// Run a clone with progress and prompts on the terminal, and nothing on stdout.
fn terminal_clone(cmd: &mut Command, repo: &Repo, branch: Option<&str>) -> Result<()> {
    let status = cmd.stdout(Stdio::from(std::io::stderr())).status()?;
    let Some(branch) = branch else {
        ensure!(status.success(), "Clone failed");
        return Ok(());
    };
    ensure!(
        status.success(),
        "Cannot clone branch {branch} of {}. Check that the branch exists \
         and that you can access the repository",
        repo.qualified()
    );
    require_branch(repo, branch)
}

/// `git clone --branch` also accepts a tag and detaches HEAD. Remove that fresh clone.
fn require_branch(repo: &Repo, branch: &str) -> Result<()> {
    if checkout_git(&repo.path, &["rev-parse", "--symbolic-full-name", "HEAD"])? == "HEAD" {
        platform::remove_tree(&repo.path)
            .with_context(|| format!("Cannot remove {}", repo.path.display()))?;
        bail!("{branch} is not a branch of {}", repo.qualified());
    }
    Ok(())
}

/// Fetch the submodules of a new checkout, at the commits it records. A failure
/// keeps the checkout, and cloning again would skip it, so the error names the
/// Git command that finishes the job.
fn fetch_submodules(repo: &Repo, io: CloneIo) -> Result<()> {
    const ARGS: [&str; 4] = ["submodule", "update", "--init", "--recursive"];
    let label = repo.qualified();
    let mut cmd = checkout_command(&repo.path)?;
    cmd.args(ARGS);
    let fetched = match io {
        CloneIo::Terminal => cmd
            .stdout(Stdio::from(std::io::stderr()))
            .status()?
            .success(),
        CloneIo::Captured(ssh, _) => captured(&mut cmd, &label, ssh.program())?.0,
    };
    ensure!(
        fetched,
        "Cannot fetch the submodules of {label}. The checkout stays at {}. \
         To retry, run: git -C {} {}",
        repo.path.display(),
        platform::quoted(&repo.path),
        ARGS.join(" ")
    );
    Ok(())
}

pub fn clone_one(
    ctx: &Loaded,
    s: &str,
    a: &ArgMatches,
    mode: CloneMode,
    io: CloneIo,
) -> Result<Checkout> {
    let protocol = ["https", "ssh"].into_iter().find(|p| flag(a, p));
    let branch = strarg(a, "branch");
    let submodules = flag(a, "submodules");
    let size = [("shallow", "--depth=1"), ("partial", "--filter=blob:none")]
        .into_iter()
        .find(|(name, _)| flag(a, name));
    let verify_path =
        matches!(mode, CloneMode::Single | CloneMode::Restore) || crate::output::structured(a);
    let parsed = layout::parse(s)?;
    let r = parsed.resolve(ctx)?;
    let r = if mode == CloneMode::Discovery {
        // Discovery already compared the candidate identities with the scanned layout.
        r
    } else {
        r.with_local_spelling(ctx)?
    };
    let f = &ctx.cfg.forges[&r.forge];
    let mirror = mirror_requested(a, f);
    let ssh_alias = parsed
        .ssh_alias(f)
        .filter(|_| parsed.alias.as_ref() != Some(&r.forge));
    ensure!(
        ssh_alias.is_none() || protocol != Some("https"),
        "--https cannot be used with an SSH alias"
    );
    layout::check_clone_destination(ctx, &r)?;
    if r.path.exists() {
        if mirror || is_mirror(&r.path) {
            return existing_mirror_target(ctx, r, mirror);
        }
        ensure!(
            r.path.join(".git").symlink_metadata().is_ok(),
            "Clone destination is occupied: {}",
            r.path.display()
        );
        if verify_path {
            verify_clone_path(ctx, &r)?;
        }
        let path = printable(&r.path.to_string_lossy());
        Mark::Info.say(format!("Already cloned at {path}"));
        if let Some(branch) = branch {
            Mark::Info.say(format!(
                "The branch was not switched to {}",
                printable(branch)
            ));
        }
        if submodules {
            Mark::Info.say("The submodules were not fetched");
        }
        if let Some((name, _)) = size {
            Mark::Info.say(format!("The existing clone was not made {name}"));
        }
        return Ok(Checkout {
            repo: r,
            created: false,
            mirror: false,
            ssh_alias: None,
        });
    }
    let protocol = protocol
        .or(f.protocol.as_deref())
        .or(ctx.cfg.protocol.as_deref());
    let prefix = ssh_alias.map(|_| alias_prefix(s)).transpose()?;
    let alias_url = prefix
        .as_ref()
        .map(|p| format!("{p}{}", r.remote_path(f, true)));
    let mut c = forge_command(f)?;
    let mut sources = Vec::new();
    let mut announced = None;
    let mut gitlab_path = None;
    let gitea = f.kind == "gitea";
    let target = if let Some(prefix) = &prefix {
        let target;
        (target, sources) = alias_clone_target(&mut c, f, prefix, &r)?;
        target
    } else {
        let protocol = match protocol {
            None if gitea && gitea::prefers_ssh(f)? => Some("ssh"),
            protocol => protocol,
        };
        match protocol {
            Some("https") => format!("https://{}/{}", f.host, r.remote_path(f, false)),
            None if mirror && f.kind == "gitlab" => gitlab_announced_target(ctx, f, &r)?,
            None if f.kind == "gitlab" && r.owner.contains('/') => {
                ensure!(
                    crate::address::is_host(&f.host),
                    "GitLab needs a host with an optional port"
                );
                // From 1.134 a configured host wins over a same-named group.
                // Older versions would take the host prefix for another group.
                match glab_version(f)? {
                    Some(v) if !v.at_least(1, 134, 0) => r.slug(),
                    Some(_) if !glab_reads_as_url(&f.host) => {
                        // Only glab gets the prefix. The SSH check needs the plain slug.
                        let slug = r.slug();
                        gitlab_path = Some(format!("{}/{slug}", f.host));
                        slug
                    }
                    _ => gitlab_announced_target(ctx, f, &r)?,
                }
            }
            None if !f.uses_git() => r.slug(),
            Some("ssh") if gitea => {
                // Given an SSH address, gt asks the server for it again and uses the second
                // answer. So gt gets the web address, and Git the SSH address checked here.
                let addresses = gitea::addresses(ctx, &r)?;
                replace_urls(&mut c, &addresses.ssh, std::slice::from_ref(&addresses.web))?;
                announced.insert(addresses).web.clone()
            }
            Some("ssh") | None => format!("git@{}:{}", f.ssh_host(), r.remote_path(f, true)),
            _ => bail!("Invalid clone protocol"),
        }
    };
    if mirror {
        return clone_mirror(
            ctx,
            r,
            c,
            MirrorOrigin {
                target: &target,
                alias: alias_url.as_deref(),
                sources: &sources,
                announced,
            },
            io,
        );
    }
    let created = create_parents(&r.path)?;
    if !f.uses_git() {
        c.arg("repo");
    }
    c.arg("clone")
        .arg(gitlab_path.as_ref().unwrap_or(&target))
        .arg(&r.path);
    if gitea {
        // With a parent, gt would make the default branch of a fork track the parent.
        c.arg("--no-upstream");
        if matches!(io, CloneIo::Captured(..)) {
            c.arg("--no-input");
        }
    }
    // The forge CLIs hand everything after -- to git clone.
    if !f.uses_git() && (branch.is_some() || size.is_some()) {
        c.arg("--");
    }
    if let Some(branch) = branch {
        // One argument keeps a name with a leading dash from being read as an option.
        c.arg(format!("--branch={branch}"));
    }
    if let Some((_, option)) = size {
        c.arg(option);
    }
    let cloned = match io {
        CloneIo::Terminal => terminal_clone(&mut c, &r, branch),
        CloneIo::Captured(ssh, _) => {
            ssh.warn(|| ssh_alias.is_some() || announced.is_some() || uses_ssh(f, &target));
            captured_clone(&mut c, &r.qualified(), ssh.program())
        }
    };
    if cloned.is_err() {
        match io {
            CloneIo::Terminal => remove_created(created),
            CloneIo::Captured(_, unused) => unused.lock().unwrap().extend(created),
        }
    }
    cloned?;
    layout::invalidate();
    let verify = || -> Result<()> {
        if let Some(url) = alias_url
            && url != target
        {
            verify_alias_clone(ctx, &r, &sources)?;
            checkout_git(&r.path, &["remote", "set-url", "origin", &url])?;
        } else if let Some(addresses) = announced {
            ensure!(
                stored_origin(&r)?.strip_suffix(b"\n") == Some(addresses.web.as_bytes()),
                "{} changed the address of {} during the clone",
                f.host,
                r.qualified()
            );
            checkout_git(&r.path, &["remote", "set-url", "origin", &addresses.ssh])?;
        } else if gitea {
            // The server chose the address that gt cloned from.
            let origin = String::from_utf8(stored_origin(&r)?)?;
            let address = Address::parse(origin.trim_end_matches('\n'));
            ensure!(
                address.is_some_and(|address| belongs_to(ctx, &r, &address)),
                mismatch(&r)
            );
        }
        if verify_path || submodules || gitea {
            verify_clone_path(ctx, &r)?;
        }
        Ok(())
    };
    verify().map_err(|reason| refused_clone(ctx, &r, reason))?;
    Mark::Success.say(format!("Cloned {}", printable(&r.qualified())));
    if submodules {
        fetch_submodules(&r, io)?;
    }
    Ok(Checkout {
        repo: r,
        created: true,
        mirror: false,
        ssh_alias: ssh_alias.map(str::to_owned),
    })
}

fn existing_mirror_target(ctx: &Loaded, repo: Repo, requested: bool) -> Result<Checkout> {
    let (mut git, mirror) = repository_command(&repo.path)
        .with_context(|| format!("Clone destination is occupied: {}", repo.path.display()))?;
    if mirror {
        verify_mirror_origin(ctx, &repo, &mut git)?;
    } else {
        verify_clone_path(ctx, &repo)?;
    }
    let path = printable(&repo.path.to_string_lossy());
    Mark::Info.say(format!("Already cloned at {path}"));
    if mirror != requested {
        let kind = if mirror { "mirror" } else { "working checkout" };
        Mark::Info.say(format!("The existing clone is a {kind}"));
    }
    Ok(Checkout {
        repo,
        created: false,
        mirror,
        ssh_alias: None,
    })
}

fn mirror_origin(git: &mut Command, path: &Path) -> Result<String> {
    let raw = git_stdout(
        git,
        path,
        &["config", "--local", "-z", "--get-all", "remote.origin.url"],
    )?;
    let origin = std::str::from_utf8(raw.strip_suffix(b"\0").unwrap_or(&raw))?;
    ensure!(
        !origin.chars().any(char::is_control),
        "Expected a single mirror origin URL"
    );
    Ok(origin.into())
}

fn verify_mirror_origin(ctx: &Loaded, repo: &Repo, git: &mut Command) -> Result<()> {
    let origin = mirror_origin(git, &repo.path)?;
    let credentials = url::Url::parse(&origin).is_ok_and(|url| {
        url.password().is_some()
            || matches!(url.scheme(), "https" | "http") && !url.username().is_empty()
    });
    ensure!(
        !credentials
            && layout::resolve_remote(ctx, &origin, Some(&repo.forge))
                .is_ok_and(|remote| remote.identity(ctx) == repo.identity(ctx)),
        mismatch(repo)
    );
    Ok(())
}

struct MirrorOrigin<'a> {
    target: &'a str,
    alias: Option<&'a str>,
    sources: &'a [String],
    announced: Option<gitea::Addresses>,
}

fn clone_mirror(
    ctx: &Loaded,
    repo: Repo,
    mut cmd: Command,
    origin: MirrorOrigin<'_>,
    io: CloneIo,
) -> Result<Checkout> {
    let forge = &ctx.cfg.forges[&repo.forge];
    let MirrorOrigin {
        target,
        alias,
        sources,
        announced,
    } = origin;
    if alias.is_none() {
        github_mirror_credentials(&mut cmd, forge)?;
    }
    let created = create_parents(&repo.path)?;
    let mut attempt = || {
        let stage = tempfile::Builder::new()
            .prefix(".forgemap-mirror-")
            .tempdir_in(repo.path.parent().unwrap())?
            .keep();
        let bare = stage.join("repository");
        let mut clone = || -> Result<bool> {
            if !forge.uses_git() {
                cmd.arg("repo");
            }
            cmd.arg("clone").arg(target).arg(&bare);
            if matches!(forge.kind.as_str(), "github" | "gitea") {
                cmd.arg("--no-upstream");
            }
            if forge.kind == "gitea" && matches!(io, CloneIo::Captured(..)) {
                cmd.arg("--no-input");
            }
            if !forge.uses_git() {
                cmd.arg("--");
            }
            cmd.args(["--mirror", "--origin=origin"]);
            match io {
                CloneIo::Terminal => terminal_clone(&mut cmd, &repo, None)?,
                CloneIo::Captured(ssh, _) => {
                    ssh.warn(|| alias.is_some() || announced.is_some() || uses_ssh(forge, target));
                    captured_clone(&mut cmd, &repo.qualified(), ssh.program())?;
                }
            }
            ensure!(
                bare.symlink_metadata()?.is_dir(),
                "Expected a mirror directory"
            );
            let git_dir = platform::canonicalize(&bare)?;
            let check = mirror_check_dir(&git_dir)?;
            verify_mirror(check.path(), &git_dir)?;
            let origin = mirror_origin(&mut local_git(check.path()), &repo.path)?;
            let url = if let Some(alias) = alias.filter(|url| *url != target) {
                ensure!(
                    alias_origin_matches(forge, &repo, &origin, sources),
                    mismatch(&repo)
                );
                Some(alias)
            } else if let Some(addresses) = &announced {
                ensure!(origin == addresses.web, mismatch(&repo));
                Some(addresses.ssh.as_str())
            } else {
                None
            };
            if let Some(url) = url {
                git_output(
                    &mut local_git(check.path()),
                    &repo.path,
                    &["remote", "set-url", "origin", url],
                )?;
            }
            verify_mirror_origin(ctx, &repo, &mut local_git(check.path()))?;
            layout::check_clone_destination(ctx, &repo)?;
            match fs::create_dir(&repo.path) {
                Ok(()) => (),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Ok(false);
                }
                Err(error) => return Err(error).context("Cannot create mirror destination"),
            }
            if let Err(error) = platform::rename_new(&bare, &repo.path.join(".git")) {
                if let Err(cleanup) = fs::remove_dir(&repo.path) {
                    Mark::Warning.say(format!(
                        "Cannot clean up {}: {cleanup}",
                        repo.path.display()
                    ));
                }
                return Err(error).context("Cannot publish mirror");
            }
            layout::invalidate();
            Ok(true)
        };
        let result = clone();
        if let Err(error) = platform::remove_tree(&stage) {
            Mark::Warning.say(format!("Cannot clean up {}: {error}", stage.display()));
        }
        result
    };
    let published = attempt();
    if !matches!(published, Ok(true)) {
        match io {
            CloneIo::Terminal => remove_created(created),
            CloneIo::Captured(_, unused) => unused.lock().unwrap().extend(created),
        }
    }
    if !published? {
        return existing_mirror_target(ctx, repo, true);
    }
    Mark::Success.say(format!("Cloned mirror {}", printable(&repo.qualified())));
    Ok(Checkout {
        repo,
        created: true,
        mirror: true,
        ssh_alias: None,
    })
}

/// Group the clones that may run at the same time. Equal and nested destinations
/// share a group and keep their input order, because the outcome of one decides
/// the other. Casing is ignored, as some forges and filesystems do.
fn clone_groups(targets: &[Option<Repo>]) -> Vec<Vec<usize>> {
    let mut groups = Vec::new();
    let mut paths = Vec::new();
    for (i, target) in targets.iter().enumerate() {
        match target {
            Some(repo) => {
                paths.push((PathBuf::from(repo.path.to_string_lossy().to_lowercase()), i))
            }
            None => groups.push(vec![i]),
        }
    }
    // Paths order by component, so everything below a destination follows it directly.
    paths.sort();
    let mut top: Option<PathBuf> = None;
    for (path, i) in paths {
        if top.as_ref().is_some_and(|top| path.starts_with(top)) {
            groups.last_mut().unwrap().push(i);
        } else {
            groups.push(vec![i]);
            top = Some(path);
        }
    }
    for group in &mut groups {
        group.sort_unstable();
    }
    groups.sort_unstable();
    groups
}

pub fn clone_repos(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    ensure!(
        strarg(a, "branch").is_none() || a.get_many::<String>("slug").is_some_and(|s| s.len() == 1),
        "--branch works with exactly one repository. Pass a single slug"
    );
    let workers = worker_limit(a)?;
    let (slugs, mode, incomplete) = match a.get_many::<String>("slug") {
        Some(slugs) => {
            let mode = if slugs.len() == 1 {
                CloneMode::Single
            } else {
                CloneMode::Batch
            };
            (slugs.cloned().collect::<Vec<_>>(), mode, false)
        }
        None => {
            let (slugs, incomplete) = crate::discovery::select(ctx, a)?;
            if flag(a, "list") {
                if crate::output::structured(a) {
                    crate::output::report(a, json!(slugs))?;
                } else {
                    for slug in slugs {
                        println!("{slug}");
                    }
                }
                ensure!(!incomplete, "Repository discovery was incomplete");
                return Ok(());
            }
            (slugs, CloneMode::Discovery, incomplete)
        }
    };
    clone_batch(ctx, a, &slugs, mode, workers)?;
    ensure!(!incomplete, "Repository discovery was incomplete");
    Ok(())
}

/// Clone every slug, continue after a failure and report the results in input order.
pub fn clone_batch(
    ctx: &Loaded,
    a: &ArgMatches,
    slugs: &[String],
    mode: CloneMode,
    workers: usize,
) -> Result<()> {
    let targets: Vec<_> = slugs
        .iter()
        .map(|s| layout::parse(s).and_then(|slug| slug.resolve(ctx)).ok())
        .collect();
    if targets
        .iter()
        .flatten()
        .any(|repo| mirror_requested(a, &ctx.cfg.forges[&repo.forge]))
    {
        for option in ["submodules", "shallow", "partial"] {
            ensure!(!flag(a, option), "--{option} cannot be used with a mirror");
        }
        ensure!(
            strarg(a, "branch").is_none(),
            "--branch cannot be used with a mirror"
        );
    }
    let hooks = targets
        .iter()
        .flatten()
        .any(|repo| !mirror_requested(a, &ctx.cfg.forges[&repo.forge]))
        .then(|| Hooks::load(ctx, a))
        .transpose()?;
    let mut failed = 0;
    let mut results = Vec::new();
    let ssh;
    let unused = std::sync::Mutex::default();
    let failed_hooks = std::sync::Mutex::new(HashSet::new());
    let io = if slugs.len() == 1 || flag(a, "sequential") {
        CloneIo::Terminal
    } else {
        ssh = BatchSsh::new();
        CloneIo::Captured(&ssh, &unused)
    };
    let groups = if flag(a, "sequential") {
        (0..slugs.len()).map(|i| vec![i]).collect()
    } else {
        clone_groups(&targets)
    };
    let mut clones: Vec<_> = pool(&groups, workers, |group| {
        group
            .iter()
            .map(|&i| {
                let result = clone_one(ctx, &slugs[i], a, mode, io).and_then(|checkout| {
                    if let Some(hooks) = &hooks {
                        hooks.run(ctx, &checkout).inspect_err(|_| {
                            let path = crate::config::physical(&checkout.repo.path);
                            failed_hooks.lock().unwrap().insert(path);
                        })?;
                    }
                    Ok(checkout)
                });
                if let Err(e) = &result {
                    // Name the resolved repository: the input may carry credentials.
                    match &targets[i] {
                        _ if mode == CloneMode::Single => Mark::Error.say(e),
                        Some(repo) => {
                            let name = printable(&repo.qualified());
                            Mark::Error.say(format!("{name}: {e}"));
                        }
                        None => Mark::Error.say(format!("Repository argument {}: {e}", i + 1)),
                    }
                }
                (i, result)
            })
            .collect::<Vec<_>>()
    })
    .into_iter()
    .flatten()
    .collect();
    remove_created(unused.into_inner().unwrap());
    clones.sort_by_key(|(i, _)| *i);
    // A later argument can find the checkout left by a failed hook and skip hooks.
    let failed_hooks = failed_hooks.into_inner().unwrap();
    crate::t3::register(
        ctx,
        clones.iter().filter_map(|(_, result)| {
            let checkout = result.as_ref().ok()?;
            let path = checkout.repo.path.as_path();
            if !failed_hooks.is_empty() && failed_hooks.contains(&crate::config::physical(path)) {
                return None;
            }
            (!checkout.mirror && (checkout.created || mode != CloneMode::Restore)).then_some(path)
        }),
    );
    for (index, result) in clones {
        match result.map(|checkout| checkout.repo) {
            Ok(repo) if crate::output::structured(a) => {
                results.push(json!({"slug":repo.qualified(),"path":repo.path.to_str()}))
            }
            Ok(repo) if mode == CloneMode::Single => layout::write_path(&repo.path)?,
            Ok(_) => (),
            Err(e) => {
                results.push(json!({"index":index,"error":e.to_string()}));
                failed += 1
            }
        }
    }
    crate::output::result(a, json!(results))?;
    ensure!(failed == 0, "{failed} clone(s) failed");
    Ok(())
}
fn dirty(path: &Path) -> Result<bool> {
    // Rename detection can need file contents that a partial clone does not have.
    Ok(!checkout_git(
        path,
        &[
            "status",
            "--porcelain",
            "--no-renames",
            "--untracked-files=normal",
        ],
    )?
    .is_empty())
}

/// Commits ahead of and behind the upstream, or None when that is unknown.
fn divergence(path: &Path) -> Option<(u64, u64)> {
    let count = |options: &[&str]| {
        let args = [
            &["rev-list", "--left-right", "--count"],
            options,
            &["@{u}...HEAD"],
        ]
        .concat();
        let counts = checkout_git(path, &args).ok()?;
        let (behind, ahead) = counts.split_once('\t')?;
        Some((ahead.parse().ok()?, behind.parse().ok()?))
    };
    let counts = count(&[])?;
    if counts != (0, 0)
        && checkout_git(path, &["rev-parse", "--is-shallow-repository"]).ok()? != "false"
    {
        // The missing history can hold commits that belong to either side or to
        // both. The counts are exact only if every counted commit builds on each
        // commit where the local history starts.
        let starts = checkout_git(path, &["rev-list", "--max-parents=0", "@{u}", "HEAD"]).ok()?;
        for start in starts.lines() {
            if count(&[&format!("--ancestry-path={start}")])? != counts {
                return None;
            }
        }
    }
    Some(counts)
}

pub fn status(r: &Repo) -> Result<Value> {
    let p = &r.path;
    let (mut git, mirror) = repository_command(p)?;
    let last = git_output(&mut git, p, &["log", "-1", "--format=%h|%cr"])
        .ok()
        .and_then(|v| {
            v.split_once('|')
                .map(|(sha, date)| json!({"sha":sha,"relativeDate":date}))
        });
    if mirror {
        return Ok(json!({
            "mirror": true, "branch": null, "detached": null, "dirty": null,
            "ahead": null, "behind": null, "stashes": null, "lastCommit": last,
        }));
    }
    let branch = checkout_git(p, &["branch", "--show-current"])?;
    let dirty = dirty(p)?;
    let stashes = checkout_git(p, &["stash", "list", "--format=%gd"])?
        .lines()
        .count();
    let (ahead, behind) = divergence(p).unzip();
    Ok(
        json!({"branch":if branch.is_empty(){"HEAD"}else{&branch},"detached":branch.is_empty()||branch=="HEAD","dirty":dirty,"ahead":ahead,"behind":behind,"stashes":stashes,"lastCommit":last}),
    )
}
pub fn rows(ctx: &Loaded, a: &ArgMatches) -> Result<Vec<Repo>> {
    crate::tags::select(layout::cached(ctx, a)?, a, strarg(a, "query"))
}
/// The status of a checkout in one line.
pub fn summary(name: Style, path: &Path, state: &Result<Value>) -> String {
    let mut line = vec![out(name, folder(path))];
    let s = match state {
        Ok(state) => state,
        Err(error) => {
            line.push(out(color::BAD, error));
            return line.join("  ");
        }
    };
    if s["mirror"] == true {
        line.push(out(color::PLAIN, "mirror"));
    } else {
        checkout_summary(&mut line, s);
    }
    if let Some(sha) = s["lastCommit"]["sha"].as_str() {
        let date = s["lastCommit"]["relativeDate"].as_str().unwrap();
        line.push(out(color::DIM, format!("{sha} {date}")));
    }
    line.join("  ")
}

fn checkout_summary(line: &mut Vec<String>, s: &Value) {
    let arrows = [("↑", "ahead"), ("↓", "behind")]
        .into_iter()
        .filter_map(|(arrow, k)| match s[k].as_u64() {
            Some(0) => None,
            Some(v) => Some(out(color::DIVERGED, format!("{arrow}{v}"))),
            None => Some(out(color::DIM, format!("{arrow}?"))),
        })
        .collect::<Vec<_>>()
        .join(" ");
    if !arrows.is_empty() {
        line.push(arrows)
    }
    line.push(if s["dirty"] == true {
        out(color::WARN, "●")
    } else {
        out(color::GOOD, "✓")
    });
    if s["stashes"] != 0 {
        line.push(out(color::WARN, format!("⚑{}", s["stashes"])));
    }
    line.push(out(color::PLAIN, s["branch"].as_str().unwrap()));
}

pub fn statuses(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let format = crate::output::format().unwrap_or("pretty");
    ensure!(
        matches!(format, "pretty" | "json" | "yaml"),
        "Invalid status format"
    );
    let repos = layout::cached(ctx, a)?;
    let projects = Projects::read(&repos);
    let (mut repos, covered) = projects.select(repos, a, strarg(a, "query"))?;
    let mut states = parallel(&repos, 16, status);
    // A project that Git cannot use does not stand for its worktrees.
    let failed = |worktree: &Repo| {
        let main = projects.project(worktree);
        let is_main =
            |repo: &Repo| main.is_some_and(|m| m.forge == repo.forge && m.path == repo.path);
        let mut rows = repos.iter().zip(&states);
        rows.any(|(repo, state)| state.is_err() && is_main(repo))
    };
    let uncovered: Vec<_> = covered.into_iter().filter(failed).collect();
    states.extend(parallel(&uncovered, 16, status));
    repos.extend(uncovered);
    let has_dirty = states.iter().flatten().any(|s| s["dirty"] == true);
    let inspection_failed = states.iter().any(Result::is_err);
    if format != "pretty" {
        let row = |(r, s): (&Repo, Result<Value>)| {
            let mut row = r.report(&r.path);
            row["error"] = json!(s.as_ref().err().map(ToString::to_string));
            row["status"] = json!(s.ok());
            row
        };
        let rows: Vec<_> = repos.iter().zip(states).map(row).collect();
        crate::output::report(a, json!(rows))?;
    } else if repos.is_empty() {
        Mark::Info.say("No repos to report on.");
    } else {
        let row = |(r, s): (&Repo, &Result<Value>)| {
            let origin = projects.origin(r);
            let name = match origin {
                Some(_) => color::WORKTREE,
                None => color::NAME,
            };
            let mut line = summary(name, &r.path, s);
            if let Some(note) = origin.or_else(|| projects.hidden(r, &repos)) {
                line += &format!("  {}", out(color::WORKTREE, note));
            }
            tree::Row::new(r, line)
        };
        tree::print(&repos.iter().zip(&states).map(row).collect::<Vec<_>>());
    }
    ensure!(
        !inspection_failed,
        "Unable to inspect all selected repositories"
    );
    ensure!(!flag(a, "strict") || !has_dirty, "Dirty repositories found");
    Ok(())
}
#[derive(Serialize)]
struct RefChange {
    #[serde(rename = "ref")]
    name: String,
    old: Option<String>,
    new: Option<String>,
}

fn snapshot_refs(path: &Path) -> Result<BTreeMap<String, String>> {
    let output = network(
        local_git(path)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args([
                "for-each-ref",
                "--format=%(refname)%00%(objectname)%00%(symref)",
                "refs/",
            ]),
    )?;
    // Git can exit successfully after warning that it skipped a broken ref.
    ensure!(
        output.status.success() && output.stderr.is_empty(),
        "Git could not enumerate all refs"
    );
    let mut refs = BTreeMap::new();
    for line in std::str::from_utf8(&output.stdout)?.lines() {
        let (name, value) = line.split_once('\0').context("Missing Git ref name")?;
        let (oid, symbolic) = value.split_once('\0').context("Missing Git object ID")?;
        if symbolic.is_empty() {
            refs.insert(name.to_owned(), oid.to_owned());
        }
    }
    Ok(refs)
}

fn ref_changes(
    before: BTreeMap<String, String>,
    mut after: BTreeMap<String, String>,
) -> Vec<RefChange> {
    let mut changes = Vec::new();
    for (name, old) in before {
        let new = after.remove(&name);
        if new.as_ref() != Some(&old) {
            changes.push(RefChange {
                name,
                old: Some(old),
                new,
            });
        }
    }
    changes.extend(after.into_iter().map(|(name, new)| RefChange {
        name,
        old: None,
        new: Some(new),
    }));
    changes.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    changes
}

#[derive(Default)]
struct Synced {
    mirror: bool,
    reason: Option<&'static str>,
    refs: Vec<RefChange>,
}

struct SyncTarget {
    path: PathBuf,
    mirror: bool,
}

impl SyncTarget {
    fn open(path: &Path, group_by_store: bool) -> Result<(PathBuf, Self)> {
        let (mut git, mirror) = repository_command(path)?;
        let store = if group_by_store {
            let common = git_stdout(
                &mut git,
                path,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?;
            let common = platform::canonicalize(&path_line(&common)).with_context(|| {
                format!(
                    "Cannot resolve the Git common directory for {}",
                    path.display()
                )
            })?;
            platform::folded(&common)
        } else {
            path.to_owned()
        };
        let checkout = git
            .get_current_dir()
            .context("Missing checkout path")?
            .to_path_buf();
        Ok((
            store,
            Self {
                path: checkout,
                mirror,
            },
        ))
    }
}

/// Why a fetch could write more than remote-tracking branches, tags and other refs of no branch.
fn changes_branches(path: &Path) -> Result<Option<&'static str>> {
    // Remotes from before Git kept them in its config. Most of them name a local branch.
    let common = crate::worktrees::git_common(path)?;
    for folder in ["remotes", "branches"] {
        match fs::read_dir(common.join(folder)) {
            Ok(mut entries) => {
                if entries.next().is_some() {
                    return Ok(Some(
                        "old files in .git/remotes or .git/branches can let a fetch change local \
                         branches",
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("Cannot read .git/{folder}")),
        }
    }
    // --list succeeds without a match, so an error is always a broken config.
    let config = checkout_bytes(path, &["config", "--list", "-z"])?;
    let safe = config.split(|byte| *byte == 0).all(|entry| {
        let entry = String::from_utf8_lossy(entry);
        let Some((key, refspec)) = entry.split_once('\n') else {
            return true;
        };
        if !key.starts_with("remote.") || !key.ends_with(".fetch") {
            return true;
        }
        let Some((_, to)) = refspec.split_once(':').filter(|(_, to)| !to.is_empty()) else {
            return true;
        };
        // Git completes a short name to a branch. Some systems ignore the case.
        let to = to.to_lowercase();
        let kind = to.strip_prefix("refs/").and_then(|to| to.split_once('/'));
        kind.is_some_and(|(kind, _)| {
            !kind.contains('*')
                && !["heads", "stash", "bisect", "rewritten", "worktree"].contains(&kind)
        })
    });
    Ok((!safe).then_some("its Git settings let a fetch change local branches"))
}

fn sync_repo(
    target: &SyncTarget,
    forge: &Forge,
    slug: &str,
    a: &ArgMatches,
    synced: &mut Synced,
) -> Result<()> {
    let path = &target.path;
    let mirror = target.mirror;
    let pull = flag(a, "pull");
    let skip_mirrors = flag(a, "skip-mirrors");
    if mirror && (pull || skip_mirrors) {
        synced.reason = Some("mirror");
        return Ok(());
    }
    if pull {
        // Read last, so that it is as close to the pull as possible.
        let dirty = dirty(path)?;
        if crate::tags::frozen(path)? {
            synced.reason = Some("frozen");
            return Ok(());
        }
        if dirty {
            synced.reason = Some("dirty");
            return Ok(());
        }
    }

    let prune = if flag(a, "no-prune") {
        "--no-prune"
    } else {
        "--prune"
    };
    let mut args = if pull {
        vec!["pull", "--ff-only"]
    } else if mirror {
        vec![
            "fetch",
            prune,
            "--no-recurse-submodules",
            "--refmap=",
            "--",
            "origin",
            MIRROR_REFS,
        ]
    } else {
        vec!["fetch", "--all", prune]
    };
    if skip_mirrors {
        if let Some(reason) = changes_branches(path)? {
            synced.reason = Some(reason);
            return Ok(());
        }
        // A submodule has settings of its own.
        args.push("--no-recurse-submodules");
    }
    if flag(a, "dry-run") {
        return Ok(());
    }
    let mut git = local_git(path);
    if mirror {
        github_mirror_credentials(&mut git, forge)?;
    }
    let before = snapshot_refs(path)
        .with_context(|| format!("Cannot inspect refs before syncing {slug}"))?;
    let result = network(
        git.env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_SSH_COMMAND", BATCH_SSH)
            // The hint below is recognized by the untranslated text.
            .env("LANGUAGE", "en")
            .args(&args),
    );
    let after = snapshot_refs(path)
        .with_context(|| format!("Cannot determine ref changes after syncing {slug}"))?;
    synced.refs = ref_changes(before, after);
    if !result.as_ref().is_ok_and(|out| out.status.success()) {
        // Git's own text can contain an address with a password, so only this case is named.
        // The remote can write the same words, so the advice is a command that deletes nothing.
        let blocked = result.is_ok_and(|out| {
            let text = String::from_utf8_lossy(&out.stderr);
            let mut lines = text.lines().filter(|line| !line.starts_with("remote:"));
            flag(a, "no-prune") && lines.any(|line| line.contains("git remote prune"))
        });
        ensure!(
            !blocked,
            "Failed to sync {slug}: the remote may have replaced a branch such as x by x/y. \
             `git remote prune --dry-run <remote>` lists the old remote-tracking branches"
        );
        bail!("Failed to sync {slug}");
    }
    Ok(())
}

pub fn sync(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let repos = rows(ctx, a)?;
    let dry_run = flag(a, "dry-run");
    let changed = flag(a, "changed");
    let structured = crate::output::structured(a);
    let default = ctx
        .cfg
        .sync
        .as_ref()
        .and_then(|sync| sync.concurrency)
        .map_or(4, |n| n.get());
    let workers = worker_limit_with_default(a, default)?;
    let mut slug_counts = HashMap::new();
    for repo in &repos {
        *slug_counts
            .entry((&repo.owner, &repo.name))
            .or_insert(0usize) += 1;
    }
    let slugs: Vec<_> = repos
        .iter()
        .map(|r| {
            if slug_counts[&(&r.owner, &r.name)] > 1 {
                r.qualified()
            } else {
                r.slug()
            }
        })
        .collect();
    let mut stores = IndexMap::<_, Vec<_>>::new();
    let mut results = Vec::with_capacity(repos.len());
    let group_by_store = workers > 1 && !dry_run;
    let targets = pool(&repos, workers, |r| {
        SyncTarget::open(&r.path, group_by_store)
    });
    for (i, target) in targets.into_iter().enumerate() {
        match target {
            Ok((store, target)) => stores.entry(store).or_default().push((i, target)),
            Err(error) => results.push((i, Synced::default(), Err(error))),
        }
    }
    // Keep both snapshots and the operation together for linked worktrees.
    let groups: Vec<_> = stores.into_values().collect();
    results.extend(
        pool(&groups, workers, |group| {
            group
                .iter()
                .map(|(i, target)| {
                    let r = &repos[*i];
                    let mut synced = Synced {
                        mirror: target.mirror,
                        ..Synced::default()
                    };
                    let result = sync_repo(
                        target,
                        &ctx.cfg.forges[&r.forge],
                        &slugs[*i],
                        a,
                        &mut synced,
                    );
                    (*i, synced, result)
                })
                .collect::<Vec<_>>()
        })
        .into_iter()
        .flatten(),
    );
    if !dry_run {
        crate::t3::register(ctx, repos.iter().map(|repo| repo.path.as_path()));
    }
    results.sort_unstable_by_key(|(i, _, _)| *i);
    let mut report = vec![];
    let mut failed = false;
    for (i, synced, result) in results {
        let r = &repos[i];
        let slug = &slugs[i];
        let error = result.err().map(|error| error.to_string());
        if let Some(error) = &error {
            failed = true;
            Mark::Error.say(printable(error));
        }
        let updated = !synced.refs.is_empty();
        let action = if synced.reason.is_some() {
            "skip"
        } else if flag(a, "pull") {
            "pull"
        } else {
            "fetch"
        };
        if structured && (!changed || updated || error.is_some()) {
            let status = (!dry_run).then(|| {
                if error.is_some() {
                    "failed"
                } else if updated {
                    "updated"
                } else {
                    "unchanged"
                }
            });
            report.push(json!({
                "slug": slug, "forge": r.forge, "path": r.path.to_str(),
                "kind": if synced.mirror { "mirror" } else { "checkout" },
                "action": action, "reason": synced.reason, "dryRun": dry_run,
                "status": status, "refs": synced.refs, "error": error,
            }));
        } else if !structured && error.is_none() {
            let name = printable(slug);
            if dry_run {
                match synced.reason {
                    Some(reason) => println!("Would skip {name} ({reason})"),
                    None => println!("Would {action} {name}"),
                }
            } else if changed && updated {
                let added = synced.refs.iter().filter(|r| r.old.is_none()).count();
                let deleted = synced.refs.iter().filter(|r| r.new.is_none()).count();
                let modified = synced.refs.len() - added - deleted;
                println!("{name} — {added} added, {modified} modified, {deleted} deleted");
            } else if !changed && let Some(reason) = synced.reason {
                Mark::Warning.say(format!("{name} — skipped ({reason})"));
            }
        }
    }
    crate::output::result(a, json!(report))?;
    ensure!(!failed, "Sync failed");
    Ok(())
}
pub fn success(r: std::io::Result<Output>) -> bool {
    r.is_ok_and(|o| o.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_read_outside_of_every_repository() {
        assert!(outside_git(&["rev-parse", "--git-dir"]).is_none());
        let url = "https://git.example/team/api";
        let found = outside_git(&["-c", "a.b=c", "ls-remote", "--get-url", "--", url]);
        assert_eq!(found.unwrap().trim(), url);
        let conditional = "includeIf.gitdir:/none/.path=/none/config";
        let found = outside_git(&["-c", conditional, "ls-remote", "--get-url", "--", url]);
        assert_eq!(found.unwrap().trim(), url);
        assert_eq!(
            outside_git(&["-c", "a.b=c", "config", "a.b"])
                .unwrap()
                .trim(),
            "c"
        );
    }

    #[test]
    fn a_timeout_also_ends_the_programs_that_a_command_started() {
        let dir = tempfile::tempdir().unwrap();
        let script = if cfg!(windows) {
            "cmd /c \"echo.> started & ping -n 4 127.0.0.1 > nul & echo.> finished\""
        } else {
            "exec 3> alive; (touch started; sleep 10; touch finished) & wait"
        };
        // Everything that the command starts keeps this pipe open for writing. The system
        // closes it with the last of them, even if nobody collects their exit status.
        #[cfg(unix)]
        let mut alive = {
            use std::os::unix::fs::OpenOptionsExt;
            let pipe = dir.path().join("alive");
            let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
            assert!(made.success());
            let mut options = fs::OpenOptions::new();
            options.read(true).custom_flags(libc::O_NONBLOCK);
            options.open(pipe).unwrap()
        };
        let mut command = if cfg!(windows) {
            let script_file = dir.path().join("run.cmd");
            fs::write(&script_file, script).unwrap();
            Command::new(script_file)
        } else {
            let mut shell = Command::new("sh");
            shell.args(["-c", script]);
            shell
        };
        let limit = std::time::Duration::from_millis(1500);
        #[cfg(unix)]
        let start = std::time::Instant::now();
        let error = output_within(command.current_dir(dir.path()), limit).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(dir.path().join("started").exists());
        #[cfg(windows)]
        std::thread::sleep(std::time::Duration::from_secs(4));
        #[cfg(unix)]
        {
            use std::{
                io::{ErrorKind, Read},
                time::Duration,
            };
            // On their own, the programs would keep the pipe open for ten seconds.
            let bound = Duration::from_secs(8);
            while let Err(error) = alive.read(&mut [0])
                && start.elapsed() < bound
            {
                assert_eq!(error.kind(), ErrorKind::WouldBlock);
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(start.elapsed() < bound, "the programs were not ended");
        }
        assert!(!dir.path().join("finished").exists());
    }
}
