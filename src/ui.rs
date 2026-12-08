//! `forgemap ui`: the collection in a browser on this computer. The rules that protect
//! it are in docs/99.adr/7.local-web-interface.md.
use crate::{
    cli,
    color::Mark,
    config::Loaded,
    delete::{self, Evaluation, Outcome},
    http::{Connection, Reply, Request},
    layout::{self, Repo},
    open, output, platform, stats,
    worktrees::{self, State},
};
use anyhow::{Context, Result, ensure};
use clap::ArgMatches;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    ffi::{OsStr, OsString},
    io::{IsTerminal, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{PathBuf, is_separator},
    process::Stdio,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc,
    },
    thread,
    time::Duration,
};

const MAX_CONNECTIONS: usize = 32;
/// How long a browser may take to connect before the terminal offers another way.
const PATIENCE: Duration = Duration::from_secs(10);

const PAGE: &str = include_str!("ui/page.html");
const LOGIN: &str = include_str!("ui/login.html");
const LAUNCH: &str = include_str!("ui/launch.html");
const SCRIPT: &str = include_str!("ui/app.js");
const STYLE: &str = include_str!("ui/app.css");

/// 128 bits from the random source of the system.
fn random() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| anyhow::anyhow!("Cannot create a random secret: {e}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Compare without telling by the time how much of a guess was right.
fn same(a: &str, b: &str) -> bool {
    let difference = a
        .bytes()
        .zip(b.bytes())
        .fold(0, |all, (a, b)| all | (a ^ b));
    a.len() == b.len() && std::hint::black_box(difference) == 0
}

/// Print a message, but never panic like `eprintln`. The terminal can be closed already
/// while a deletion still has to finish.
fn say(mark: Mark, text: impl std::fmt::Display) {
    let _ = writeln!(std::io::stderr(), "{}", mark.err(text));
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a character is blank or changes the text around it.
fn hides(c: char) -> bool {
    c.is_control()
        || (c != ' ' && c.is_whitespace())
        || matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}'
            | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
            | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
        // Otherwise a name could contain what stands for another character. On Windows,
        // a backslash only separates folders.
        || (c == '\\' && !is_separator(c))
}

fn escaped(text: &str) -> String {
    let show = |c: char| match hides(c) {
        true => c.escape_default().to_string(),
        false => c.to_string(),
    };
    text.chars().map(show).collect()
}

/// A name or path so that no other one looks the same, except for similar letters.
fn exact(name: &OsStr) -> String {
    let mut text = String::new();
    for chunk in name.as_encoded_bytes().utf8_chunks() {
        text += &escaped(chunk.valid());
        for byte in chunk.invalid() {
            text += &format!("\\x{byte:02x}");
        }
    }
    // Nobody sees a space at the end of a name.
    let parts = text.split_inclusive(is_separator).map(|part| {
        let name = part.trim_end_matches(is_separator);
        let inner = name.trim_matches(' ');
        let start = name.len() - name.trim_start_matches(' ').len();
        let end = name.len() - start - inner.len();
        let space = |n| "\\u{20}".repeat(n);
        space(start) + inner + &space(end) + &part[name.len()..]
    });
    parts.collect()
}

/// The namespace and name of a repository. Those in `repo` replace bytes that are not
/// UTF-8, so take them from the path where it has them.
fn exact_slug(repo: &Repo) -> (String, String) {
    let slug = repo.slug();
    let depth = slug.split('/').count();
    let parts: Vec<_> = repo.path.iter().collect();
    let parts = &parts[parts.len().saturating_sub(depth)..];
    let same = parts.iter().map(|part| part.to_string_lossy());
    if !same.eq(slug.split('/')) {
        return (exact(repo.owner.as_ref()), exact(repo.name.as_ref()));
    }
    let mut parts: Vec<_> = parts.iter().map(|part| exact(part)).collect();
    let name = parts.pop().unwrap_or_default();
    (parts.join("/"), name)
}

/// What names a repository in every view.
fn identify(row: &mut Value, repo: &Repo) {
    let (owner, name) = exact_slug(repo);
    row["forge"] = json!(exact(repo.forge.as_ref()));
    row["owner"] = json!(owner);
    row["repo"] = json!(name);
    row["path"] = json!(exact(repo.path.as_os_str()));
}

/// Escape all texts of a report that a command would print.
fn visible(value: Value) -> Value {
    match value {
        Value::String(text) => escaped(&text).into(),
        Value::Array(values) => values.into_iter().map(visible).collect(),
        Value::Object(map) => map.into_iter().map(|(k, v)| (k, visible(v))).collect(),
        value => value,
    }
}

fn failed(error: anyhow::Error) -> Reply {
    Reply::json(500, &visible(json!({ "error": format!("{error:#}") })))
}

/// What the browser was shown last. It names rows only by their position in here.
struct Shown<T> {
    number: u64,
    rows: Vec<T>,
}

impl<T> Shown<T> {
    fn none() -> Mutex<Self> {
        let (number, rows) = (0, vec![]);
        Mutex::new(Self { number, rows })
    }

    fn check(&self, number: u64) -> Result<(), Reply> {
        match self.number == number {
            true => Ok(()),
            false => Err(Reply::error(
                409,
                "This list is no longer current. Refresh it and try again",
            )),
        }
    }

    fn replace(&mut self, rows: Vec<T>) -> u64 {
        self.rows = rows;
        self.number += 1;
        self.number
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    list: u64,
    row: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delete {
    list: u64,
    confirmed: BTreeSet<usize>,
}

struct Server {
    ctx: Loaded,
    /// The options of `cleanup` and `stats`. The browser cannot add any.
    cleanup: ArgMatches,
    stats: ArgMatches,
    /// The only accepted `Host`.
    host: String,
    secret: String,
    /// The folder of the script and the style sheet, which a page loads without a header.
    assets: String,
    /// Holds the page that hands over the secret, until a browser has it.
    launch: Mutex<Option<tempfile::TempDir>>,
    connected: AtomicBool,
    checkouts: Mutex<Shown<State>>,
    candidates: Mutex<Shown<Evaluation>>,
    deleting: Mutex<()>,
    editing: Arc<AtomicBool>,
    stopping: AtomicBool,
}

type Answer<'a> = (Reply, Option<MutexGuard<'a, ()>>);

impl Server {
    fn new(ctx: Loaded, port: u16) -> Result<Self> {
        let options = |args: &[&str]| -> Result<ArgMatches> {
            let mut matches = cli::command().try_get_matches_from(args)?;
            let (_, options) = matches.remove_subcommand().context("Missing command")?;
            Ok(options)
        };
        Ok(Self {
            ctx,
            cleanup: options(&["forgemap", "cleanup", "--no-cache"])?,
            stats: options(&["forgemap", "stats"])?,
            host: format!("{}:{port}", Ipv4Addr::LOCALHOST),
            secret: random()?,
            assets: random()?,
            launch: Mutex::new(None),
            connected: AtomicBool::new(false),
            checkouts: Shown::none(),
            candidates: Shown::none(),
            deleting: Mutex::new(()),
            editing: Arc::default(),
            stopping: AtomicBool::new(false),
        })
    }

    /// Write a page that sends the secret in the body of a request. Only its path is an
    /// argument of the browser, and no other user can read it.
    fn write_launch(&self) -> Result<PathBuf> {
        let dir = tempfile::Builder::new().prefix("forgemap-ui-").tempdir()?;
        platform::restrict_dir(dir.path())?;
        let path = platform::private_dir(dir.path())?;
        let mut file = tempfile::Builder::new()
            .prefix("open-")
            .suffix(".html")
            .tempfile_in(path)?;
        ensure!(
            platform::file_private(file.as_file())?,
            "Other users can read {}",
            file.path().display()
        );
        let page = LAUNCH.replace("{host}", &self.host);
        file.write_all(page.replace("{secret}", &self.secret).as_bytes())?;
        let (_, path) = file.keep()?;
        *lock(&self.launch) = Some(dir);
        Ok(path)
    }

    fn login(&self) -> Reply {
        Reply {
            status: 403,
            kind: "text/html",
            body: LOGIN.into(),
        }
    }

    /// Answer a form with the secret. It comes from the launch page, which has no origin,
    /// or from the login page.
    fn enter(&self, request: &mut Request, connection: &mut Connection) -> Result<Reply, Reply> {
        let target = request.header("sec-fetch-dest")?;
        if target.is_some_and(|target| target != "document") {
            return Err(self.login());
        }
        let body = connection.body(request)?;
        let secret = url::form_urlencoded::parse(&body)
            .find(|(name, _)| name == "secret")
            .map(|(_, value)| value.trim().to_owned());
        if !secret.is_some_and(|secret| same(&secret, &self.secret)) {
            return Err(self.login());
        }
        self.connected.store(true, SeqCst);
        // The file has done its work.
        drop(lock(&self.launch).take());
        let page = PAGE.replace("{assets}", &self.assets);
        Ok(Reply {
            status: 200,
            kind: "text/html",
            body: page.replace("{secret}", &self.secret),
        })
    }

    fn answer(&self, connection: &mut Connection) -> Result<Answer<'_>, Reply> {
        let forbidden = || Reply::error(403, "Forbidden");
        let mut request = connection.head()?;
        // A foreign name that resolves to this computer arrives here with that name.
        if request.header("host")? != Some(&self.host) {
            return Err(forbidden());
        }
        if request.path == "/" {
            return match request.method.as_str() {
                "POST" => Ok((self.enter(&mut request, connection)?, None)),
                _ => Err(self.login()),
            };
        }
        let site = request.header("sec-fetch-site")?;
        if site.is_some_and(|site| site != "same-origin") {
            return Err(forbidden());
        }
        let get = request.method == "GET";
        let asset = request
            .path
            .strip_prefix('/')
            .and_then(|path| path.split_once('/'))
            .filter(|(dir, _)| same(dir, &self.assets));
        if let Some((_, name)) = asset {
            let (kind, body) = match name {
                "app.js" if get => ("text/javascript", SCRIPT),
                "app.css" if get => ("text/css", STYLE),
                _ => return Err(forbidden()),
            };
            let (status, body) = (200, body.into());
            return Ok((Reply { status, kind, body }, None));
        }
        let secret = request.header("x-forgemap-secret")?;
        if !secret.is_some_and(|secret| same(secret, &self.secret)) {
            return Err(forbidden());
        }
        let change = match request.path.as_str() {
            "/api/open" | "/api/delete" => true,
            "/api/checkouts" | "/api/search" | "/api/cleanup" | "/api/stats" => false,
            _ => return Err(Reply::error(404, "Not found")),
        };
        if request.method != if change { "POST" } else { "GET" } {
            return Err(Reply::error(405, "Wrong method"));
        }
        if !change {
            let value = match request.path.as_str() {
                "/api/checkouts" => self.checkouts(),
                "/api/search" => return Ok((self.search(&request.query)?, None)),
                "/api/cleanup" => self.plan(),
                _ => stats::measure(&self.ctx, &self.stats).map(visible),
            };
            let value = value.map_err(failed)?;
            return Ok((Reply::json(200, &value), None));
        }
        let origin = request.header("origin")?;
        if origin != Some(&format!("http://{}", self.host)) {
            return Err(forbidden());
        }
        if request.header("content-type")? != Some("application/json") {
            return Err(Reply::error(415, "The request is not JSON"));
        }
        let body = connection.body(&mut request)?;
        let invalid = |_| Reply::error(400, "The request is invalid");
        if request.path == "/api/open" {
            let open = serde_json::from_slice(&body).map_err(invalid)?;
            return Ok((self.open(&open)?, None));
        }
        let delete = serde_json::from_slice(&body).map_err(invalid)?;
        let (reply, guard) = self.delete(&delete)?;
        Ok((reply, Some(guard)))
    }

    /// The layout, and what is missing in it.
    fn scan(&self) -> Result<(Vec<Repo>, Vec<String>)> {
        let layout = layout::scan_quietly(&self.ctx)?;
        let unreadable = layout.unreadable.iter();
        let problems = unreadable
            .map(|f| escaped(&format!("Cannot read {}: {}", f.path.display(), f.error)))
            .collect();
        Ok((layout.repos, problems))
    }

    /// The rows of `status --worktrees`.
    fn checkouts(&self) -> Result<Value> {
        let (repos, problems) = self.scan()?;
        let rows = worktrees::overview(repos);
        let shown: Vec<_> = rows
            .iter()
            .map(|row| {
                let mut shown = visible(row.report.clone());
                identify(&mut shown, &row.repo);
                let forge = &self.ctx.cfg.forges[&row.repo.forge];
                shown["main"] = json!(row.main);
                shown["folder"] = json!(row.repo.path.file_name().map(exact));
                shown["web"] = json!(open::web_url(forge, &row.repo).ok().map(String::from));
                shown
            })
            .collect();
        let roots = self.ctx.roots()?;
        let roots: Vec<_> = roots.iter().map(|root| exact(root.as_os_str())).collect();
        let forges = self.ctx.cfg.forges.keys();
        let forges: Vec<_> = forges.map(|forge| exact(forge.as_ref())).collect();
        let list = lock(&self.checkouts).replace(rows);
        Ok(
            json!({"list": list, "roots": roots, "forges": forges, "rows": shown, "problems": problems}),
        )
    }

    /// The rows whose project matches like in `status --query`.
    fn search(&self, query: &str) -> Result<Reply, Reply> {
        let value = |name: &str| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default()
        };
        let checkouts = lock(&self.checkouts);
        checkouts.check(value("list").parse().unwrap_or_default())?;
        let project = |repo: &Repo| (repo.forge.clone(), repo.slug());
        let repos = checkouts.rows.iter().map(|row| row.repo.clone()).collect();
        let found: HashSet<_> = layout::rank(repos, &value("query"))
            .iter()
            .map(project)
            .collect();
        let rows = checkouts.rows.iter().enumerate();
        let rows: Vec<_> = rows
            .filter(|(_, row)| found.contains(&project(&row.repo)))
            .map(|(index, _)| index)
            .collect();
        Ok(Reply::json(200, &json!({ "rows": rows })))
    }

    /// What `cleanup --dry-run` reports.
    fn plan(&self) -> Result<Value> {
        let (repos, problems) = self.scan()?;
        let plan = delete::plan(&self.ctx, &self.cleanup, repos)?;
        let name = |repo: &Repo| {
            let mut row = json!({});
            identify(&mut row, repo);
            row
        };
        let sizes = crate::git::pool(&plan.candidates, 16, |e| {
            stats::disk_usage(&e.repo.path).ok()
        });
        let candidates: Vec<_> = plan
            .candidates
            .iter()
            .zip(sizes)
            .map(|(e, bytes)| {
                let mut row = name(&e.repo);
                row["idleDays"] = json!(e.idle_days());
                row["bytes"] = json!(bytes);
                row
            })
            .collect();
        let idle = plan.kept.iter().map(|(e, reason)| {
            let mut row = name(&e.repo);
            row["idleDays"] = json!(e.idle_days());
            row["reason"] = json!(escaped(reason));
            row
        });
        let failed = plan.failures.iter().map(|(repo, error)| {
            let mut row = name(repo);
            row["reason"] = json!(escaped(&error.to_string()));
            row
        });
        let kept: Vec<_> = idle.chain(failed).collect();
        let folders = delete::empties(&self.ctx)?;
        let folders: Vec<_> = folders.iter().map(|path| exact(path.as_os_str())).collect();
        let list = lock(&self.candidates).replace(plan.candidates);
        Ok(
            json!({"list": list, "candidates": candidates, "kept": kept, "emptyFolders": folders, "problems": problems}),
        )
    }

    /// Open a checkout in the editor. It may need the terminal, so there is one at a time.
    fn open(&self, open: &Open) -> Result<Reply, Reply> {
        let path = {
            let checkouts = lock(&self.checkouts);
            checkouts.check(open.list)?;
            let row = checkouts.rows.get(open.row);
            let row = row.ok_or_else(|| Reply::error(400, "Unknown checkout"))?;
            row.repo.path.clone()
        };
        if !path.is_dir() {
            return Err(Reply::error(409, "The folder no longer exists"));
        }
        edit(&self.editing, path)
    }

    /// Delete the confirmed candidates that still qualify. The guard keeps the program
    /// running until the browser has the result.
    fn delete(&self, delete: &Delete) -> Result<(Reply, MutexGuard<'_, ()>), Reply> {
        let guard = match self.deleting.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(_) => return Err(Reply::error(409, "Another deletion is still running")),
        };
        let candidates = {
            let mut candidates = lock(&self.candidates);
            candidates.check(delete.list)?;
            let last = delete.confirmed.last();
            if last.is_none_or(|last| *last >= candidates.rows.len()) {
                return Err(Reply::error(400, "Unknown repository"));
            }
            // A confirmation counts once.
            let rows = std::mem::take(&mut candidates.rows);
            candidates.replace(vec![]);
            rows
        };
        let (mut deleted, mut incomplete, mut kept) = (vec![], vec![], vec![]);
        let stopped = || {
            let stopping = self.stopping.load(SeqCst);
            stopping.then(|| "forgemap ui was ended".to_owned())
        };
        for (index, candidate) in candidates.iter().enumerate() {
            if !delete.confirmed.contains(&index) {
                continue;
            }
            let outcome = match stopped() {
                Some(reason) => Outcome::Kept(reason),
                None => candidate.clean_up(&self.ctx, &self.cleanup, &stopped),
            };
            let name = candidate.repo.qualified();
            let (mark, line, list, reason) = match outcome {
                Outcome::Deleted => (Mark::Success, "Deleted", &mut deleted, None),
                Outcome::Incomplete(e) => (
                    Mark::Error,
                    "Not completely deleted",
                    &mut incomplete,
                    Some(e),
                ),
                Outcome::Kept(e) => (Mark::Warning, "Not deleted", &mut kept, Some(e)),
            };
            let why = reason.as_ref().map(|reason| format!(": {reason}"));
            let line = format!("{line}: {name}{}", why.unwrap_or_default());
            say(mark, output::printable(&line));
            let mut row = json!({"reason": reason.as_deref().map(escaped)});
            identify(&mut row, &candidate.repo);
            list.push(row);
        }
        if !deleted.is_empty()
            && let Err(error) = delete::prune(&self.ctx)
        {
            say(
                Mark::Warning,
                format!("Cannot remove empty folders: {error:#}"),
            );
        }
        let report = json!({"deleted": deleted, "incomplete": incomplete, "kept": kept});
        Ok((Reply::json(200, &report), guard))
    }
}

fn edit(busy: &Arc<AtomicBool>, path: PathBuf) -> Result<Reply, Reply> {
    if busy.swap(true, SeqCst) {
        let message = "The editor is still open. Close it first, or set VISUAL to a command that does not wait";
        return Err(Reply::error(409, message));
    }
    let busy = busy.clone();
    let (sender, result) = mpsc::channel();
    thread::spawn(move || {
        let result = open::edit(&path, false);
        busy.store(false, SeqCst);
        if let Err(mpsc::SendError(Err(error))) = sender.send(result) {
            say(Mark::Error, format!("{error:#}"));
        }
    });
    // An editor that does not start fails at once. Do not wait for one that does.
    match result.recv_timeout(Duration::from_secs(1)) {
        Ok(Err(error)) => Err(failed(error)),
        _ => Ok(Reply::json(200, &json!({}))),
    }
}

/// One of the connections that may be open at the same time.
struct Slot(Arc<(Mutex<usize>, Condvar)>);

impl Slot {
    fn wait(free: &Arc<(Mutex<usize>, Condvar)>) -> Self {
        let (count, freed) = &**free;
        let count = freed.wait_while(lock(count), |count| *count == 0);
        *count.unwrap_or_else(PoisonError::into_inner) -= 1;
        Self(free.clone())
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        *lock(&self.0.0) += 1;
        self.0.1.notify_one();
    }
}

fn serve(server: &Arc<Server>, listener: &TcpListener) {
    let free = Arc::new((Mutex::new(MAX_CONNECTIONS), Condvar::new()));
    loop {
        let slot = Slot::wait(&free);
        let Ok((stream, _)) = listener.accept() else {
            // For example, too many open files.
            thread::sleep(Duration::from_millis(100));
            continue;
        };
        let server = server.clone();
        // If no thread starts, this closes the connection and frees the slot.
        let _ = thread::Builder::new().spawn(move || {
            let _slot = slot;
            respond(&server, stream);
        });
    }
}

fn respond(server: &Server, stream: TcpStream) {
    let mut connection = Connection::new(stream);
    match server.answer(&mut connection) {
        Ok((reply, _deleting)) => connection.send(&reply),
        Err(reply) => connection.send(&reply),
    }
}

/// Start the browser outside the process group of the terminal, so Ctrl-C does not end it.
fn browse(target: &OsStr) -> std::io::Result<()> {
    let mut command = platform::opener(target);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    platform::detach(&mut command);
    let mut child = command.spawn()?;
    thread::spawn(move || child.wait());
    Ok(())
}

pub fn run(ctx: Loaded, a: &ArgMatches) -> Result<()> {
    ensure!(
        !output::structured(a),
        "forgemap ui is for people. Use list, status, stats or cleanup with --format"
    );
    let mut interrupt = platform::catch_interrupt()?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("Cannot open a port")?;
    let server = Arc::new(Server::new(ctx, listener.local_addr()?.port())?);
    let address = format!("http://{}/", server.host);
    say(
        Mark::Info,
        format!("forgemap ui runs at {address} until you press Ctrl-C"),
    );
    let accepting = server.clone();
    thread::spawn(move || serve(&accepting, &listener));

    let failed = |error| {
        say(
            Mark::Warning,
            format!("Cannot open the browser by itself: {error:#}"),
        )
    };
    let launch = server.write_launch().map_err(&failed).ok();
    let (target, mut patience) = match launch {
        Some(page) => (platform::opener_path(page), PATIENCE),
        None => (OsString::from(&address), Duration::ZERO),
    };
    if let Err(error) = browse(&target) {
        failed(error.into());
        patience = Duration::ZERO;
    }
    let waiting = server.clone();
    thread::spawn(move || {
        thread::sleep(patience);
        if waiting.connected.load(SeqCst) {
            return;
        }
        // A log file could be open to others and outlive this process.
        say(Mark::Info, match std::io::stderr().is_terminal() {
            true => format!(
                "No browser has connected yet. Open {address} and enter this code: {}",
                waiting.secret
            ),
            false => "No browser has connected yet. Start forgemap ui in a terminal to get a code for the browser".into(),
        });
    });

    interrupt.read_exact(&mut [0])?;
    server.stopping.store(true, SeqCst);
    let idle = server.deleting.try_lock().ok();
    let idle = idle.unwrap_or_else(|| {
        say(Mark::Info, "Waiting until the current repository is done");
        lock(&server.deleting)
    });
    // No deletion can start until the process ends.
    std::mem::forget(idle);
    drop(lock(&server.launch).take());
    Ok(())
}
