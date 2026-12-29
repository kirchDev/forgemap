use crate::{
    color::Mark,
    config::{Loaded, T3Code},
    delete::{Identity, directory_identity, git_dir},
    git,
    output::printable,
    platform, update_files,
};
use anyhow::{Context, Result, ensure};
use same_file::Handle;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    process::Output,
    time::{Duration, SystemTime},
};

const LIMIT: Duration = Duration::from_secs(5);

fn run(args: &[&str]) -> Result<Output> {
    Ok(git::output_within(git::tool("t3").args(args), LIMIT)?)
}

fn environment() -> Result<String> {
    ensure!(git::installed("t3"), "t3 is not installed");
    Ok(descriptor(run(&["mcp", "url", "--json"])?)?.0)
}

fn descriptor(output: Output) -> Result<(String, url::Url)> {
    ensure!(output.status.success(), "T3 Code is not running");
    #[derive(Deserialize)]
    struct Server {
        url: String,
    }
    let server: Server = serde_json::from_slice(&output.stdout)?;
    let mut url = url::Url::parse(&server.url)?;
    // Connect can advertise a public tunnel. Never follow it or a redirect.
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && matches!(url.scheme(), "http" | "https"),
        "unexpected server URL"
    );
    match url.host() {
        Some(url::Host::Ipv4(ip)) if ip.is_loopback() => (),
        Some(url::Host::Ipv6(ip)) if ip.is_loopback() => (),
        Some(url::Host::Domain("localhost")) => url.set_host(Some("127.0.0.1"))?,
        _ => anyhow::bail!("expected a local server"),
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(LIMIT))
        .build()
        .into();
    let endpoint = url.join("/.well-known/t3/environment")?;
    let mut response = agent.get(endpoint.as_str()).call()?;
    ensure!(response.status() == 200, "unexpected response");
    let bytes = response
        .body_mut()
        .with_config()
        .limit(65536)
        .read_to_vec()?;
    #[derive(Deserialize)]
    struct Descriptor {
        #[serde(rename = "environmentId")]
        id: String,
    }
    let descriptor: Descriptor = serde_json::from_slice(&bytes)?;
    ensure!(!descriptor.id.trim().is_empty(), "missing environment ID");
    Ok((descriptor.id, endpoint))
}

pub fn register<'a>(ctx: &Loaded, paths: impl Iterator<Item = &'a Path>) {
    let mode = ctx.cfg.integrations.unwrap_or_default().t3code;
    let mut paths = paths.peekable();
    if mode == T3Code::Enabled(false) || paths.peek().is_none() {
        return;
    }
    let Ok(environment) = environment() else {
        if mode == T3Code::Enabled(true) {
            Mark::Warning
                .say("T3 Code is unavailable. Start the local server and run sync to retry.");
        }
        return;
    };
    for path in paths {
        if let Err(e) = register_one(path, &environment) {
            Mark::Warning.say(printable(&format!(
                "T3 Code: {}: {e}. Run sync to retry.",
                path.display()
            )));
        }
    }
}

fn covered(target: &str) -> Result<bool> {
    let output = run(&["thread", "list", "--json", "--project", target])?;
    if output.status.success() {
        return Ok(true);
    }
    let error = String::from_utf8_lossy(&output.stderr);
    let missing = "No T3 Code project matches";
    let message = error.trim();
    ensure!(
        output.status.code() == Some(1)
            && (message == missing || message.starts_with(&format!("{missing} '{target}'.")))
            && !message.contains(['\n', '\r']),
        "cannot determine project coverage"
    );
    Ok(false)
}

fn add(path: &str) -> Result<Option<String>> {
    let output = run(&["project", "add", path])?;
    if output.status.code() == Some(1)
        && String::from_utf8_lossy(&output.stderr).contains("An active project already exists")
    {
        return Ok(None);
    }
    let text = std::str::from_utf8(&output.stdout)?.trim();
    let id = text
        .strip_prefix("Added project ")
        .and_then(|line| {
            let Some((id, detail)) = line.split_once(" (") else {
                return Some(line);
            };
            let (_, suffix) = detail.rsplit_once(&format!(") at {path}."))?;
            (suffix.is_empty() || suffix.starts_with(" It also covers ")).then_some(id)
        })
        .filter(|id| valid_id(id));
    ensure!(
        output.status.success() && !text.contains(['\n', '\r']) && id.is_some(),
        "cannot confirm project creation"
    );
    Ok(id.map(str::to_owned))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Receipt {
    environment: String,
    project: String,
    created: SystemTime,
    path: PathBuf,
    identity: Identity,
    // Move follows the checkout for reporting, but cannot move the T3 project.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    moved: bool,
}

impl Receipt {
    fn matches(&self, path: &Path, identity: Identity) -> bool {
        self.path == path || self.identity == identity
    }
}

struct Selection {
    row: Receipt,
    others: BTreeSet<String>,
}

impl Selection {
    // Registration can finish between the initial lookup and taking the lock.
    // New matches can only veto removal, never replace the original receipt.
    fn verify(&mut self, dir: &Path) -> Result<Vec<Receipt>> {
        let rows = read(dir)?;
        let row = &self.row;
        let mut found = false;
        for current in &rows {
            if current.matches(&row.path, row.identity)
                || (current.environment == row.environment && current.project == row.project)
            {
                if !found && current == row && current.path.as_os_str() == row.path.as_os_str() {
                    found = true;
                } else {
                    self.others.insert(current.project.clone());
                }
            }
        }
        ensure!(
            found && self.others.is_empty(),
            "receipt changed or ambiguous"
        );
        Ok(rows)
    }
}

fn state() -> Result<PathBuf> {
    let base = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map_or_else(|| crate::config::home().map(|p| p.join(".local/state")), Ok)?;
    Ok(base.join("forgemap"))
}

fn lock(dir: &Path) -> Result<fs::File> {
    platform::create_dir(dir, 0o700)?;
    ensure!(platform::is_own_dir(dir), "cannot trust receipt directory");
    let file =
        update_files::open_plain(&dir.join("t3.lock"), true).context("cannot open receipt lock")?;
    file.lock()?;
    Ok(file)
}

fn read(dir: &Path) -> Result<Vec<Receipt>> {
    let path = dir.join("t3.json");
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    let file = update_files::open_plain(&path, false).context("cannot read receipts")?;
    if let Ok(rows) = serde_json::from_reader::<_, Vec<Receipt>>(std::io::BufReader::new(file))
        && rows.iter().all(|r| {
            valid_id(&r.project) && !r.environment.trim().is_empty() && r.path.is_absolute()
        })
    {
        return Ok(rows);
    }
    Mark::Warning.say("T3 Code: ignoring damaged receipts.");
    Ok(Vec::new())
}

fn save(dir: &Path, rows: &[Receipt]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, rows)?;
    file.persist(dir.join("t3.json"))?;
    Ok(())
}

fn register_one(path: &Path, environment: &str) -> Result<()> {
    let path = platform::canonicalize(path)?;
    if git::is_mirror(&path) || git::is_linked(&path)? {
        return Ok(());
    }
    let name = path.to_str().context("non-UTF-8 checkout path")?;
    let identity = git_dir(&path)?;
    let dir = state()?;
    // Serialize the lookup and add too. A second process may see an existing
    // project even if the first stopped before it could save the receipt.
    let _lock = lock(&dir)?;
    let mut rows = read(&dir)?;
    if covered(name)? {
        return Ok(());
    }
    let same = |r: &Receipt| r.environment == environment && r.identity == identity;
    for row in rows.iter().filter(|r| same(r)) {
        ensure!(
            !covered(&row.project)?,
            "check the folder of project {}",
            row.project
        );
    }
    ensure!(git_dir(&path)? == identity, "checkout changed");
    if let Some(project) = add(name)? {
        ensure!(
            !rows
                .iter()
                .any(|r| r.environment == environment && r.project == project),
            "project ID already recorded"
        );
        ensure!(git_dir(&path)? == identity, "checkout changed");
        rows.retain(|r| !same(r));
        rows.push(Receipt {
            environment: environment.to_owned(),
            project,
            created: SystemTime::now(),
            path,
            identity,
            moved: false,
        });
        save(&dir, &rows)?;
    }
    Ok(())
}

pub fn moved(from: &Path, to: &Path) {
    let update = || -> Result<()> {
        let dir = state()?;
        if !dir.join("t3.json").try_exists()? {
            return Ok(());
        }
        let _lock = lock(&dir)?;
        let mut rows = read(&dir)?;
        let identity = git_dir(to)?;
        let to = platform::canonicalize(to)?;
        let mut changed = false;
        for row in &mut rows {
            if row.identity == identity && row.path == from {
                row.path.clone_from(&to);
                row.moved = true;
                changed = true;
                Mark::Info.say(printable(&format!(
                    "Checkout moved to {}. Check the folder of T3 Code project {}.",
                    to.display(),
                    row.project
                )));
            }
        }
        if changed {
            save(&dir, &rows)?;
        }
        Ok(())
    };
    if let Err(e) = update() {
        Mark::Warning.say(format!("T3 Code: cannot update receipts: {e}"));
    }
}

// T3 also treats an unknown ID as a path relative to the caller. Never let a
// receipt select a path or option, or run the lookup from a user's directory.
fn project_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            14 => b == b'4',
            19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
            _ => b.is_ascii_digit() || matches!(b, b'a'..=b'f'),
        })
}

struct Removal {
    dir: PathBuf,
    lock: Handle,
    receipts: Handle,
    parent: Handle,
    cli: Cli,
    endpoint: url::Url,
}

struct Cli {
    program: PathBuf,
    executable: Handle,
}

impl Cli {
    fn start(&self, dir: &Path, args: &[&str]) -> Result<(tempfile::TempDir, git::Captured)> {
        ensure!(
            Handle::from_path(&self.program)? == self.executable,
            "t3 executable changed"
        );
        let cwd = tempfile::tempdir_in(dir)?;
        platform::restrict_dir(cwd.path())?;
        let mut command = git::tool(self.program.to_str().context("invalid t3 path")?);
        command.current_dir(platform::private_dir(cwd.path())?);
        let child = git::Captured::spawn(command.args(args)).context("cannot start t3")?;
        Ok((cwd, child))
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Result<Output> {
        let (_cwd, child) = self.start(dir, args)?;
        Ok(child.wait(LIMIT)?)
    }
}

impl Removal {
    fn server(&self, row: &Receipt) -> Result<()> {
        let (id, endpoint) = descriptor(self.cli.run(&self.dir, &["mcp", "url", "--json"])?)?;
        ensure!(
            id == row.environment && endpoint == self.endpoint,
            "T3 Code environment changed"
        );
        Ok(())
    }

    fn threads(&self, target: &str, missing: bool) -> Result<()> {
        let output = self.cli.run(
            &self.dir,
            &["thread", "list", "--json", "--project", target],
        )?;
        if missing {
            let miss = format!(
                "No T3 Code project matches '{target}'. Pass a project id or a path inside a project."
            );
            ensure!(
                output.status.code() == Some(1)
                    && output.stdout.is_empty()
                    && std::str::from_utf8(&output.stderr)?.trim_end() == miss,
                "cannot rule out project coverage for {target}"
            );
        } else {
            ensure!(
                output.status.success() && output.stderr.is_empty(),
                "cannot verify project at {target}"
            );
            let threads: Vec<Value> = serde_json::from_slice(&output.stdout)?;
            ensure!(threads.is_empty(), "project has threads");
        }
        Ok(())
    }

    fn check(&self, selection: &mut Selection) -> Result<()> {
        let row = &selection.row;
        let parent = row.path.parent().context("missing parent")?;
        self.threads(&row.project, false)?;
        self.threads(row.path.to_str().context("invalid checkout path")?, false)?;
        // A path lookup also succeeds for a project covering an ancestor.
        self.threads(parent.to_str().context("invalid parent path")?, true)?;
        self.server(row)?;
        ensure!(
            platform::canonicalize(parent)? == parent && Handle::from_path(parent)? == self.parent,
            "checkout parent changed"
        );
        self.unchanged(selection)?;
        Ok(())
    }

    fn unchanged(&self, selection: &mut Selection) -> Result<Vec<Receipt>> {
        ensure!(
            platform::is_own_dir(&self.dir)
                && platform::private_dir(&self.dir)? == self.dir
                && Handle::from_path(self.dir.join("t3.lock"))? == self.lock
                && platform::is_own_file(self.receipts.as_file())?,
            "untrusted receipts"
        );
        let rows = selection.verify(&self.dir)?;
        ensure!(
            Handle::from_path(self.dir.join("t3.json"))? == self.receipts,
            "receipt changed or ambiguous"
        );
        Ok(rows)
    }

    fn prepare(dir: PathBuf, selection: &mut Selection) -> Result<Self> {
        let row = &selection.row;
        ensure!(project_uuid(&row.project), "invalid project UUID");
        ensure!(
            env::var_os("T3CODE_HOME").is_none_or(|home| Path::new(&home).is_absolute()),
            "relative T3CODE_HOME"
        );
        let parent = Handle::from_path(row.path.parent().context("missing parent")?)?;
        ensure!(platform::is_own_dir(&dir), "untrusted receipt directory");
        let dir = platform::private_dir(&dir)?;
        let lock = update_files::open_plain(&dir.join("t3.lock"), true)
            .context("cannot open receipt lock")?;
        lock.try_lock().context("receipts in use")?;
        let receipts = update_files::open_plain(&dir.join("t3.json"), false)
            .context("cannot open receipts")?;
        ensure!(platform::is_own_file(&receipts)?, "untrusted receipts");
        selection.verify(&dir)?;
        let program = git::executable("t3").context("t3 is not installed")?;
        let program = platform::canonicalize(&program)?;
        let cli = Cli {
            executable: Handle::from_path(&program)?,
            program,
        };
        let (id, endpoint) = descriptor(cli.run(&dir, &["mcp", "url", "--json"])?)?;
        ensure!(
            id == selection.row.environment,
            "T3 Code environment changed"
        );
        let removal = Self {
            dir,
            lock: Handle::from_file(lock)?,
            receipts: Handle::from_file(receipts)?,
            parent,
            cli,
            endpoint,
        };
        removal.check(selection)?;
        Ok(removal)
    }

    fn absent(&self, row: &Receipt) -> Result<()> {
        let parent = row.path.parent().context("missing parent")?;
        ensure!(
            Handle::from_path(parent)? == self.parent,
            "checkout parent changed"
        );
        ensure!(
            row.path
                .symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
            "checkout path reused or unavailable"
        );
        Ok(())
    }

    fn recheck(&self, selection: &mut Selection) -> Result<()> {
        self.absent(&selection.row)?;
        self.unchanged(selection)?;
        self.server(&selection.row)?;
        self.check(selection)?;
        self.absent(&selection.row)
    }

    fn remove(self, selection: &mut Selection) -> Result<String> {
        let checked = self.recheck(selection);
        let row = &selection.row;
        let id = &row.project;
        let launch = checked.and_then(|()| self.cli.start(&self.dir, &["project", "remove", id]));
        let (_cwd, child) = match launch {
            Ok(started) => started,
            Err(e) => return Ok(format!("retained ({e})")),
        };
        let output = child.wait(LIMIT).context("removal outcome unclear")?;
        if output.status.code() == Some(1)
            && output.stdout.is_empty()
            && String::from_utf8_lossy(&output.stderr)
                .contains(&format!("ProjectNotEmptyError: Project {id} "))
        {
            return Ok("retained because T3 Code refused to remove a project with threads".into());
        }
        let text = std::str::from_utf8(&output.stdout)
            .unwrap_or_default()
            .trim_end();
        ensure!(
            output.status.success()
                && output.stderr.is_empty()
                && !text.contains(['\n', '\r'])
                && text.starts_with(&format!("Removed project {id} ("))
                && text.ends_with(")."),
            "removal outcome unclear"
        );
        self.server(row)
            .and_then(|()| self.threads(id, true))
            .context("removal outcome unclear")?;
        let mut rows = self
            .unchanged(selection)
            .context("removed but receipts changed")?;
        rows.retain(|other| other != &selection.row);
        // Windows cannot replace an open destination. Keep the separate lock through save.
        drop(self.receipts);
        save(&self.dir, &rows).context("removed but could not update receipts")?;
        Ok("removed".into())
    }
}

fn verify_checkout(path: &Path, identity: Identity) -> Result<()> {
    ensure!(platform::canonicalize(path)? == path, "checkout changed");
    let pair = git::checkout_bytes(
        path,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
        ],
    )?;
    let single = git::checkout_bytes(path, &["rev-parse", "--path-format=absolute", "--git-dir"])?;
    // Paths can contain newlines. Match both complete records to the independently
    // resolved Git directory, including Git's terminating LF.
    let bytes = single
        .strip_suffix(b"\n")
        .context("missing Git directory")?;
    let dir = platform::git_path(bytes);
    ensure!(
        dir.is_absolute()
            && dir.is_dir()
            && pair.strip_prefix(single.as_slice()) == Some(single.as_slice())
            && directory_identity(&dir)? == identity,
        "checkout changed"
    );
    Ok(())
}

// Drop the pending action on every exit except completed main checkout removal.
pub fn before_delete(ctx: &Loaded, path: &Path, identity: Identity) -> impl FnOnce() {
    let path = crate::config::physical(path);
    let enabled = ctx.cfg.integrations.unwrap_or_default().t3code != T3Code::Enabled(false);
    let pending = state().and_then(|dir| {
        let rows = read(&dir)?;
        let mut matching = rows.into_iter().filter(|r| r.matches(&path, identity));
        let Some(row) = matching.next() else {
            return Ok(None);
        };
        let mut selection = Selection {
            row,
            others: matching.map(|r| r.project).collect(),
        };
        let prepare = || {
            ensure!(enabled, "integration disabled");
            ensure!(selection.others.is_empty(), "ambiguous receipts");
            let row = &selection.row;
            ensure!(
                !row.moved && row.path.as_os_str() == path.as_os_str(),
                "checkout moved"
            );
            ensure!(row.identity == identity, "checkout replaced");
            verify_checkout(&path, identity)?;
            Removal::prepare(dir, &mut selection)
        };
        let action = prepare();
        Ok(Some((selection, action)))
    });
    move || match pending {
        Ok(Some((mut selection, action))) => {
            let message = match action {
                Ok(removal) => removal
                    .remove(&mut selection)
                    .unwrap_or_else(|e| e.to_string()),
                Err(error) => format!("retained ({error})"),
            };
            selection.others.insert(selection.row.project.clone());
            for project in selection.others {
                let message = if enabled && project != selection.row.project {
                    "retained (ambiguous receipts)"
                } else {
                    &message
                };
                Mark::Info.say(printable(&format!(
                    "T3 Code project {project} for {}: {message}.",
                    path.display()
                )));
            }
        }
        Ok(None) => (),
        Err(e) => Mark::Warning.say(format!("T3 Code: cannot read receipts: {e}")),
    }
}
