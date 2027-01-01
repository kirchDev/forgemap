//! Migration is explicit and recoverable. The old and new names must coexist
//! briefly so readers cannot fall through to a different configuration.
use super::*;
use sha2::{Digest, Sha256};
use std::io::{self, Read};
use struson::reader::{DuplicateNameDetection, JsonReader, JsonStreamReader, ReaderSettings};
use zunder_config::Config as _;

const JOURNAL: &str = ".forgemap-migration.json";

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    source: String,
    original: [u8; 32],
    toml: [u8; 32],
    hooks: bool,
    unsafe_keys: bool,
}

struct Plan {
    source: PathBuf,
    backup: PathBuf,
    target: PathBuf,
    record: Record,
    text: String,
}

/// Reject links, devices and unreadable files, including at the backup and
/// journal paths. A missing file is the only acceptable absence.
fn snapshot(path: &Path) -> Result<Option<Vec<u8>>> {
    match path.symlink_metadata() {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        meta => ensure!(
            meta?.is_file(),
            "Expected a plain file at {}",
            path.display()
        ),
    }
    let mut options = fs::OpenOptions::new();
    platform::plain_options(options.read(true));
    let mut file = options.open(path)?;
    ensure!(file.metadata()?.is_file(), "Not a regular file");
    let mut bytes = vec![];
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn exclusive(dir: &Path) -> Result<fs::File> {
    let lock = platform::lock_target(dir)?;
    lock.try_lock()
        .context("Another config change is in progress")?;
    Ok(lock)
}

pub(super) fn idle(dir: &Path) -> Result<()> {
    ensure!(
        matches!(dir.join(JOURNAL).symlink_metadata(), Err(err) if err.kind() == io::ErrorKind::NotFound),
        "Unfinished migration. Run forgemap config migrate --resume or --restore."
    );
    Ok(())
}

pub(super) fn edit_lock(dir: &Path) -> Result<fs::File> {
    let lock = exclusive(dir)?;
    idle(dir)?;
    Ok(lock)
}

// Keep the unchecked JSON decoder used by old callers out of the conversion.
fn unambiguous_json(bytes: &[u8]) -> Result<()> {
    let mut reader = JsonStreamReader::new_custom(
        bytes,
        ReaderSettings {
            duplicate_name_detection: DuplicateNameDetection::AllNames,
            max_nesting_depth: Some(127),
            ..Default::default()
        },
    );
    reader
        .skip_value()
        .and_then(|_| reader.consume_trailing_whitespace())
        .map_err(|_| anyhow::anyhow!("Invalid JSON or duplicate keys"))?;
    Ok(())
}

/// Reject unknown fields and enum values that an older decoder might ignore.
/// Field types and layout constraints are then checked by the normal loader.
fn check_fields(value: &Value, schema: &Value, root: &Value) -> Result<()> {
    let schema = match schema["$ref"].as_str() {
        Some(reference) => root
            .pointer(reference.trim_start_matches('#'))
            .context("Invalid schema reference")?,
        None => schema,
    };
    ensure!(!value.is_null(), "TOML cannot preserve null values");
    if let Some(choices) = schema["enum"].as_array() {
        ensure!(choices.contains(value), "Unsupported configuration value");
    }
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                let field = schema["properties"]
                    .get(key)
                    .unwrap_or(&schema["additionalProperties"]);
                ensure!(
                    field.is_object(),
                    "Unknown configuration field {}",
                    printable(key)
                );
                check_fields(value, field, root)?;
            }
        }
        Value::Array(values) => {
            for value in values {
                check_fields(value, &schema["items"], root)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn equivalent(source: &Path, target: &Path, bytes: &[u8], origin: Source) -> Result<String> {
    if source.extension().is_some_and(|ext| ext == "json") {
        unambiguous_json(bytes)?;
    }
    let raw = read(source, std::str::from_utf8(bytes)?)?;
    let schema = zunder_config::schema::<Config>();
    check_fields(&raw, schema.as_value(), schema.as_value())?;
    let before = Loaded::from_document(source, origin, &raw)?;
    let text = native::render(&raw)?;
    let converted = read(target, &text)?;
    let after = Loaded::from_document(target, origin, &converted)?;
    ensure!(
        raw == converted
            && serde_json::to_vec(&before.cfg)? == serde_json::to_vec(&after.cfg)?
            && before.root()? == after.root()?
            && before.cfg.forge_dirs(&before.dir)? == after.cfg.forge_dirs(&after.dir)?,
        "Conversion would change the effective configuration"
    );
    Ok(text)
}

fn stage(path: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("Missing parent")?)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

impl Plan {
    fn prepare(source: PathBuf, actual: &Path, bytes: &[u8], origin: Source) -> Result<Self> {
        let name = source
            .file_name()
            .and_then(|s| s.to_str())
            .context("Expected a UTF-8 config name")?;
        ensure!(
            matches!(
                source.extension().and_then(|s| s.to_str()),
                Some("yaml" | "yml" | "json")
            ),
            "Expected a YAML, YML or JSON config"
        );
        let target = source.with_extension("toml");
        let backup = source.with_added_extension("bak");
        let text = equivalent(&source, &target, bytes, origin)?;
        let record = Record {
            version: 1,
            source: name.to_owned(),
            original: digest(bytes),
            toml: digest(text.as_bytes()),
            hooks: native::user_value_at(&source, actual, "hooks"),
            unsafe_keys: native::user_value_at(&source, actual, "allowUnsafeKeys"),
        };
        let plan = Self {
            source,
            backup,
            target,
            record,
            text,
        };
        plan.check_names()?;
        Ok(plan)
    }

    fn dir(&self) -> &Path {
        self.source.parent().unwrap()
    }

    fn journal(&self) -> PathBuf {
        self.dir().join(JOURNAL)
    }

    fn check_names(&self) -> Result<()> {
        for name in Config::FILES {
            let path = self.dir().join(name);
            if path != self.source && path != self.target {
                ensure!(
                    matches!(path.symlink_metadata(), Err(err) if err.kind() == io::ErrorKind::NotFound),
                    "Multiple config files in {}",
                    self.dir().display()
                );
            }
        }
        Ok(())
    }

    fn check_trust(&self, actual: &Path) -> Result<()> {
        ensure!(
            self.record.hooks == native::user_value_at(&self.target, actual, "hooks")
                && self.record.unsafe_keys
                    == native::user_value_at(&self.target, actual, "allowUnsafeKeys"),
            "Migration would change which settings are trusted"
        );
        Ok(())
    }

    fn state(&self) -> Result<(bool, bool)> {
        self.check_names()?;
        let source = snapshot(&self.source)?;
        let backup = snapshot(&self.backup)?;
        let target = snapshot(&self.target)?;
        let moved = backup.is_some();
        let original = source
            .as_deref()
            .or(backup.as_deref())
            .context("Missing original config")?;
        ensure!(
            source.is_some() != moved
                && (!moved || target.is_some())
                && digest(original) == self.record.original
                && target
                    .as_deref()
                    .is_none_or(|bytes| bytes == self.text.as_bytes()),
            "Config or backup no longer matches the recorded migration"
        );
        let actual = if moved { &self.backup } else { &self.source };
        ensure!(
            native::user_value_at(&self.source, actual, "hooks") == self.record.hooks
                && native::user_value_at(&self.source, actual, "allowUnsafeKeys")
                    == self.record.unsafe_keys,
            "The original config's trust changed"
        );
        if target.is_some() {
            self.check_trust(&self.target)?;
        }
        ensure!(
            snapshot(&self.journal())?.as_deref()
                == Some(serde_json::to_vec(&self.record)?.as_slice()),
            "The migration record changed"
        );
        Ok((moved, target.is_some()))
    }

    fn start(&self) -> Result<()> {
        ensure!(
            snapshot(&self.backup)?.is_none() && snapshot(&self.target)?.is_none(),
            "Backup or TOML target already exists"
        );
        let record = serde_json::to_vec(&self.record)?;
        stage(&self.journal(), &record)?.persist_noclobber(self.journal())?;
        Ok(())
    }

    fn finish(&self, restore: bool) -> Result<()> {
        let (moved, published) = self.state()?;
        if restore {
            if moved {
                platform::rename_new(&self.backup, &self.source)?;
            }
            if published {
                self.state()?;
                fs::remove_file(&self.target)?;
            }
        } else {
            if !published {
                let staged = stage(&self.target, self.text.as_bytes())?;
                self.check_trust(staged.path())?;
                self.state()?;
                staged.persist_noclobber(&self.target)?;
            }
            if !moved {
                self.state()?;
                platform::rename_new(&self.source, &self.backup)?;
            }
        }
        ensure!(
            self.state()? == (!restore, !restore),
            "Migration did not reach its expected state"
        );
        fs::remove_file(self.journal())?;
        Ok(())
    }

    fn report(&self, args: &ArgMatches, status: &str) -> Result<()> {
        if crate::output::structured(args) {
            let mut value = json!({"status":status,"source":self.source,"target":self.target,"backup":self.backup});
            if status == "preview" {
                value["toml"] = self.text.clone().into();
            }
            crate::output::report(args, value)
        } else if status == "preview" {
            Ok(io::stdout().lock().write_all(self.text.as_bytes())?)
        } else {
            let path = if status == "applied" {
                &self.target
            } else {
                &self.source
            };
            Mark::Success.say(format!(
                "Config {status} at {}",
                printable(&path.to_string_lossy())
            ));
            Ok(())
        }
    }
}

fn selected(args: &ArgMatches) -> Option<&Path> {
    args.get_one::<PathBuf>("config").map(PathBuf::as_path)
}

fn recover(args: &ArgMatches) -> Result<()> {
    let cwd = env::current_dir()?;
    let explicit = selected(args)
        .map(Path::to_owned)
        .or_else(|| env::var_os("FORGEMAP_CONFIG").map(PathBuf::from));
    let dir = match &explicit {
        Some(path) => cwd
            .join(path)
            .parent()
            .context("Missing parent")?
            .to_owned(),
        None => {
            let mut found = None;
            for dir in cwd.ancestors().map(Path::to_owned).chain(global_dir().ok()) {
                if snapshot(&dir.join(JOURNAL))?.is_some() {
                    found = Some(dir);
                    break;
                }
                if discover(&dir)?.is_some() {
                    break;
                }
            }
            found.context("No recorded migration here. Select the original path with --config.")?
        }
    };
    let _lock = exclusive(&dir)?;
    let bytes = snapshot(&dir.join(JOURNAL))?.context("Migration record missing")?;
    let record: Record = serde_json::from_slice(&bytes)?;
    let source = dir.join(&record.source);
    // A project-controlled record must never choose a path outside the
    // selected directory, nor authorize moving an arbitrary named file.
    ensure!(
        source
            .file_name()
            .is_some_and(|s| s == record.source.as_str())
            && source.parent() == Some(dir.as_path())
            && match explicit {
                Some(p) => cwd.join(p) == source,
                None => Config::FILES.contains(&record.source.as_str()),
            },
        "Unexpected recovery source. Select the original path with --config."
    );
    let actual = if snapshot(&source)?.is_some() {
        source.clone()
    } else {
        source.with_added_extension("bak")
    };
    let bytes = snapshot(&actual)?.context("Missing original config")?;
    let plan = Plan::prepare(source, &actual, &bytes, Source::Flag)?;
    ensure!(
        plan.record == record,
        "Migration does not match the recorded files"
    );
    let restore = flag(args, "restore");
    plan.finish(restore)?;
    plan.report(args, if restore { "restored" } else { "applied" })
}

pub(super) fn run(args: &ArgMatches) -> Result<()> {
    if flag(args, "resume") || flag(args, "restore") {
        return recover(args);
    }
    let cwd = env::current_dir()?;
    let find = || Loaded::find(selected(args), &cwd)?.context("No config file found to migrate");
    let (origin, path) = find()?;
    let dir = path.parent().context("Missing parent")?;
    let apply = flag(args, "apply");
    let _lock = apply.then(|| edit_lock(dir)).transpose()?;
    let bytes = snapshot(&path)?.context("Missing config file")?;
    match path.extension().and_then(|s| s.to_str()) {
        Some("toml") => {
            Loaded::from_document(&path, origin, &read(&path, std::str::from_utf8(&bytes)?)?)?;
            Mark::Info.say("Config already uses TOML");
            return crate::output::result(args, json!({"status":"current","target":path}));
        }
        Some("yaml" | "yml" | "json") => {}
        _ => {
            read(&path, "")?;
            unreachable!()
        }
    }
    let plan = Plan::prepare(path.clone(), &path, &bytes, origin)?;
    if !apply {
        return plan.report(args, "preview");
    }
    ensure!(
        find()? == (origin, path.clone()) && snapshot(&path)?.as_ref() == Some(&bytes),
        "Config selection or content changed"
    );
    plan.start()?;
    plan.finish(false)?;
    plan.report(args, "applied")
}

#[test]
fn competing_edits_and_a_failed_publication_preserve_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("forgemap.config.yaml");
    fs::write(&source, "# keep this\nroot: .\n").unwrap();
    let bytes = snapshot(&source).unwrap().unwrap();
    let _claim = edit_lock(dir.path()).unwrap();
    assert!(edit_lock(dir.path()).is_err());
    let plan = Plan::prepare(source.clone(), &source, &bytes, Source::Ancestor).unwrap();
    plan.start().unwrap();
    fs::create_dir(&plan.target).unwrap();
    assert!(plan.finish(false).is_err());
    assert_eq!(snapshot(&source).unwrap().unwrap(), bytes);
    fs::remove_dir(&plan.target).unwrap();
    plan.finish(true).unwrap();
    assert_eq!(snapshot(&source).unwrap().unwrap(), bytes);
    assert!(!plan.journal().exists());
}
