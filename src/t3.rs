use crate::{
    color::Mark,
    config::{Loaded, T3Code},
    delete::{Identity, git_dir},
    git,
    output::printable,
    platform, update_files,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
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
    let output = run(&["mcp", "url", "--json"])?;
    ensure!(output.status.success(), "T3 Code is not running");
    let server: Value = serde_json::from_slice(&output.stdout)?;
    let mut url = url::Url::parse(server["url"].as_str().context("missing URL")?)?;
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
    let descriptor: Value = serde_json::from_slice(&bytes)?;
    Ok(descriptor["environmentId"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .context("missing environment ID")?
        .to_owned())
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

#[derive(Serialize, Deserialize)]
struct Receipt {
    environment: String,
    project: String,
    created: SystemTime,
    path: PathBuf,
    identity: Identity,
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
        });
        save(&dir, &rows)?;
    }
    Ok(())
}

pub fn moved(ctx: &Loaded, from: &Path, to: &Path) {
    if ctx.cfg.integrations.unwrap_or_default().t3code == T3Code::Enabled(false) {
        return;
    }
    let update =
        || -> Result<()> {
            let dir = state()?;
            if !dir.join("t3.json").try_exists()? {
                return Ok(());
            }
            let _lock = lock(&dir)?;
            let mut rows = read(&dir)?;
            let identity = git_dir(to)?;
            let from = crate::config::physical(from);
            let to = platform::canonicalize(to)?;
            let mut changed = false;
            for row in &mut rows {
                if row.identity == identity && row.path == from {
                    row.path.clone_from(&to);
                    changed = true;
                    Mark::Info.say(printable(&format!(
                    "T3 Code project {} still points to {}. Change its folder to {} in T3 Code.",
                    row.project, from.display(), to.display()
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

pub fn deleted(ctx: &Loaded, path: &Path, identity: Identity) {
    if ctx.cfg.integrations.unwrap_or_default().t3code == T3Code::Enabled(false) {
        return;
    }
    // Atomic replacement lets a deletion read the last complete file without
    // acquiring a writer lock or creating any state.
    match state().and_then(|dir| read(&dir)) {
        Ok(rows) => {
            let path = crate::config::physical(path);
            for row in rows {
                if row.identity == identity && row.path == path {
                    Mark::Info.say(printable(&format!(
                        "T3 Code project {} for {} was left in place.",
                        row.project,
                        path.display()
                    )));
                }
            }
        }
        Err(e) => Mark::Warning.say(format!("T3 Code: cannot read receipts: {e}")),
    }
}
