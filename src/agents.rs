use crate::{config::home, platform};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf, is_separator},
};

/// What follows `prefix` in a path that another program has recorded.
fn strip_name<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    let (start, rest) = path.split_at_checked(prefix.len())?;
    platform::same_name(start, prefix).then_some(rest)
}

/// The path in a Codex project header. Windows paths are often in single quotes.
fn project(line: &str) -> Option<(&str, String)> {
    let key = line.trim().strip_prefix("[projects.")?.strip_suffix(']')?;
    let literal = key
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .filter(|s| !s.contains('\''));
    let path = literal
        .map(String::from)
        .or_else(|| serde_json::from_str(key).ok())?;
    Some((key, path))
}

struct Migration<'a> {
    from: &'a str,
    to: &'a str,
    dry: bool,
}
impl Migration<'_> {
    fn relocate(&self, p: &str) -> Option<String> {
        platform::spellings(self.from)
            .iter()
            .zip(platform::spellings(self.to))
            .find_map(|(from, to)| {
                let rest = strip_name(p, from)?;
                (rest.is_empty() || rest.starts_with(is_separator)).then(|| to + rest)
            })
    }
    fn deep(&self, v: &mut Value) -> bool {
        match v {
            Value::String(p) => {
                if let Some(new) = self.relocate(p) {
                    *p = new;
                    true
                } else {
                    false
                }
            }
            Value::Object(m) => m
                .values_mut()
                .map(|v| self.deep(v))
                .fold(false, |a, b| a | b),
            Value::Array(a) => a.iter_mut().map(|v| self.deep(v)).fold(false, |a, b| a | b),
            _ => false,
        }
    }
    fn write(&self, file: &Path, old: &str, new: &str) -> Result<()> {
        if self.dry || old == new {
            return Ok(());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(file.parent().context("missing parent")?)?;
        tmp.as_file()
            .set_permissions(fs::metadata(file)?.permissions())?;
        tmp.write_all(new.as_bytes())?;
        ensure!(
            fs::read_to_string(file)? == old,
            "File changed while migrating {}",
            file.display()
        );
        tmp.persist(file)?;
        Ok(())
    }
    fn claude(&self, changes: &mut Vec<String>) -> Result<()> {
        let custom = env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
        let dir = custom
            .clone()
            .map_or_else(|| Ok(home()?.join(".claude")), anyhow::Ok)?
            .join("projects");
        let encode = |s: &str| {
            s.chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>()
        };
        let prefix = encode(self.from);
        let new = encode(self.to);
        const MAX_ENCODED_LENGTH: usize = 200;
        let folders = if prefix.len() > MAX_ENCODED_LENGTH || new.len() > MAX_ENCODED_LENGTH {
            changes.push("! path too long for a plain Claude project folder name — session folders left in place".into());
            vec![]
        } else {
            paths(&dir)?
        };
        for p in folders {
            let name = p.file_name().unwrap().to_string_lossy();
            let Some(suffix) = strip_name(&name, &prefix) else {
                continue;
            };
            if !suffix.is_empty() && !suffix.starts_with('-') || !p.symlink_metadata()?.is_dir() {
                continue;
            }
            let mut cwd = None;
            for entry in paths(&p)? {
                if entry.extension().is_some_and(|v| v == "jsonl") {
                    for line in BufReader::new(fs::File::open(entry)?).lines().take(50) {
                        if let Some(path) = serde_json::from_str::<Value>(&line?)
                            .ok()
                            .and_then(|v| v["cwd"].as_str().map(String::from))
                        {
                            cwd = Some(path);
                            break;
                        }
                    }
                }
                if cwd.is_some() {
                    break;
                }
            }
            if cwd
                .as_ref()
                .map_or(!suffix.is_empty(), |v| self.relocate(v).is_none())
            {
                continue;
            }
            let target = format!("{new}{suffix}");
            if platform::same_name(&target, &name) {
                continue;
            }
            if target.len() > MAX_ENCODED_LENGTH {
                changes.push(format!(
                    "! left projects/{name} in place: new name too long"
                ));
                continue;
            }
            changes.push(format!("projects/{name} → projects/{target}"));
            if !self.dry {
                let dst = dir.join(target);
                if dst.exists() {
                    for child in paths(&p)? {
                        let to = dst.join(child.file_name().unwrap());
                        if to.exists() {
                            changes.push(format!("! kept {}", child.display()));
                        } else {
                            fs::rename(child, to)?;
                        }
                    }
                    if paths(&p)?.is_empty() {
                        fs::remove_dir(&p)?;
                    }
                } else {
                    fs::rename(p, dst)?;
                }
            }
        }
        let file = custom.map_or_else(home, Ok)?.join(".claude.json");
        if !file.is_file() {
            return Ok(());
        }
        let text = fs::read_to_string(&file)?;
        let mut state: Value = serde_json::from_str(&text)?;
        let mut dirty = false;
        if let Some(projects) = state["projects"].as_object_mut() {
            for k in projects.keys().cloned().collect::<Vec<_>>() {
                if let Some(next) = self.relocate(&k) {
                    if projects.contains_key(&next) {
                        changes.push(format!("! kept projects[{k:?}]: {next:?} exists too"));
                        continue;
                    }
                    let value = projects.shift_remove(&k).unwrap();
                    projects.insert(next.clone(), value);
                    changes.push(format!("projects[{k:?}] → {next:?}"));
                    dirty = true;
                }
            }
        }
        if let Some(paths) = state["githubRepoPaths"].as_object_mut() {
            for (key, v) in paths {
                if self.deep(v) {
                    dirty = true;
                    changes.push(format!("githubRepoPaths[{key:?}]"));
                    if let Some(a) = v.as_array_mut() {
                        let mut seen = std::collections::HashSet::new();
                        a.retain(|v| seen.insert(v.to_string()));
                    }
                }
            }
        }
        if dirty {
            self.write(
                &file,
                &text,
                &(serde_json::to_string_pretty(&state)?
                    + if text.ends_with('\n') { "\n" } else { "" }),
            )?;
        }
        Ok(())
    }
    fn codex(&self, changes: &mut Vec<String>) -> Result<()> {
        let dir = env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .map_or_else(|| Ok(home()?.join(".codex")), anyhow::Ok)?;
        let file = dir.join("config.toml");
        if file.is_file() {
            let old = fs::read_to_string(&file)?;
            let mut new = String::new();
            for line in old.split_inclusive('\n') {
                let mut updated = line.to_owned();
                if let Some((key, path)) = project(line)
                    && let Some(next) = self.relocate(&path)
                {
                    let quoted = serde_json::to_string(&next)?;
                    if old
                        .lines()
                        .filter_map(project)
                        .any(|(_, other)| platform::same_name(&other, &next) && other != path)
                    {
                        changes.push(format!(
                            "! kept config.toml [projects.{key}]: {quoted} exists too"
                        ));
                    } else {
                        updated = line.replacen(key, &quoted, 1);
                        changes.push(format!("config.toml [projects.{key}] → {quoted}"));
                    }
                }
                new += &updated;
            }
            self.write(&file, &old, &new)?;
        }
        let mut rollouts = vec![];
        for d in ["sessions", "archived_sessions"] {
            rollout_files(&dir.join(d), &mut rollouts)?;
        }
        let mut count = 0;
        for file in rollouts {
            let head = BufReader::new(fs::File::open(&file)?)
                .lines()
                .next()
                .transpose()?
                .unwrap_or_default();
            if !serde_json::from_str::<Value>(&head).ok().is_some_and(|v| {
                v["type"] == "session_meta"
                    && v["payload"]["cwd"]
                        .as_str()
                        .and_then(|p| self.relocate(p))
                        .is_some()
            }) {
                continue;
            }
            count += 1;
            if self.dry {
                continue;
            }
            let input = fs::File::open(&file)?;
            let meta = input.metadata()?;
            let mut input = BufReader::new(input);
            let mut tmp =
                tempfile::NamedTempFile::new_in(file.parent().context("missing parent")?)?;
            let mut line = Vec::new();
            while input.read_until(b'\n', &mut line)? > 0 {
                if let Ok(mut entry) = serde_json::from_slice::<Value>(&line)
                    && matches!(
                        entry["type"].as_str(),
                        Some("turn_context" | "session_meta")
                    )
                    && self.deep(&mut entry["payload"])
                {
                    serde_json::to_writer(&mut tmp, &entry)?;
                    if line.ends_with(b"\n") {
                        tmp.write_all(b"\n")?;
                    }
                } else {
                    tmp.write_all(&line)?;
                }
                line.clear();
            }
            let current = fs::metadata(&file)?;
            ensure!(
                current.len() == meta.len() && current.modified()? == meta.modified()?,
                "Transcript changed during migration: {}",
                file.display()
            );
            tmp.as_file().set_permissions(meta.permissions())?;
            tmp.as_file().set_times(
                fs::FileTimes::new()
                    .set_accessed(meta.accessed()?)
                    .set_modified(meta.modified()?),
            )?;
            drop(input); // Windows does not replace an open file
            tmp.persist(&file)?;
        }
        if count > 0 {
            changes.push(format!("{count} session transcript(s)"))
        }
        for folder in [&dir, &dir.join("sqlite")] {
            for file in paths(folder)? {
                let name = file.file_name().unwrap().to_string_lossy();
                if !name
                    .strip_prefix("state_")
                    .and_then(|s| s.strip_suffix(".sqlite"))
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
                {
                    continue;
                }
                let count = self.sqlite(&file)?;
                if count > 0 {
                    changes.push(format!(
                        "{}: {count} thread(s)",
                        file.strip_prefix(&dir)?.display()
                    ));
                }
            }
        }
        Ok(())
    }
    fn sqlite(&self, file: &Path) -> Result<usize> {
        let mut db = Connection::open_with_flags(
            file,
            if self.dry {
                OpenFlags::SQLITE_OPEN_READ_ONLY
            } else {
                OpenFlags::SQLITE_OPEN_READ_WRITE
            },
        )?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        let tx = db.transaction_with_behavior(if self.dry {
            rusqlite::TransactionBehavior::Deferred
        } else {
            rusqlite::TransactionBehavior::Immediate
        })?;
        let columns = tx
            .prepare("PRAGMA table_info(threads)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !columns.iter().any(|v| v == "cwd") {
            return Ok(0);
        }
        let policy = columns.iter().any(|v| v == "sandbox_policy");
        let select = format!(
            "SELECT rowid, cwd, {} FROM threads",
            if policy { "sandbox_policy" } else { "NULL" }
        );
        let mut rows = vec![];
        let mut statement = tx.prepare(&select)?;
        let mut threads = statement.query([])?;
        while let Some(thread) = threads.next()? {
            let cwd = thread.get_ref(1)?.as_str().ok();
            if let Some(new) = cwd.and_then(|cwd| self.relocate(cwd)) {
                rows.push((
                    thread.get::<_, i64>(0)?,
                    new,
                    thread.get::<_, Option<String>>(2)?,
                ));
            }
        }
        drop(threads);
        drop(statement);
        if !self.dry {
            for (id, new, text) in &rows {
                if policy {
                    let next = text.clone().map(|s| {
                        if let Ok(mut v) = serde_json::from_str::<Value>(&s)
                            && self.deep(&mut v)
                        {
                            v.to_string()
                        } else {
                            s
                        }
                    });
                    tx.execute(
                        "UPDATE threads SET cwd=?1,sandbox_policy=?2 WHERE rowid=?3",
                        rusqlite::params![new, next, id],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE threads SET cwd=?1 WHERE rowid=?2",
                        rusqlite::params![new, id],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(rows.len())
    }
}
fn paths(dir: &Path) -> Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Ok(vec![]);
    }
    let mut list = fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    list.sort();
    Ok(list)
}
fn rollout_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for p in paths(dir)? {
        let ty = p.symlink_metadata()?.file_type();
        if ty.is_dir() {
            rollout_files(&p, out)?
        } else if ty.is_file()
            && p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("rollout-")
            && p.extension().is_some_and(|v| v == "jsonl")
        {
            out.push(p)
        }
    }
    Ok(())
}
pub fn migrate(from: &Path, to: &Path, dry: bool, out: &mut impl Write) -> Result<()> {
    let m = Migration {
        from: from.to_str().context("Agent path must be UTF-8")?,
        to: to.to_str().context("Agent path must be UTF-8")?,
        dry,
    };
    let mut any = false;
    for tool in ["claude", "codex"] {
        let mut changes = vec![];
        let result = if tool == "claude" {
            m.claude(&mut changes)
        } else {
            m.codex(&mut changes)
        };
        if let Err(e) = result {
            changes.push(format!("! {e}"))
        }
        if !changes.is_empty() {
            any = true;
            writeln!(out, "  {tool}")?;
            for c in changes {
                writeln!(out, "    {}", crate::output::printable(&c))?;
            }
        }
    }
    if !any {
        writeln!(out, "  no agent state recorded for this path")?;
    }
    Ok(())
}
