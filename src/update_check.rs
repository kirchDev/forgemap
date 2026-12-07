//! What the last look at the releases found, kept outside any repository:
//! `$XDG_CACHE_HOME/forgemap/update-check.json`, or
//! `~/.cache/forgemap/update-check.json`.
//!
//! Adapted from kirchDev/gitignore-sync (MIT). The directory is trusted only when it is
//! this user's alone ([`dir`]); a cache that is not is no cache.

use crate::color;
use crate::install::Install;
use std::fs::File;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// How often the background refresh may go online.
pub const REFRESH_EVERY: u64 = 24 * 60 * 60;
/// How long after its reservation the background refresh may still run.
const CLAIM_WINDOW: u64 = 120;
/// The most the cache file may weigh: a version and a timestamp.
const READ_LIMIT: u64 = 4096;

const CACHE: &str = "update-check.json";
const ATTEMPT: &str = "update-check.attempt";
const LOCK: &str = "update-check.lock";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cache {
    pub source: String,
    pub last_notified_at: u64,
    /// Unix seconds of the last successful lookup.
    pub checked_at: u64,
    /// The latest release's version then, without a `v`.
    pub latest: String,
}

/// Where the cache directory goes: an absolute `XDG_CACHE_HOME`, or an
/// absolute `HOME`'s `.cache`. XDG says a relative `XDG_CACHE_HOME` is
/// invalid; a relative `HOME` would put the cache under whatever directory
/// the command runs in.
fn base() -> Option<PathBuf> {
    let var = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    var("XDG_CACHE_HOME").or_else(|| var("HOME").map(|h| h.join(".cache")))
}

/// The cache directory, if it is this user's alone: a real directory, not a
/// link, owned by this user, writable by no one else, below no directory
/// others could write through — as the path that was checked
/// ([`crate::install::private_dir`]), which every later access goes through. Anyone who
/// could write there could show a false version or hide a real one.
/// `create` makes a missing one, private; reading never creates it.
fn dir(create: bool) -> Option<PathBuf> {
    let dir = base()?.join("forgemap");
    if create && std::fs::symlink_metadata(&dir).is_err() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&dir).ok()?;
    }
    let meta = std::fs::symlink_metadata(&dir).ok()?;
    if !meta.is_dir() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        if meta.uid() != me || meta.mode() & 0o022 != 0 {
            return None;
        }
    }
    crate::install::private_dir(&dir).ok()
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The cached result. Missing, unreadable, oversized, not a plain file,
/// malformed, or in a directory that is not this user's alone: none.
pub fn read(source: &str) -> Option<Cache> {
    let text = crate::update_files::read_plain(&dir(false)?.join(CACHE), READ_LIMIT)?;
    let cache: Cache = serde_json::from_slice(&text).ok()?;
    // Written only with a checked version, but the file is not this
    // binary's alone: anything else in it reads as no cache.
    crate::version::release_version(&cache.latest)?;
    (cache.source == source && cache.checked_at < (1 << 53) && cache.last_notified_at < (1 << 53))
        .then_some(cache)
}

/// A value no one can guess ahead of time: the process's random hash keys,
/// mixed with the time and the process id.
fn fresh_claim() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    hasher.write_u32(std::process::id());
    let high = hasher.finish();
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(high);
    format!("{high:016x}{:016x}", hasher.finish())
}

fn replace(path: &Path, bytes: &[u8]) -> Option<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent()?).ok()?;
    file.write_all(bytes).ok()?;
    file.persist(path).ok()?;
    Some(())
}

fn write(dir: &Path, cache: &Cache) -> Option<()> {
    replace(&dir.join(CACHE), &serde_json::to_vec(cache).ok()?)
}

fn lock(dir: &Path, wait: bool) -> Option<File> {
    let file = crate::update_files::open_plain(&dir.join(LOCK), true)?;
    if wait {
        file.lock().ok()?;
    } else {
        file.try_lock().ok()?;
    }
    Some(file)
}

pub fn record(source: &str, latest: &str) -> Option<()> {
    let dir = dir(true)?;
    let _lock = lock(&dir, true)?;
    let previous = read(source);
    write(
        &dir,
        &Cache {
            source: source.into(),
            latest: latest.into(),
            checked_at: now(),
            last_notified_at: previous.map_or(0, |c| c.last_notified_at),
        },
    )
}

fn recent(at: u64, age: u64) -> bool {
    at > 0 && now().checked_sub(at).is_some_and(|elapsed| elapsed < age)
}

fn attempted(dir: &Path, age: u64) -> bool {
    dir.join(ATTEMPT)
        .symlink_metadata()
        .ok()
        .filter(|m| m.is_file())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .is_some_and(|d| recent(d.as_secs(), age))
}

fn disabled() -> bool {
    use std::env;
    crate::VERSION.contains("-dev.")
        || env::var_os("CI").is_some_and(|v| !v.is_empty())
        || ["FORGEMAP_NO_UPDATE_CHECK", "NO_UPDATE_NOTIFIER"]
            .iter()
            .any(|k| env::var(k).as_deref() == Ok("1"))
}

pub fn after_run() -> Option<()> {
    if disabled() || !std::io::stderr().is_terminal() {
        return None;
    }
    let args: Vec<_> = std::env::args_os()
        .skip(1)
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    if args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--json" | "-v" | "-V" | "--version" | "--format=json" | "--format=yaml"
        )
    }) || args
        .windows(2)
        .any(|p| p == ["--format", "json"] || p == ["--format", "yaml"])
    {
        return None;
    }
    let mut words = args.iter().map(String::as_str);
    let cmd = loop {
        match words.next()? {
            "--color" | "--format" => drop(words.next()),
            word if word.starts_with("--") => {}
            word => break word,
        }
    };
    if cmd == "self-update" {
        return None;
    }
    let notify = !matches!(cmd, "cd" | "path" | "pick" | "completion" | "shell-init");
    let install = Install::current().ok()?;
    if install.blocker().is_some() {
        return None;
    }
    let source = install.source();
    let dir = dir(true)?;
    let _lock = lock(&dir, false)?;
    let cache = read(source);
    if notify
        && let Some(mut c) = cache.clone()
        && !recent(c.last_notified_at, REFRESH_EVERY)
        && crate::version::is_outdated(crate::VERSION, &c.latest)
        && let Some(cmd) = install.command(Some(&c.latest))
    {
        c.last_notified_at = now();
        write(&dir, &c)?;
        let _ = writeln!(
            std::io::stderr(),
            "{} forgemap {} is available (you have {}). Run {cmd}",
            color::err(color::INFO, "ℹ"),
            c.latest,
            crate::VERSION
        );
    }
    if cache.is_some_and(|c| recent(c.checked_at, REFRESH_EVERY)) || attempted(&dir, REFRESH_EVERY)
    {
        return None;
    }
    let ticket = fresh_claim();
    replace(&dir.join(ATTEMPT), ticket.as_bytes())?;
    use std::os::unix::process::CommandExt;
    Command::new(std::env::current_exe().ok()?)
        .args([WORKER, &ticket])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    Some(())
}

pub const WORKER: &str = "__refresh-update-check";

pub fn refresh(ticket: &str) -> Option<()> {
    if disabled() || ticket.is_empty() {
        return None;
    }
    let install = Install::current().ok()?;
    if install.blocker().is_some() {
        return None;
    }
    let dir = dir(false)?;
    let marker = dir.join(ATTEMPT);
    {
        let _lock = lock(&dir, true)?;
        if !attempted(&dir, CLAIM_WINDOW)
            || crate::update_files::read_plain(&marker, 64)?.as_slice() != ticket.as_bytes()
        {
            return None;
        }
        replace(&marker, b"")?;
    }
    let source = install.source();
    record(source, &crate::release::latest_version(source).ok()?)
}
