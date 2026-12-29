use crate::{config::home, platform, update_files::open_plain};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{BufRead, BufReader, Seek, Write},
    path::{Path, PathBuf, is_separator},
};
use tempfile::{NamedTempFile, TempPath};
use toml_edit::Document;

fn plain(path: &Path) -> Result<fs::File> {
    open_plain(path, false)
        .with_context(|| format!("Cannot read a regular agent file at {}", path.display()))
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn directory(dir: &Path) -> Result<bool> {
    let Some(meta) = metadata(dir)? else {
        return Ok(false);
    };
    ensure!(
        meta.is_dir(),
        "Expected an agent directory without links at {}",
        dir.display()
    );
    Ok(true)
}

/// Stage replacements before changing any of an agent's files. Keep the originals
/// until the companion renames or index updates have succeeded.
struct Edit {
    path: PathBuf,
    old: fs::Metadata,
    new: TempPath,
}

impl Edit {
    fn preserve(new: NamedTempFile, old: &fs::Metadata) -> Result<TempPath> {
        new.as_file().set_times(
            fs::FileTimes::new()
                .set_accessed(old.accessed()?)
                .set_modified(old.modified()?),
        )?;
        new.as_file().set_permissions(old.permissions())?;
        Ok(new.into_temp_path())
    }

    fn transcript(path: &Path, old: fs::Metadata, new: NamedTempFile) -> Result<Self> {
        Ok(Self {
            path: path.to_owned(),
            new: Self::preserve(new, &old)?,
            old,
        })
    }
}

fn apply(edits: Vec<Edit>, finish: impl FnOnce() -> Result<()>) -> Result<()> {
    let mut originals = vec![];
    let result = (|| {
        for Edit { path, old, new } in edits {
            let mut backup = NamedTempFile::new_in(new.parent().context("missing parent")?)?;
            std::io::copy(&mut plain(&path)?, &mut backup)?;
            let backup = Edit::preserve(backup, &old)?;
            let current = path.symlink_metadata()?;
            ensure!(
                current.is_file()
                    && current.len() == old.len()
                    && current.modified()? == old.modified()?,
                "File changed while migrating {}",
                path.display()
            );
            new.persist(&path)?;
            originals.push((path, backup));
        }
        finish()
    })();
    if let Err(failure) = result {
        let mut warning = failure.to_string();
        for (path, backup) in originals.into_iter().rev() {
            if let Err(mut error) = backup.persist(&path) {
                error.path.disable_cleanup(true);
                warning += &format!(
                    ". Could not restore {}. Original saved at {}",
                    path.display(),
                    error.path.display()
                );
            }
        }
        anyhow::bail!(warning);
    }
    Ok(())
}

struct ClaudeLocation {
    cwd: String,
    newline: bool,
    damaged: bool,
}

fn claude_folder(path: &str) -> String {
    path.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

struct Rollout {
    path: PathBuf,
    id: Option<String>,
}

#[derive(Default)]
struct SettingsOwners {
    root_cwd: Option<PathBuf>,
    saw_unattributed: bool,
    last_foreign: bool,
}

// These releases persisted settings without a thread_id. A fork can have
// session_id == id too, so require a direct root throughout the whole file.
fn legacy_root_cwd(meta: &Value) -> Option<PathBuf> {
    const VERSIONS: [&str; 17] = [
        "0.144.0", "0.144.1", "0.144.2", "0.144.3", "0.144.4", "0.144.5", "0.144.6", "0.145.0",
        "0.146.0", "0.146.1", "0.147.0", "0.148.0", "0.149.0", "0.149.1", "0.150.0", "0.150.1",
        "0.151.0",
    ];
    let id = meta["id"].as_str()?;
    if !VERSIONS.contains(&meta["cli_version"].as_str()?)
        || meta["history_mode"] != "legacy"
        || meta["session_id"] != id
        || !matches!(meta["source"].as_str()?, "cli" | "vscode" | "exec")
        || !(meta["thread_source"].is_null() || meta["thread_source"] == "user")
        || [
            "forked_from_id",
            "forked_from_ordinal_exclusive",
            "parent_thread_id",
            "subagent_history_start_ordinal",
            "agent_path",
            "agent_role",
            "agent_type",
            "agent_nickname",
        ]
        .iter()
        .any(|key| !meta[*key].is_null())
    {
        return None;
    }
    Some(path_key(Path::new(meta["cwd"].as_str()?)))
}

const UNATTRIBUTED: &str = "Codex state left in place: ambiguous thread_settings_applied without thread_id (cannot verify a non-fork legacy session)";

#[derive(Default)]
struct Histories {
    legacy: BTreeMap<PathBuf, Rollout>,
    opaque: BTreeSet<PathBuf>,
    // Older indexes have only cwd. When paths are indexed, an identified
    // rollout missing from every local index can mean stale or managed state.
    indexed: Option<BTreeSet<PathBuf>>,
}

// SQLite can name the uncompressed rollout even when only its .zst file remains.
// Only compare the stored name. Never open a path taken from a database.
fn rollout_key(path: &Path) -> PathBuf {
    let mut key = platform::native(path.to_owned());
    if key.extension().is_some_and(|ext| ext == "zst") {
        key.set_extension("");
    }
    platform::folded(&key)
}

/// What follows `prefix` in a path that another program has recorded.
fn strip_name<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    let (start, rest) = path.split_at_checked(prefix.len())?;
    platform::same_name(start, prefix).then_some(rest)
}

fn path_key(path: &Path) -> PathBuf {
    platform::folded(&platform::native(path.to_owned()))
}

// Compare absolute paths as Codex resolves them, without looking up any
// directory named by the config or by the environment.
fn codex_key(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for part in path.components() {
        if part == std::path::Component::ParentDir && path.is_absolute() {
            resolved.pop();
        } else {
            resolved.push(part);
        }
    }
    path_key(&resolved)
}

// Expand only a leading ~ component. Like Codex, trim repetitions of the
// first separator, so a different separator still starts a rooted path.
fn sqlite_path(value: &str) -> Result<PathBuf> {
    let Some(rest) = value.strip_prefix('~') else {
        return Ok(value.into());
    };
    let suffix = match rest.chars().next() {
        None => "",
        Some(c) if is_separator(c) => rest.trim_start_matches(c),
        _ => return Ok(value.into()),
    };
    let base = home()?;
    ensure!(
        platform::homes()
            .iter()
            .all(|other| codex_key(other) == codex_key(&base)),
        "Codex state left in place: ambiguous home directory for sqlite_home"
    );
    Ok(base.join(suffix))
}

/// Codex resolves an explicit sqlite_home before CODEX_SQLITE_HOME. Only
/// return a path built from CODEX_HOME, never one supplied by a setting.
fn index_dir(dir: &Path, config: &toml_edit::Table) -> Result<PathBuf> {
    const UNKNOWN: &str = "Codex state left in place: cannot determine sqlite_home";
    let sqlite = dir.join("sqlite");
    let selected = if let Some(value) = config.get("sqlite_home") {
        let value = value
            .as_str()
            .filter(|s| !s.is_empty() && !s.contains('\0'))
            .context(UNKNOWN)?;
        Some(dir.join(sqlite_path(value)?))
    } else if let Some(value) = env::var_os("CODEX_SQLITE_HOME") {
        let path = value.to_str().context(UNKNOWN)?.trim();
        if path.is_empty() {
            None
        } else {
            // Codex resolves this against its session directory, which
            // need not be the directory where forgemap is running.
            let path = sqlite_path(path)?;
            ensure!(
                path.is_absolute(),
                "Codex state left in place: cannot determine sqlite_home from a relative CODEX_SQLITE_HOME"
            );
            Some(path)
        }
    } else {
        None
    };
    let Some(path) = selected else {
        // A linked sqlite directory may hide a separately managed index.
        directory(&sqlite)?;
        return Ok(dir.to_owned());
    };
    let key = codex_key(&path);
    [dir.to_owned(), sqlite]
        .into_iter()
        .find(|root| codex_key(root) == key)
        .context(
            "Codex state left in place: sqlite_home must be CODEX_HOME or its sqlite directory",
        )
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
    fn stage_text(&self, file: &Path, old: &str, new: &str, edits: &mut Vec<Edit>) -> Result<()> {
        if self.dry || old == new {
            return Ok(());
        }
        let mut tmp = NamedTempFile::new_in(file.parent().context("missing parent")?)?;
        let meta = file.symlink_metadata()?;
        ensure!(
            meta.is_file(),
            "Expected a regular agent configuration file"
        );
        tmp.as_file().set_permissions(meta.permissions())?;
        tmp.write_all(new.as_bytes())?;
        ensure!(
            std::io::read_to_string(plain(file)?)? == old,
            "File changed while migrating {}",
            file.display()
        );
        edits.push(Edit {
            path: file.to_owned(),
            old: meta,
            new: tmp.into_temp_path(),
        });
        Ok(())
    }
    // Claude's /cd appends a relocated record. The last such record wins over
    // the initial cwd. Only inspect top-level fields, never message or tool text.
    fn claude_location(input: &mut impl BufRead) -> Result<ClaudeLocation> {
        let mut cwd = None;
        let mut line = Vec::new();
        let mut newline = false;
        let mut damaged = false;
        let ambiguous = "Claude Code state left in place: ambiguous session metadata";
        while input.read_until(b'\n', &mut line)? > 0 {
            match serde_json::from_slice::<Value>(&line) {
                Ok(entry) if entry["type"] == "relocated" => {
                    if let Some(path) = entry["relocatedCwd"]
                        .as_str()
                        .filter(|v| Path::new(v).is_absolute())
                    {
                        cwd = Some(path.to_owned());
                    } else {
                        damaged = true;
                    }
                }
                Ok(entry) if cwd.is_none() => cwd = entry["cwd"].as_str().map(String::from),
                Ok(_) => {}
                Err(_) => damaged = true,
            }
            newline = line.ends_with(b"\n");
            line.clear();
        }
        let cwd = cwd
            .filter(|v| Path::new(v).is_absolute())
            .context(ambiguous)?;
        Ok(ClaudeLocation {
            cwd,
            newline,
            damaged,
        })
    }
    // None means there is no reliable owner. This is separate from failure
    // to stage a known session, which must abort the whole move.
    fn stage_claude_session(
        &self,
        file: &Path,
        projects: &Path,
        edits: &mut Vec<Edit>,
    ) -> Result<Option<bool>> {
        let Ok(input) = plain(file) else {
            return Ok(None);
        };
        let mut input = BufReader::new(input);
        let meta = input.get_ref().metadata()?;
        let Ok(location) = Self::claude_location(&mut input) else {
            return Ok(None);
        };
        let Some(next) = self.relocate(&location.cwd) else {
            return Ok((!location.damaged).then_some(false));
        };
        ensure!(
            !location.damaged,
            "Claude Code state left in place: ambiguous session metadata"
        );
        if !self.dry {
            // Keep the staging area outside folders that are about to be renamed.
            let mut tmp = NamedTempFile::new_in(projects)?;
            input.rewind()?;
            std::io::copy(&mut input, &mut tmp)?;
            if !location.newline {
                tmp.write_all(b"\n")?;
            }
            serde_json::to_writer(
                &mut tmp,
                &serde_json::json!({"type": "relocated", "relocatedCwd": next}),
            )?;
            tmp.write_all(b"\n")?;
            edits.push(Edit::transcript(file, meta, tmp)?);
        }
        Ok(Some(true))
    }
    fn claude(&self, changes: &mut Vec<String>) -> Result<()> {
        let custom = env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from);
        let root = custom
            .clone()
            .map_or_else(|| Ok(home()?.join(".claude")), anyhow::Ok)?;
        ensure!(
            root.is_absolute(),
            "CLAUDE_CONFIG_DIR must be an absolute directory"
        );
        let dir = root.join("projects");
        let fixed = custom
            .as_ref()
            .and_then(|_| env::var("CLAUDE_CODE_PROJECT_DIR_NAME").ok());
        let is_fixed = |name: &str| fixed.as_ref().is_some_and(|s| platform::same_name(name, s));
        let prefix = claude_folder(self.from);
        let new = claude_folder(self.to);
        let mut uncertain = vec![];
        let mut reports = vec![];
        let mut edits = vec![];
        let mut renames = vec![];
        let mut merged = vec![];
        let folders = if directory(&root)? {
            paths(&dir)?
        } else {
            vec![]
        };
        const MAX_ENCODED_LENGTH: usize = 200;
        let long = "Claude Code state left in place: path too long for a plain project folder name";
        ensure!(
            folders.is_empty() || prefix.len() <= MAX_ENCODED_LENGTH,
            long
        );
        for p in folders {
            let name = p.file_name().unwrap().to_string_lossy();
            let Some(suffix) = strip_name(&name, &prefix) else {
                continue;
            };
            // Connector downloads live beside the transcript folder under
            // a separate path-derived hash. Leave that mapping to Claude.
            if let Some((project, hash)) = suffix.split_once('.')
                && (project.is_empty() || project.starts_with('-'))
                && !hash.is_empty()
            {
                if p.symlink_metadata()?.is_dir()
                    && p.join("connector-downloads").symlink_metadata().is_ok()
                {
                    reports.push(format!(
                        "! left projects/{name}/connector-downloads in place"
                    ));
                }
                continue;
            }
            if !suffix.is_empty() && !suffix.starts_with('-') || is_fixed(&name) {
                continue;
            }
            let children = paths(&p)?;
            let mut owner = None;
            let mut unreadable = false;
            for entry in &children {
                if entry.extension().is_some_and(|v| v == "jsonl") {
                    let Some(ours) = self.stage_claude_session(entry, &dir, &mut edits)? else {
                        unreadable = true;
                        continue;
                    };
                    ensure!(
                        owner.replace(ours).is_none_or(|previous| previous == ours),
                        "Claude Code state left in place: ambiguous project folder {name}"
                    );
                }
            }
            if !owner.unwrap_or(suffix.is_empty()) {
                if unreadable {
                    reports.push(format!("! left projects/{name} in place: unknown checkout"));
                    uncertain.push(name.into_owned());
                }
                continue;
            }
            ensure!(
                !unreadable,
                "Claude Code state left in place: ambiguous session in projects/{name}"
            );
            let target = format!("{new}{suffix}");
            ensure!(
                name.len() <= MAX_ENCODED_LENGTH && target.len() <= MAX_ENCODED_LENGTH,
                long
            );
            ensure!(
                !is_fixed(&target),
                "Claude Code state left in place: fixed project folder {target}"
            );
            reports.push(format!("projects/{name} → projects/{target}"));
            if platform::same_name(&target, &name) {
                continue;
            }
            let dst = dir.join(target);
            if directory(&dst)? {
                // "new/other" and "new-other" can encode to the same folder.
                for entry in paths(&dst)? {
                    if entry.extension().is_some_and(|ext| ext == "jsonl") {
                        let location = Self::claude_location(&mut BufReader::new(plain(&entry)?))?;
                        ensure!(
                            !location.damaged
                                && path_key(Path::new(&location.cwd))
                                    .starts_with(path_key(Path::new(self.to))),
                            "Claude Code state left in place: ambiguous destination {}",
                            dst.display()
                        );
                    }
                }
                for child in children {
                    let to = dst.join(child.file_name().unwrap());
                    if metadata(&to)?.is_some() {
                        ensure!(
                            !child.extension().is_some_and(|v| v == "jsonl")
                                && !child.symlink_metadata()?.is_dir(),
                            "Claude Code state left in place: {} exists too",
                            to.display()
                        );
                        reports.push(format!("! kept {}", child.display()));
                    } else {
                        renames.push((child, to));
                    }
                }
                merged.push(p);
            } else {
                renames.push((p, dst));
            }
        }
        let file = custom.map_or_else(home, Ok)?.join(".claude.json");
        if metadata(&file)?.is_some() {
            self.claude_config(&file, &uncertain, &mut reports, &mut edits)?;
        }
        if !reports.is_empty() && root.join("history.jsonl").symlink_metadata().is_ok() {
            reports
                .push("! history.jsonl keeps the original project paths for prompt recall".into());
        }
        if !self.dry {
            apply(edits, || {
                for (i, (from, to)) in renames.iter().enumerate() {
                    if let Err(e) = platform::rename_new(from, to) {
                        let mut warning =
                            format!("Cannot move {} to {}: {e}", from.display(), to.display());
                        for (old, new) in renames[..i].iter().rev() {
                            if let Err(e) = platform::rename_new(new, old) {
                                warning += &format!(
                                    ". Cannot restore {} from {}: {e}",
                                    old.display(),
                                    new.display()
                                );
                            }
                        }
                        anyhow::bail!(warning);
                    }
                }
                Ok(())
            })?;
            for folder in merged {
                // A collision can leave unrelated files in the original folder.
                let _ = fs::remove_dir(folder);
            }
        }
        changes.extend(reports);
        Ok(())
    }
    fn claude_config(
        &self,
        file: &Path,
        uncertain: &[String],
        changes: &mut Vec<String>,
        edits: &mut Vec<Edit>,
    ) -> Result<()> {
        let text = std::io::read_to_string(plain(file)?)?;
        let mut state: Value = serde_json::from_str(&text)
            .context("Claude Code state left in place: cannot parse .claude.json")?;
        // A path in the configuration may identify a folder even when its
        // transcripts alone could not distinguish a worktree from a sibling.
        let check = |path: &str| -> Result<()> {
            if !uncertain.is_empty() && self.relocate(path).is_some() {
                let folder = claude_folder(path);
                ensure!(
                    !uncertain
                        .iter()
                        .any(|name| platform::same_name(name, &folder)),
                    "Claude Code state left in place: ambiguous project folder {folder}"
                );
            }
            Ok(())
        };
        let mut dirty = false;
        if let Some(projects) = state["projects"].as_object_mut() {
            for k in projects.keys().cloned().collect::<Vec<_>>() {
                if let Some(next) = self.relocate(&k) {
                    check(&k)?;
                    if projects.keys().any(|other| {
                        other != &k && path_key(Path::new(other)) == path_key(Path::new(&next))
                    }) {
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
                if let Some(entries) = v.as_array() {
                    for path in entries.iter().filter_map(Value::as_str) {
                        check(path)?;
                    }
                }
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
            self.stage_text(
                file,
                &text,
                &(serde_json::to_string_pretty(&state)?
                    + if text.ends_with('\n') { "\n" } else { "" }),
                edits,
            )?;
        }
        Ok(())
    }
    fn histories(&self, dir: &Path) -> Result<Histories> {
        let mut files = vec![];
        for d in ["sessions", "archived_sessions"] {
            rollout_files(&dir.join(d), &mut files)?;
        }
        let mut histories = Histories::default();
        let mut ids = BTreeSet::new();
        for file in files {
            let key = rollout_key(&file);
            if file.extension().is_some_and(|ext| ext == "zst") {
                histories.opaque.insert(key);
                continue;
            }
            let mut line = Vec::new();
            BufReader::new(plain(&file)?).read_until(b'\n', &mut line)?;
            let head = serde_json::from_slice::<Value>(&line).unwrap_or_default();
            let meta = &head["payload"];
            let Some(cwd) = meta["cwd"]
                .as_str()
                .filter(|_| head["type"] == "session_meta")
            else {
                histories.opaque.insert(key);
                continue;
            };
            if self.relocate(cwd).is_none() {
                continue;
            }
            // Paginated histories and their forks refer to byte offsets in these files.
            ensure!(
                (meta.get("history_mode").is_none() || meta["history_mode"] == "legacy")
                    && meta["history_base"].is_null()
                    && head["ordinal"].is_null(),
                "Codex state left in place: paginated or unknown history uses linked records"
            );
            let id = meta["id"].as_str().map(String::from);
            if let Some(id) = &id {
                ensure!(
                    !id.is_empty() && ids.insert(id.clone()),
                    "Codex state left in place: ambiguous thread ID"
                );
            }
            histories.legacy.insert(key, Rollout { path: file, id });
        }
        Ok(histories)
    }
    // Legacy metadata updates append another session_meta. Forks can also
    // contain the parent's metadata and settings. Only edit the owner's records.
    fn codex_entry(
        &self,
        entry: &mut Value,
        rollout: &Rollout,
        first: bool,
        owners: &mut SettingsOwners,
    ) -> Result<bool> {
        ensure!(
            entry["ordinal"].is_null(),
            "Codex state left in place: paginated history has record positions"
        );
        let ambiguous = "Codex state left in place: ambiguous session metadata";
        let payload = if first || entry["type"] == "session_meta" {
            let meta = &entry["payload"];
            if first {
                owners.root_cwd = legacy_root_cwd(meta);
            } else {
                let id = meta["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .context(ambiguous)?;
                if id != rollout.id.as_deref().context(ambiguous)? {
                    owners.root_cwd = None;
                    return Ok(false);
                }
                if owners.root_cwd != legacy_root_cwd(meta) {
                    owners.root_cwd = None;
                }
            }
            ensure!(
                entry["type"] == "session_meta"
                    && meta["id"].as_str() == rollout.id.as_deref()
                    && meta["cwd"]
                        .as_str()
                        .and_then(|p| self.relocate(p))
                        .is_some()
                    && (meta.get("history_mode").is_none() || meta["history_mode"] == "legacy")
                    && meta["history_base"].is_null(),
                ambiguous
            );
            &mut entry["payload"]
        } else {
            match entry["type"].as_str() {
                Some("turn_context") => &mut entry["payload"],
                Some("event_msg") if entry["payload"]["type"] == "thread_settings_applied" => {
                    if entry["payload"].get("thread_id").is_none() {
                        let settings = &mut entry["payload"]["thread_settings"];
                        let cwd = settings["cwd"].as_str().context(UNATTRIBUTED)?;
                        ensure!(
                            owners.root_cwd.as_ref() == Some(&path_key(Path::new(cwd)))
                                && settings["permission_profile"].is_object(),
                            UNATTRIBUTED
                        );
                        // Never assign an owner or transfer grants from an unattributed profile.
                        owners.saw_unattributed = true;
                        settings["cwd"] = Value::String(self.relocate(cwd).context(UNATTRIBUTED)?);
                        return Ok(true);
                    }
                    let id = entry["payload"]["thread_id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .context("Codex state left in place: invalid thread_id in thread_settings_applied")?;
                    owners.last_foreign = id != rollout.id.as_deref().context(ambiguous)?;
                    if owners.last_foreign {
                        owners.root_cwd = None;
                        return Ok(false);
                    }
                    let settings = &mut entry["payload"]["thread_settings"];
                    ensure!(
                        settings["cwd"]
                            .as_str()
                            .and_then(|p| self.relocate(p))
                            .is_some(),
                        ambiguous
                    );
                    settings
                }
                _ => return Ok(false),
            }
        };
        // Instructions, messages and tool definitions can contain the same text.
        let mut changed = false;
        for key in [
            "cwd",
            "roots",
            "runtime_workspace_roots",
            "sandbox_policy",
            "file_system_sandbox_policy",
            "permission_profile",
        ] {
            if let Some(paths) = payload.get_mut(key) {
                changed |= self.deep(paths);
            }
        }
        Ok(changed)
    }

    fn stage_rollout(&self, rollout: &Rollout, edits: &mut Vec<Edit>) -> Result<()> {
        let file = &rollout.path;
        let input = plain(file)?;
        let meta = input.metadata()?;
        let mut input = BufReader::new(input);
        let mut tmp = (!self.dry)
            .then(|| NamedTempFile::new_in(file.parent().unwrap()))
            .transpose()?;
        let mut first = true;
        let mut owners = SettingsOwners::default();
        let mut line = Vec::new();
        while input.read_until(b'\n', &mut line)? > 0 {
            let mut entry = serde_json::from_slice::<Value>(&line)
                .context("Codex state left in place: unreadable session record")?;
            let changed = self.codex_entry(&mut entry, rollout, first, &mut owners)?;
            if let Some(out) = &mut tmp {
                if changed {
                    serde_json::to_writer(&mut *out, &entry)?;
                    if line.ends_with(b"\n") {
                        out.write_all(b"\n")?;
                    }
                } else {
                    out.write_all(&line)?;
                }
            }
            first = false;
            line.clear();
        }
        ensure!(
            !first,
            "Codex state left in place: session transcript became empty"
        );
        ensure!(
            !owners.saw_unattributed || owners.root_cwd.is_some(),
            UNATTRIBUTED
        );
        // Codex rebuilds the index from the last settings even when they
        // belong to a parent. A later turn_context does not override them.
        ensure!(
            !owners.last_foreign,
            "Codex state left in place: last thread_settings_applied belongs to another thread and could reset the index"
        );
        if let Some(tmp) = tmp {
            edits.push(Edit::transcript(file, meta, tmp)?);
        }
        Ok(())
    }
    // Keep every matching state index in the same SQLite transaction. Only
    // names generated here enter SQL. File names are bound as parameters.
    fn open_indexes(&self, folder: &Path) -> Result<(Connection, Vec<(PathBuf, String)>)> {
        let flags = OpenFlags::SQLITE_OPEN_NOFOLLOW
            | OpenFlags::SQLITE_OPEN_URI
            | if self.dry {
                OpenFlags::SQLITE_OPEN_READ_ONLY
            } else {
                OpenFlags::SQLITE_OPEN_READ_WRITE
            };
        let mut connection: Option<Connection> = None;
        let mut indexes = vec![];
        for file in paths(folder)? {
            let name = file.file_name().unwrap().to_string_lossy();
            if !name
                .strip_prefix("state_")
                .and_then(|s| s.strip_suffix(".sqlite"))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
            {
                continue;
            }
            ensure!(
                file.symlink_metadata()?.is_file(),
                "Expected a regular Codex index"
            );
            // Even a read-only WAL connection can create -shm and -wal files.
            // Preview a closed index as immutable, never ignore a live journal.
            for ext in ["sqlite-wal", "sqlite-journal", "sqlite-shm"] {
                let sidecar = file.with_extension(ext);
                if let Some(meta) = metadata(&sidecar)? {
                    ensure!(
                        meta.is_file() && (ext == "sqlite-shm" || meta.len() == 0),
                        "Codex state left in place: close Codex before moving an index with a live SQLite journal"
                    );
                }
            }
            let mut uri = url::Url::from_file_path(&file)
                .ok()
                .context("Cannot locate Codex index")?;
            uri.set_query(Some(if self.dry {
                "mode=ro&immutable=1"
            } else {
                "mode=rw"
            }));
            let schema = if let Some(db) = &connection {
                let schema = format!("state{}", indexes.len());
                db.execute("ATTACH DATABASE ?1 AS ?2", [uri.as_str(), &schema])?;
                schema
            } else {
                let db = Connection::open_with_flags(uri.as_str(), flags)?;
                db.busy_timeout(std::time::Duration::from_secs(5))?;
                connection = Some(db);
                "main".to_owned()
            };
            indexes.push((file, schema));
        }
        Ok((
            connection.map_or_else(Connection::open_in_memory, Ok)?,
            indexes,
        ))
    }
    fn codex_projects(&self, config: &Document<&str>, reports: &mut Vec<String>) -> Result<String> {
        const INVALID: &str = "Codex state left in place: unsupported projects in config.toml";
        const UNSAFE: &str = "Codex state left in place: cannot verify project keys in config.toml";
        let mut new = config.raw().to_owned();
        let Some(projects) = config.get("projects") else {
            return Ok(new);
        };
        let projects = projects.as_table_like().context(INVALID)?;
        let mut paths = BTreeMap::new();
        for (path, entry) in projects.iter() {
            let project = entry.as_table_like().context(INVALID)?;
            if let Some(level) = project.get("trust_level") {
                ensure!(
                    matches!(level.as_str(), Some("trusted" | "untrusted")),
                    INVALID
                );
            }
            *paths.entry(codex_key(Path::new(path))).or_insert(0) += 1;
        }

        let mut moves = vec![];
        let mut edits = vec![];
        for (path, _) in projects.iter() {
            let Some(next) = self.relocate(path) else {
                continue;
            };
            if path == next {
                continue;
            }
            let span = projects
                .key(path)
                .and_then(toml_edit::Key::span)
                .context(UNSAFE)?;
            let key = &config.raw()[span.clone()];
            // A JSON string is a TOML basic key once DEL is escaped too.
            let quoted = serde_json::to_string(&next)?.replace('\u{7f}', "\\u007f");
            let source = codex_key(Path::new(path));
            let target = codex_key(Path::new(&next));
            if source != target && paths.contains_key(&target) {
                reports.push(format!(
                    "! kept config.toml [projects.{key}]: {quoted} exists too"
                ));
            } else if paths[&source] > 1 || !source.starts_with(codex_key(Path::new(self.from))) {
                reports.push(format!(
                    "! kept config.toml [projects.{key}]: ambiguous project path"
                ));
            } else {
                reports.push(format!("config.toml [projects.{key}] → {quoted}"));
                edits.push((span, quoted.clone()));
                moves.push((path, next, quoted));
            }
        }

        // A logical project can occur in several dotted keys or subtable
        // headers. Each parse exposes one span per key. Replace only those
        // bytes and check the new document before touching any Codex state.
        while !edits.is_empty() {
            edits.sort_unstable_by_key(|(span, _)| std::cmp::Reverse(span.start));
            for (span, quoted) in edits.drain(..) {
                new.replace_range(span, &quoted);
            }
            let updated = Document::parse(&new).context(UNSAFE)?;
            let table = updated
                .get("projects")
                .and_then(toml_edit::Item::as_table_like)
                .context(UNSAFE)?;
            for (path, next, quoted) in &moves {
                ensure!(table.contains_key(next), UNSAFE);
                if let Some(key) = table.key(path) {
                    edits.push((key.span().context(UNSAFE)?, quoted.clone()));
                }
            }
        }
        Ok(new)
    }

    fn codex(&self, changes: &mut Vec<String>) -> Result<()> {
        let dir = env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .map_or_else(|| Ok(home()?.join(".codex")), anyhow::Ok)?;
        ensure!(
            dir.is_absolute(),
            "CODEX_HOME must be an absolute directory"
        );
        if !directory(&dir)? {
            return Ok(());
        }
        let config = dir.join("config.toml");
        let old = if metadata(&config)?.is_some() {
            std::io::read_to_string(plain(&config)?)?
        } else {
            String::new()
        };
        let document = Document::parse(old.as_str())
            .context("Codex state left in place: cannot parse config.toml")?;
        let folder = index_dir(&dir, &document)?;
        let mut reports = vec![];
        let new = self.codex_projects(&document, &mut reports)?;
        let mut histories = self.histories(&dir)?;
        let (mut db, indexes) = self.open_indexes(&folder)?;
        let tx = db.transaction_with_behavior(if self.dry {
            rusqlite::TransactionBehavior::Deferred
        } else {
            rusqlite::TransactionBehavior::Immediate
        })?;
        for (file, schema) in indexes {
            let count = self.sqlite(&tx, &schema, &mut histories)?;
            let roots = self.project_roots(&tx, &schema)?;
            let name = file.strip_prefix(&dir)?.display();
            if count > 0 {
                reports.push(format!("{name}: {count} thread(s)"));
            }
            if roots > 0 {
                reports.push(format!("{name}: {roots} project root(s)"));
            }
        }
        ensure!(
            histories.opaque.is_empty(),
            "Codex state left in place: compressed or unreadable history cannot be assigned to a checkout"
        );
        let mut edits = vec![];
        for (key, rollout) in &histories.legacy {
            self.stage_rollout(rollout, &mut edits)
                .map_err(|error| anyhow::anyhow!("{}: {error}", rollout.path.display()))?;
            if let Some(indexed) = &histories.indexed {
                ensure!(
                    rollout.id.is_none() || indexed.contains(key),
                    "Codex state left in place: thread missing from the local index, check sqlite_home"
                );
            }
        }
        self.stage_text(&config, &old, &new, &mut edits)?;
        apply(edits, || Ok(tx.commit()?))?;
        let count = histories.legacy.len();
        if count > 0 {
            changes.push(format!("{count} session transcript(s)"))
        }
        if self.dry && (count > 0 || !reports.is_empty()) {
            reports.push("! Cannot detect a managed sqlite_home. If your administrator sets it, omit --agents.".into());
        }
        changes.extend(reports);
        Ok(())
    }
    // Codex stores ordered project roots independently of the threads' cwd.
    // Use their existing keys and reject duplicate roots within one project.
    fn project_roots(&self, tx: &Transaction<'_>, schema: &str) -> Result<usize> {
        let kind: Option<String> = tx
            .query_row(
                &format!("SELECT type FROM {schema}.sqlite_schema WHERE name='project_roots'"),
                [],
                |r| r.get(0),
            )
            .optional()?;
        let Some(kind) = kind else { return Ok(0) };
        let unknown = "Codex state left in place: unknown project_roots index format";
        ensure!(kind == "table", unknown);
        let mut select = tx
            .prepare(&format!(
                "SELECT project_id, position, path FROM {schema}.project_roots"
            ))
            .context(unknown)?;
        let mut roots = select.query([])?;
        let mut seen = BTreeSet::new();
        let mut updates = vec![];
        while let Some(row) = roots.next()? {
            let project = row.get::<_, String>(0).context(unknown)?;
            let position = row.get::<_, i64>(1).context(unknown)?;
            let path = row.get::<_, String>(2).context(unknown)?;
            ensure!(
                !project.is_empty() && Path::new(&path).is_absolute(),
                unknown
            );
            let next = self.relocate(&path);
            let key = path_key(Path::new(next.as_deref().unwrap_or(&path)));
            ensure!(
                seen.insert((project.clone(), key)),
                "Codex state left in place: duplicate project root"
            );
            if let Some(next) = next {
                updates.push((next, project, position));
            }
        }
        if !self.dry && !updates.is_empty() {
            let mut update = tx.prepare(&format!(
                "UPDATE {schema}.project_roots SET path=?1 WHERE project_id=?2 AND position=?3"
            ))?;
            for (next, project, position) in &updates {
                ensure!(update.execute((next, project, position))? == 1, unknown);
            }
        }
        Ok(updates.len())
    }
    fn sqlite(
        &self,
        tx: &Transaction<'_>,
        schema: &str,
        histories: &mut Histories,
    ) -> Result<usize> {
        let columns = tx
            .prepare(&format!("PRAGMA {schema}.table_info(threads)"))?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !columns.iter().any(|v| v == "cwd") {
            return Ok(0);
        }
        let column = |name| {
            if columns.iter().any(|c| c == name) {
                name
            } else {
                "NULL"
            }
        };
        let policy = column("sandbox_policy") != "NULL";
        if column("rollout_path") != "NULL" {
            histories.indexed.get_or_insert_default();
        }
        let select = format!(
            "SELECT rowid, cwd, {}, {}, {}, {} FROM {schema}.threads",
            column("sandbox_policy"),
            column("history_mode"),
            column("rollout_path"),
            column("id")
        );
        let mut rows = vec![];
        let mut statement = tx.prepare(&select)?;
        let mut threads = statement.query([])?;
        while let Some(thread) = threads.next()? {
            let cwd = thread.get_ref(1)?.as_str().ok();
            let key = thread
                .get_ref(4)?
                .as_str()
                .ok()
                .map(|p| rollout_key(Path::new(p)));
            if let Some(new) = cwd.and_then(|cwd| self.relocate(cwd)) {
                ensure!(
                    column("history_mode") == "NULL"
                        || thread.get_ref(3)?.as_str().ok() == Some("legacy"),
                    "Codex state left in place: paginated or unknown thread index entry"
                );
                if column("rollout_path") != "NULL" {
                    let key = key.context(
                        "Codex state left in place: ambiguous thread without a rollout path",
                    )?;
                    let rollout = histories.legacy.get(&key)
                        .filter(|_| !histories.opaque.contains(&key))
                        .context("Codex state left in place: compressed, missing or conflicting session transcript")?;
                    if let Some(id) = &rollout.id
                        && column("id") != "NULL"
                    {
                        ensure!(
                            thread.get_ref(5)?.as_str().ok() == Some(id),
                            "Codex state left in place: ambiguous thread ID"
                        );
                    }
                    histories.indexed.get_or_insert_default().insert(key);
                }
                rows.push((
                    thread.get::<_, i64>(0)?,
                    new,
                    thread.get::<_, Option<String>>(2)?,
                ));
            } else if let Some(key) = key {
                ensure!(
                    !histories.legacy.contains_key(&key),
                    "Codex state left in place: thread and transcript disagree on the checkout"
                );
                if cwd.is_some_and(|p| Path::new(p).is_absolute()) {
                    histories.opaque.remove(&key);
                }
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
                        &format!(
                            "UPDATE {schema}.threads SET cwd=?1,sandbox_policy=?2 WHERE rowid=?3"
                        ),
                        rusqlite::params![new, next, id],
                    )?;
                } else {
                    tx.execute(
                        &format!("UPDATE {schema}.threads SET cwd=?1 WHERE rowid=?2"),
                        rusqlite::params![new, id],
                    )?;
                }
            }
        }
        Ok(rows.len())
    }
}
fn paths(dir: &Path) -> Result<Vec<PathBuf>> {
    if !directory(dir)? {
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
        ensure!(
            !ty.is_symlink(),
            "Codex state left in place: link in the session directory"
        );
        if ty.is_dir() {
            rollout_files(&p, out)?
        } else if ty.is_file()
            && p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("rollout-")
            && (p.extension().is_some_and(|v| v == "jsonl")
                || p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .ends_with(".jsonl.zst"))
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
