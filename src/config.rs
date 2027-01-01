use crate::{
    color::{self, Mark},
    output::printable,
    platform,
};
use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use schemars::JsonSchema;
use zunder_config::{Loader, Source};

#[path = "config_migrate.rs"]
mod migration;
#[path = "config_toml.rs"]
mod native;

use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{IsTerminal, Write},
    num::NonZeroUsize,
    path::{Component, Path, PathBuf},
    str::FromStr,
};

pub type Profile = BTreeMap<String, String>;

#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "Value")]
#[schemars(!try_from)]
pub enum T3Code {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(untagged)]
    Enabled(bool),
}

impl TryFrom<Value> for T3Code {
    type Error = &'static str;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        match value {
            Value::String(s) if s == "auto" => Ok(Self::Auto),
            Value::Bool(enabled) => Ok(Self::Enabled(enabled)),
            _ => Err("integrations.t3code must be auto, true or false"),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Integrations {
    /// Register checkouts with local T3 Code. Use true to warn when unavailable or false to disable all T3 calls.
    #[schemars(schema_with = "native::t3_schema")]
    pub t3code: T3Code,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "worktrees", transform = native::object)]
pub struct Worktrees {
    #[schemars(extend("minLength" = 1))]
    pub dir: PathBuf,
}

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SyncConfig {
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "sync_concurrency"
    )]
    /// Default number of parallel sync workers (default: 4).
    #[schemars(with = "NonZeroUsize")]
    pub concurrency: Option<NonZeroUsize>,
}

fn sync_concurrency<'de, D: serde::Deserializer<'de>>(
    value: D,
) -> Result<Option<NonZeroUsize>, D::Error> {
    NonZeroUsize::deserialize(value).map(Some)
}

/// A program to run in every new checkout from this host. A misspelled `namespace`
/// must not widen the hook to the whole host, so unknown keys are errors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "hook", transform = native::object)]
pub struct Hook {
    /// Real host of origin, not a forge or SSH alias.
    #[schemars(extend("pattern" = "^[^/@]+$"))]
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Limit the hook to this owner or group path and everything below it.
    #[schemars(extend("pattern" = "^[^/]+(/[^/]+)*$"))]
    pub namespace: Option<String>,
    /// Program and its arguments, run without a shell in the new checkout.
    #[schemars(length(min = 1))]
    pub run: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "namespace", transform = native::object)]
pub struct Namespace {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktrees: Option<Worktrees>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "forge", transform = native::object)]
pub struct Forge {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktrees: Option<Worktrees>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub namespaces: BTreeMap<String, Namespace>,
    #[serde(rename = "type")]
    /// gitea needs Gitea 28 or newer and its CLI gt. codeberg is reserved for future use.
    #[schemars(extend("enum" = ["github", "gitlab", "git", "azure-devops", "gitea", "codeberg"]))]
    pub kind: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Explicit SSH host aliases for this forge.
    #[schemars(extend("items" = {"type":"string","pattern":"^[a-zA-Z0-9._][a-zA-Z0-9._-]*$"}))]
    pub aliases: Vec<String>,
    /// Overrides the global root for this forge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<PathBuf>,
    pub dir: String,
    #[serde(rename = "webBase", skip_serializing_if = "Option::is_none")]
    /// HTTPS base URL for opening a plain Git forge in a browser.
    #[schemars(extend("format" = "uri", "pattern" = "^https://"))]
    pub web_base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("enum" = ["ssh", "https"]))]
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[schemars(extend("default" = false))]
    pub mirror: bool,
}
pub fn parse_web_base(value: &str) -> Result<url::Url> {
    let url = url::Url::parse(value).context("Invalid HTTPS endpoint")?;
    ensure!(
        url.scheme() == "https"
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Expected an HTTPS web endpoint without credentials, query, or fragment"
    );
    Ok(url)
}

pub const AZURE_HOST: &str = "dev.azure.com";
pub const AZURE_SSH_HOST: &str = "ssh.dev.azure.com";
const BITBUCKET_HOST: &str = "bitbucket.org";
pub const BITBUCKET_SSH_HOST: &str = "ssh.bitbucket.org";

/// Both Bitbucket Cloud hosts serve the same repositories. Other hosts stay as they are.
pub fn bitbucket_host(host: &str) -> &str {
    if host.eq_ignore_ascii_case(BITBUCKET_SSH_HOST) {
        BITBUCKET_HOST
    } else {
        host
    }
}

impl Forge {
    pub fn case_insensitive_slugs(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "github" | "gitlab" | "gitea" | "azure-devops"
        )
    }
    pub fn is_azure(&self) -> bool {
        self.kind == "azure-devops"
    }
    /// Whether plain Git clones from this forge, without a forge CLI.
    pub fn uses_git(&self) -> bool {
        self.kind == "git" || self.is_azure()
    }
    pub fn ssh_host(&self) -> &str {
        let host = self.host.split(':').next().unwrap();
        if self.is_azure() {
            AZURE_SSH_HOST
        } else if self.kind == "git" && host.eq_ignore_ascii_case(BITBUCKET_HOST) {
            BITBUCKET_SSH_HOST
        } else {
            host
        }
    }
    /// Whether the config of this forge contains `ssh.bitbucket.org`.
    pub fn names_bitbucket_ssh(&self) -> bool {
        std::iter::once(&self.host)
            .chain(&self.aliases)
            .any(|host| host.eq_ignore_ascii_case(BITBUCKET_SSH_HOST))
    }
    pub fn profile_names(&self) -> impl Iterator<Item = &String> {
        self.profile.iter().chain(
            self.namespaces
                .values()
                .filter_map(|ns| ns.profile.as_ref()),
        )
    }
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", default)]
#[schemars(title = "forgemap configuration", transform = native::schema)]
pub struct Config {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(extend("propertyNames" = {"pattern":"^[a-zA-Z0-9._-]+$"}))]
    pub profiles: BTreeMap<String, Profile>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    /// Exact Git key and value pairs authorized in the user-level config.
    pub allow_unsafe_keys: Profile,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    /// Programs to run in new checkouts in this order. Only the user-level file can authorize them.
    pub hooks: Vec<Hook>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktrees: Option<Worktrees>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync: Option<SyncConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integrations: Option<Integrations>,
    /// Base directory for cloned repositories.
    pub root: PathBuf,
    /// Forge alias used for unqualified slugs.
    pub default_forge: String,
    pub forges: IndexMap<String, Forge>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("enum" = ["ssh", "https"]))]
    pub protocol: Option<String>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            worktrees: None,
            sync: None,
            integrations: None,
            profiles: BTreeMap::new(),
            allow_unsafe_keys: Profile::new(),
            hooks: Vec::new(),
            root: ".".into(),
            default_forge: "github".into(),
            protocol: None,
            forges: IndexMap::from([(
                "github".into(),
                Forge {
                    kind: "github".into(),
                    host: "github.com".into(),
                    dir: "comGithub".into(),
                    ..Forge::default()
                },
            )]),
        }
    }
}
/// Resolve symbolic links, also those that lead to a missing place.
pub fn physical(path: &Path) -> PathBuf {
    let plain = platform::without_parents(path);
    platform::canonicalize(&plain).unwrap_or_else(|_| walk(path, &[], |_, _| ()))
}

/// Two forge keys with their directories.
struct Overlap<'a>([(&'a str, PathBuf); 2]);

impl std::fmt::Display for Overlap<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let [(a, first), (b, second)] = &self.0;
        write!(
            f,
            "Directories of forges {a} and {b} overlap: {} and {}",
            first.display(),
            second.display()
        )
    }
}

fn overlap(a: &Path, b: &Path) -> bool {
    let (a, b) = (platform::folded(a), platform::folded(b));
    a.starts_with(&b) || b.starts_with(&a)
}

impl Config {
    /// The SSH host of a Bitbucket Cloud forge, unless the config already assigns it.
    pub fn implied_ssh_host(&self, forge: &Forge) -> Option<&'static str> {
        (forge.ssh_host() == BITBUCKET_SSH_HOST
            && !self.forges.values().any(Forge::names_bitbucket_ssh))
        .then_some(BITBUCKET_SSH_HOST)
    }

    pub fn has_forge_roots(&self) -> bool {
        self.forges.values().any(|forge| forge.root.is_some())
    }

    /// Relative roots start at `base`, the directory of the config file.
    fn forge_root(&self, base: &Path, forge: &Forge) -> Result<PathBuf> {
        expand(base, forge.root.as_deref().unwrap_or(&self.root))
    }

    fn forge_dirs(&self, base: &Path) -> Result<Vec<(&str, PathBuf)>> {
        self.forges
            .iter()
            // `validate` reports an empty dir.
            .filter(|(_, forge)| !forge.dir.trim().is_empty())
            .map(|(key, forge)| {
                let dir = self.forge_root(base, forge)?.join(&forge.dir);
                Ok((key.as_str(), physical(&dir)))
            })
            .collect()
    }

    /// The pairs of forges with identical or nested directories.
    fn overlaps(&self, base: &Path) -> Result<Vec<Overlap<'_>>> {
        let dirs = self.forge_dirs(base)?;
        let mut found = Vec::new();
        for (i, (key, dir)) in dirs.iter().enumerate() {
            for (other, taken) in &dirs[..i] {
                if overlap(dir, taken) {
                    found.push(Overlap([(*other, taken.clone()), (*key, dir.clone())]));
                }
            }
        }
        Ok(found)
    }

    /// An edit may leave an overlap in place, but not add one.
    fn validate_edit(&self, before: &Config, base: &Path) -> Result<()> {
        self.validate_forges()?;
        let known = before.overlaps(base)?;
        for new in self.overlaps(base)? {
            let [a, b] = &new.0;
            let old = known.iter().any(|o| o.0.contains(a) && o.0.contains(b));
            ensure!(old, "{new}");
        }
        Ok(())
    }

    fn validate_forges(&self) -> Result<()> {
        let mut aliases = BTreeMap::new();
        for (key, forge) in &self.forges {
            ensure!(
                !forge.is_azure() || forge.host.eq_ignore_ascii_case(AZURE_HOST),
                "Forge {key} has the type azure-devops, which needs the host {AZURE_HOST}"
            );
            ensure!(
                forge.kind != "gitea"
                    || forge.host.trim().is_empty()
                    || crate::address::is_host(&forge.host),
                "Forge {key} has the type gitea, which needs a host with an optional port. \
                 A scheme or a path is not supported: {:?}",
                forge.host
            );
            if let Some(base) = &forge.web_base {
                parse_web_base(base).with_context(|| format!("Invalid webBase on forge {key}"))?;
            }
            for alias in &forge.aliases {
                ensure!(
                    !alias.is_empty()
                        && !alias.starts_with('-')
                        && alias
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c)),
                    "Invalid SSH host alias {alias:?} on forge {key}"
                );
                if let Some(other) = aliases.insert(alias.to_ascii_lowercase(), key) {
                    ensure!(
                        other == key,
                        "SSH alias {alias} is claimed by forges {other} and {key}"
                    );
                }
            }
        }
        for (key, forge) in &self.forges {
            if let Ok(url) = url::Url::parse(&format!("https://{}", forge.host))
                && let Some(other) = url
                    .host_str()
                    .and_then(|h| aliases.get(&h.to_ascii_lowercase()))
            {
                ensure!(
                    *other == key,
                    "Host {} on forge {key} is an SSH alias of forge {other}",
                    forge.host
                );
            }
        }
        Ok(())
    }
}
pub struct Loaded {
    pub cfg: Config,
    pub file: Option<PathBuf>,
    pub dir: PathBuf,
    pub source: &'static str,
}
/// The current directory must never stand in for the home directory.
pub fn home() -> Result<PathBuf> {
    platform::home().context(platform::NO_HOME)
}
/// An empty or relative `XDG_CONFIG_HOME` would let the current directory supply
/// the global config, so it is ignored.
fn config_home() -> Result<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(platform::native)
        .map_or_else(|| Ok(home()?.join(".config")), Ok)
}
/// The user-level config directory. Fails without a home directory.
pub fn global_dir() -> Result<PathBuf> {
    Ok(config_home()?.join("forgemap"))
}
/// Some filesystems ignore case, also in names that do not exist yet.
fn folded(path: &Path) -> PathBuf {
    PathBuf::from(physical(path).to_string_lossy().to_lowercase())
}
/// Call `visit` with every place that Git would pass on the way to `path`, and whether the
/// place is a link. The folder around each place has its real name, and a folder in `known`
/// that name. Returns the place where the way ends.
fn walk(path: &Path, known: &[PathBuf], mut visit: impl FnMut(&Path, bool)) -> PathBuf {
    let parts = |path: &Path| {
        let parts = path.components().rev();
        parts.map(|c| c.as_os_str().to_owned()).collect::<Vec<_>>()
    };
    let mut pending = parts(&platform::without_parents(path));
    let mut real = PathBuf::new();
    let mut links = 0;
    while let Some(part) = pending.pop() {
        if part == ".." {
            real.pop();
        } else if part != "." {
            real.push(&part);
            // A drive without its root is the current directory on that drive.
            if let Some(Component::Prefix(_)) = Path::new(&part).components().next() {
                continue;
            }
            match fs::read_link(&real) {
                // Systems give up after at most 40 links.
                Ok(target) if links < 40 => {
                    links += 1;
                    visit(&real, true);
                    real.pop();
                    pending.extend(parts(&target));
                }
                _ => {
                    real = platform::canonicalize(&real).unwrap_or(real);
                    real = platform::known_name(real, known);
                    visit(&real, false);
                }
            }
        }
    }
    real
}
fn steps(path: &Path, known: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = Vec::new();
    walk(path, known, |place, _| seen.push(platform::folded(place)));
    seen
}
/// The first link in `checkout` on the way to `path`, if the way ends outside.
pub fn link_out_of(checkout: &Path, path: &Path) -> Option<PathBuf> {
    let root = physical(checkout);
    let inside = |place: &Path| platform::folded(place).starts_with(platform::folded(&root));
    let mut link = None;
    let end = walk(path, std::slice::from_ref(&root), |place, is_link| {
        if is_link && link.is_none() && inside(place) {
            link = Some(place.to_owned());
        }
    });
    link.filter(|_| !inside(&end))
}
/// Whether the way to `path` enters a hidden folder of the home directory or a directory
/// for user-level settings. Places below `from` and on the way to it are fine.
pub fn enters_settings(path: &Path, from: &Path) -> bool {
    let homes: Vec<_> = platform::homes().iter().map(|dir| folded(dir)).collect();
    // A home directory inside it holds more than settings.
    let only_settings = |dir: &PathBuf| homes.first().is_none_or(|home| !home.starts_with(dir));
    let system: Vec<_> = platform::settings_dirs()
        .iter()
        .map(|dir| folded(dir))
        .filter(only_settings)
        .collect();
    let configs: Vec<_> = config_home()
        .iter()
        .map(|dir| folded(dir))
        .filter(only_settings)
        .chain(system.iter().cloned())
        .collect();
    let settings = |place: &Path| {
        let place = PathBuf::from(place.to_string_lossy().to_lowercase());
        let hidden = homes
            .iter()
            .filter_map(|home| place.strip_prefix(home).ok())
            .min_by_key(|rest| rest.components().count())
            .and_then(|rest| rest.components().next())
            .is_some_and(|part| part.as_os_str().as_encoded_bytes().starts_with(b"."));
        hidden || configs.iter().any(|dir| place.starts_with(dir))
    };
    // A `from` above one of these directories does not cover it. The home directory
    // and the folders in it cover what is below them.
    let source = folded(from);
    let mut known: Vec<_> = homes.iter().chain(&configs).cloned().collect();
    let covers = known.iter().any(|dir| source.starts_with(dir))
        || !known.iter().any(|dir| dir.starts_with(&source));
    let around = |place: &Path| system.iter().any(|d| d != place && d.starts_with(place));
    // A config in Documents does not cover the folders for settings there.
    let limited = !homes.contains(&source) && !system.iter().any(|dir| source.starts_with(dir));
    let base = platform::folded(&physical(from));
    let covered = |place: &Path| {
        covers
            && place.starts_with(&base)
            && !(limited && system.iter().any(|dir| place.starts_with(dir)))
    };
    let target = platform::folded(&physical(path));
    if covered(&target) && !(limited && around(&target)) {
        return false;
    }
    // The folder for settings may not exist yet, but the one around it can be recognised.
    known.extend(
        system
            .iter()
            .filter_map(|dir| Some(dir.parent()?.to_owned())),
    );
    let way = steps(from, &known);
    let places = steps(path, &known);
    // A checkout in place of a missing Documents folder would supply the settings in it.
    places.last().is_some_and(|place| around(&folded(place)))
        || places
            .iter()
            .any(|place| settings(place) && !way.contains(place) && !covered(place))
}
/// Call this before a checkout gets a new place. The user-level files of forgemap
/// and Git decide which programs run, so no repository may supply them.
pub fn check_placement(path: &Path) -> Result<()> {
    platform::check_names(path)?;
    crate::layout::check_reserved(path)?;
    let Ok(base) = config_home() else {
        return Ok(());
    };
    let new = folded(path);
    let own = base.join("forgemap");
    for (dir, reserved) in [
        (&own, folded(&own).starts_with(&new)),
        (&own.join("git"), overlap(&folded(&own.join("git")), &new)),
        (&base.join("git"), overlap(&folded(&base.join("git")), &new)),
    ] {
        ensure!(
            !reserved,
            "Cannot put a checkout at {}: {} is reserved for your user-level config",
            path.display(),
            dir.display()
        );
    }
    Ok(())
}
type Files = Loader<Config>;

fn selection_error(error: zunder::output::Diagnostic) -> anyhow::Error {
    if error.code == "config.ambiguous" {
        return anyhow::anyhow!("Multiple config files. {error}");
    }
    error.into()
}

pub fn discover(dir: &Path) -> Result<Option<PathBuf>> {
    let found = Files::find_in(dir).map_err(selection_error)?;
    migration::idle(dir)?;
    Ok(found)
}

pub fn read(path: &Path, text: &str) -> Result<Value> {
    match path.extension().and_then(|v| v.to_str()) {
        Some("toml") => toml::from_str(text)
            .map_err(|_| anyhow::anyhow!("Invalid TOML configuration in {}", path.display())),
        Some("json") => Ok(serde_json::from_str(text)?),
        Some("yaml" | "yml") => Ok(serde_saphyr::from_str(text)?),
        _ => bail!(
            "Run `npx --yes --package=forgemap@0.14.0 -- forgemap config migrate` to convert your TS/JS config."
        ),
    }
}
impl Loaded {
    pub fn load(a: &ArgMatches) -> Result<Self> {
        let cwd = env::current_dir()?;
        Self::load_from(a, &cwd)
    }

    pub fn load_from(a: &ArgMatches, start: &Path) -> Result<Self> {
        Self::load_path_from(
            a.try_get_one::<PathBuf>("config")
                .ok()
                .flatten()
                .map(PathBuf::as_path),
            start,
        )
    }

    fn find(explicit: Option<&Path>, start: &Path) -> Result<Option<(Source, PathBuf)>> {
        // Imports walk up from their source directory. Relative user selections
        // are always resolved in the caller's directory.
        let cwd = env::current_dir()?;
        let path = explicit.map(|p| cwd.join(p));
        let files = Files::new(start).with_env(|key| match key {
            "FORGEMAP_CONFIG" => env::var_os(key).map(|p| cwd.join(p).into_os_string()),
            "XDG_CONFIG_HOME" => config_home().ok().map(PathBuf::into_os_string),
            _ => None,
        });
        let Some((source, file)) = files.discover(path.as_deref()).map_err(selection_error)? else {
            return Ok(None);
        };
        let file = platform::native(file);
        // Keep rejecting two-file states even for an explicit selection.
        if let Some(dir) = file.parent() {
            discover(dir)?;
        }
        Ok(Some((source, file)))
    }

    pub fn load_path_from(explicit: Option<&Path>, start: &Path) -> Result<Self> {
        let Some((source, file)) = Self::find(explicit, start)? else {
            return Ok(Self {
                cfg: Config::default(),
                file: None,
                dir: env::current_dir()?,
                source: "default",
            });
        };
        ensure!(
            fs::metadata(&file)
                .with_context(|| file.display().to_string())?
                .is_file(),
            "Cannot read configuration {}",
            file.display()
        );
        let text = fs::read_to_string(&file).with_context(|| file.display().to_string())?;
        Self::from_document(&file, source, &read(&file, &text)?)
    }

    fn from_document(path: &Path, origin: Source, document: &Value) -> Result<Self> {
        let dir = path.parent().context("missing parent")?.to_owned();
        let file = Some(path.to_owned());
        let source = match origin {
            Source::Flag => "flag",
            Source::Environment => "env",
            Source::Xdg => "global",
            Source::Ancestor | Source::AboveRoot => "walk-up",
            Source::Default => "default",
        };
        let mut cfg = match Files::from_document(document, origin, path) {
            Ok(loaded) => loaded.value,
            Err(error) => {
                // Keep forgemap's field-specific guidance on invalid legacy files.
                let config = Config::deserialize(document)?;
                config.validate_forges()?;
                return Err(error.into());
            }
        };
        if cfg.forges.is_empty() {
            cfg.forges = Config::default().forges;
        }
        cfg.validate_forges()?;
        // Configs with only the global root could always overlap. `validate` reports those.
        if cfg.has_forge_roots()
            && let Some(message) = cfg.overlaps(&dir)?.first()
        {
            bail!("{message}");
        }
        Ok(Self {
            cfg,
            file,
            dir,
            source,
        })
    }
    /// Whether this is the user-level config or one that the user named. Walking up from
    /// the user-level directory finds the user-level config too.
    fn is_own(&self) -> bool {
        matches!(self.source, "flag" | "env" | "global")
            || global_dir().is_ok_and(|dir| physical(&dir) == physical(&self.dir))
    }
    /// Call this before this config gives a checkout a new place.
    pub fn check_placement(&self, path: &Path) -> Result<()> {
        check_placement(path)?;
        ensure!(
            self.is_own() || !enters_settings(path, &self.dir),
            "Cannot put a checkout at {}: {} cannot use hidden folders of your home directory \
             or your config directory{}. Use your user-level config, or name a config with \
             --config or FORGEMAP_CONFIG",
            path.display(),
            self.file.as_ref().map_or_else(
                || "the default config".into(),
                |file| format!("the config {}", file.display())
            ),
            platform::MORE_SETTINGS
        );
        Ok(())
    }
    /// The global root. A forge may override it, so use `forge_dir` to find repositories.
    pub fn root(&self) -> Result<PathBuf> {
        expand(&self.dir, &self.cfg.root)
    }
    pub fn forge_root(&self, forge: &Forge) -> Result<PathBuf> {
        self.cfg.forge_root(&self.dir, forge)
    }
    /// The directory that holds the namespaces of a forge.
    pub fn forge_dir(&self, forge: &Forge) -> Result<PathBuf> {
        Ok(platform::native(self.forge_root(forge)?.join(&forge.dir)))
    }
    pub fn overlaps(&self) -> Result<Vec<String>> {
        let found = self.cfg.overlaps(&self.dir)?;
        Ok(found.iter().map(ToString::to_string).collect())
    }
    /// The distinct roots in use, in forge order.
    pub fn roots(&self) -> Result<IndexSet<PathBuf>> {
        self.cfg
            .forges
            .values()
            .map(|forge| self.forge_root(forge))
            .collect()
    }
}
fn expand(base: &Path, root: &Path) -> Result<PathBuf> {
    let path = if let Ok(rest) = root.strip_prefix("~") {
        home()?.join(rest)
    } else {
        base.join(root)
    };
    Ok(platform::native(std::path::absolute(path)?))
}
pub fn print_json(value: impl Serialize) -> Result<()> {
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    serde_json::to_writer_pretty(&mut out, &value)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

pub fn strarg<'a>(a: &'a ArgMatches, k: &str) -> Option<&'a str> {
    a.try_get_one::<String>(k)
        .ok()
        .flatten()
        .map(String::as_str)
}
pub fn flag(a: &ArgMatches, k: &str) -> bool {
    a.try_get_one::<bool>(k)
        .ok()
        .flatten()
        .copied()
        .unwrap_or(false)
}

fn yaml_patch(map: &yaml_edit::Mapping, before: &Value, after: &Value) -> Result<()> {
    for k in before.as_object().context("Expected YAML mapping")?.keys() {
        if after.get(k).is_none() {
            map.remove(k.as_str());
        }
    }
    for (k, v) in after.as_object().context("Expected YAML mapping")? {
        if before.get(k) == Some(v) {
            continue;
        }
        if v.is_object() {
            if let Some(child) = map.get_mapping(k.as_str()) {
                yaml_patch(&child, &before[k], v)?;
            } else {
                let child = yaml_edit::Mapping::new();
                yaml_patch(&child, &json!({}), v)?;
                map.set(k.as_str(), child);
            }
        } else if let Some(items) = v.as_array() {
            let seq = yaml_edit::Sequence::new_flow();
            for item in items {
                seq.push(item.as_str().context("Expected SSH host alias")?);
            }
            map.set(k.as_str(), seq);
        } else {
            map.set(k.as_str(), v.as_str().context("Expected forge field")?);
        }
    }
    Ok(())
}
pub fn write_changes(path: &Path, original: &str, before: &Value, after: &Value) -> Result<()> {
    let _lock = migration::edit_lock(path.parent().context("Missing parent")?)?;
    let next = if path.extension().is_some_and(|s| s == "toml") {
        native::patch(original, before, after)?
    } else if path.extension().is_some_and(|s| s == "json") {
        format!("{}\n", serde_json::to_string_pretty(after)?)
    } else {
        let file = yaml_edit::YamlFile::from_str(original)?;
        let doc = file
            .documents()
            .next()
            .context("Expected a YAML document")?;
        yaml_patch(
            &doc.as_mapping().context("Expected a mapping")?,
            before,
            after,
        )?;
        file.to_string()
    };
    ensure!(
        read(path, &next)? == *after,
        "Cannot safely update this document"
    );
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("Missing parent")?)?;
    tmp.as_file()
        .set_permissions(fs::metadata(path)?.permissions())?;
    tmp.write_all(next.as_bytes())?;
    ensure!(
        fs::read_to_string(path)? == original,
        "Config changed during edit"
    );
    tmp.persist(path)?;
    Ok(())
}
pub fn edit(action: &str, a: &ArgMatches) -> Result<()> {
    let explicit = a
        .get_one::<PathBuf>("config")
        .map(std::path::absolute)
        .transpose()?;
    let missing = explicit.as_ref().filter(|p| action == "add" && !p.exists());
    let (p, creating) = if let Some(p) = missing {
        (p.clone(), true)
    } else {
        // Not loaded, because an edit can repair a config that does not load.
        match Loaded::find(explicit.as_deref(), &env::current_dir()?)? {
            Some((_, p)) => (p, false),
            None if action == "add" => (env::current_dir()?.join("forgemap.config.yaml"), true),
            None => bail!("No config file found. Run forgemap config init."),
        }
    };
    let (text, before) = if creating {
        ensure!(
            matches!(
                p.extension().and_then(|s| s.to_str()),
                Some("toml" | "yml" | "yaml")
            ),
            "New configs use YAML or TOML"
        );
        (String::new(), json!({"root":".","forges":{}}))
    } else {
        let text = fs::read_to_string(&p).with_context(|| p.display().to_string())?;
        let before = read(&p, &text)?;
        (text, before)
    };
    let mut after = before.clone();
    let tty = (crate::output::input_allowed() && std::io::stdin().is_terminal())
        && std::io::stderr().is_terminal();
    let key = match strarg(a, "key") {
        Some(v) => v.to_string(),
        None if tty => dialoguer::Input::with_theme(&*color::theme())
            .with_prompt("Forge key")
            .interact_text()?,
        None => bail!("Missing forge key"),
    };
    ensure!(!key.trim().is_empty(), "Forge key must not be empty");
    let forges = after
        .as_object_mut()
        .context("Expected config object")?
        .entry("forges")
        .or_insert(json!({}))
        .as_object_mut()
        .context("Expected forges mapping")?;
    match action {
        "remove" => {
            ensure!(forges.shift_remove(&key).is_some(), "Unknown forge {key}");
            if let Some(other) = strarg(a, "default") {
                ensure!(forges.contains_key(other), "Unknown forge {other}");
                after["defaultForge"] = json!(other);
            }
        }
        "add" | "edit" => {
            ensure!(
                (action == "edit") == forges.contains_key(&key),
                "Forge {key} {}",
                if action == "edit" {
                    "does not exist"
                } else {
                    "already exists"
                }
            );
            let forge = forges.entry(key.as_str()).or_insert(json!({}));
            for field in ["type", "host", "dir", "protocol"] {
                if let Some(v) = strarg(a, field) {
                    forge[field] = json!(v);
                } else if tty
                    && (field != "protocol"
                        || forge["type"] == "git"
                        || forge["type"] == "azure-devops")
                {
                    let current = forge[field].as_str().unwrap_or_default();
                    let v: String = dialoguer::Input::with_theme(&*color::theme())
                        .with_prompt(field)
                        .default(current.into())
                        .interact_text()?;
                    if !v.is_empty() {
                        forge[field] = json!(v);
                    }
                }
            }
            if action == "edit"
                && !tty
                && ["type", "host", "dir", "protocol"]
                    .iter()
                    .all(|k| strarg(a, k).is_none())
            {
                bail!("Nothing to change. Pass --type, --host, --dir or --protocol.");
            }
            if action == "add" && forge["host"].as_str().is_none_or(|s| s.trim().is_empty()) {
                forge["host"] = json!(match forge["type"].as_str() {
                    Some("github") => "github.com",
                    Some("gitlab") => "gitlab.com",
                    Some("codeberg") => "codeberg.org",
                    Some("azure-devops") => AZURE_HOST,
                    _ => bail!("Missing host. Pass --host."),
                });
            }
            let f: Forge = serde_json::from_value(forge.clone())?;
            ensure!(
                !f.host.trim().is_empty() && !f.dir.trim().is_empty(),
                "Host and directory must not be empty"
            );
            ensure!(
                matches!(
                    f.kind.as_str(),
                    "github" | "gitlab" | "git" | "azure-devops" | "codeberg" | "gitea"
                ),
                "Unknown forge type"
            );
            ensure!(
                f.protocol
                    .as_deref()
                    .is_none_or(|v| matches!(v, "ssh" | "https")),
                "Unknown protocol"
            );
            if f.kind == "codeberg" {
                forge.as_object_mut().unwrap().remove("protocol");
            }
            if creating || flag(a, "default") {
                after["defaultForge"] = json!(key);
            }
        }
        _ => unreachable!(),
    }
    let base = p.parent().context("missing parent")?;
    let edited = Config::deserialize(&after)?;
    if action == "remove" {
        edited.validate_forges()?;
    } else {
        edited.validate_edit(&Config::deserialize(&before)?, base)?;
    }
    if tty
        && !flag(a, "yes")
        && !dialoguer::Confirm::with_theme(&*color::theme())
            .with_prompt("Apply this change?")
            .default(false)
            .interact()?
    {
        return crate::output::result(
            a,
            json!({"configFile":p.to_str(),"forge":key,"applied":false}),
        );
    }
    if creating {
        let dir = p.parent().context("missing parent")?;
        ensure!(
            discover(dir)?.is_none(),
            "A config already exists in {}",
            dir.display()
        );
        write_new(&serde_json::from_value(after)?, &p, false)?;
    } else {
        write_changes(&p, &text, &before, &after)?;
    }
    crate::output::result(
        a,
        json!({"configFile":p.to_str(),"forge":key,"applied":true}),
    )
}
pub fn save_derived(
    cfg: &Config,
    dir: &Path,
    force: bool,
    augment: bool,
    toml: bool,
) -> Result<()> {
    fs::create_dir_all(dir)?;
    let target = dir.join(native::name(toml));
    if let Some(p) = discover(dir)? {
        if augment && !force {
            let text = fs::read_to_string(&p)?;
            let before = read(&p, &text)?;
            let mut after = before.clone();
            let existing = Config::deserialize(&before)?;
            let base = std::path::absolute(dir)?;
            let mut taken = existing.forge_dirs(&base)?;
            // Without a forges mapping these are the defaults, which an added forge replaces.
            taken.retain(|(key, _)| before["forges"].get(key).is_some());
            for (k, f) in &cfg.forges {
                let target = physical(&existing.forge_root(&base, f)?.join(&f.dir));
                let other = taken.iter().find(|(_, dir)| overlap(dir, &target));
                if let Some((key, dir)) = other.filter(|(key, dir)| key != k && *dir != target) {
                    let line = format!(
                        "Not added to the config: {} overlaps forge {key} in {}",
                        target.display(),
                        dir.display()
                    );
                    Mark::Warning.say(printable(&line));
                }
                if after["forges"].get(k).is_none() && other.is_none() {
                    after["forges"][k] = json!(f);
                    for name in f.profile_names() {
                        if after["profiles"].get(name).is_none() {
                            let profile = cfg
                                .profiles
                                .get(name)
                                .with_context(|| format!("Unknown profile {name}"))?;
                            after["profiles"][name] = json!(profile);
                        }
                    }
                }
            }
            Config::deserialize(&after)?.validate_edit(&existing, &base)?;
            return write_changes(&p, &text, &before, &after);
        }
        ensure!(
            p == target && force,
            "Config already exists at {}",
            p.display()
        );
    }
    cfg.validate_forges()?;
    write_new(cfg, &target, force)
}
fn write_new(cfg: &Config, target: &Path, force: bool) -> Result<()> {
    let dir = target.parent().context("missing parent")?;
    fs::create_dir_all(dir)?;
    let _lock = migration::edit_lock(dir)?;
    if let Some(other) = discover(dir)? {
        ensure!(
            force && other == target,
            "Config already exists at {}",
            other.display()
        );
    }
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    if target.extension().is_some_and(|ext| ext == "toml") {
        write!(tmp, "{}", native::render(&serde_json::to_value(cfg)?)?)?;
    } else {
        writeln!(
            tmp,
            "# yaml-language-server: $schema=https://github.com/kirchDev/forgemap/releases/latest/download/forgemap.schema.json"
        )?;
        write!(tmp, "{}", serde_saphyr::to_string(cfg)?)?;
    }
    tmp.as_file().sync_all()?;
    if force {
        tmp.persist(target)?
    } else {
        tmp.persist_noclobber(target)?
    };
    Ok(())
}
pub fn command(a: &ArgMatches) -> Result<()> {
    let (sub, a) = a.subcommand().unwrap();
    match sub {
        "init" => {
            let dir = a
                .get_one::<PathBuf>("out")
                .map(PathBuf::as_path)
                .unwrap_or(Path::new("."));
            let toml = flag(a, "toml");
            save_derived(&Config::default(), dir, flag(a, "force"), false, toml)?;
            crate::output::result(
                a,
                json!({"configFile": dir.join(native::name(toml)).to_str()}),
            )
        }
        "show" => {
            let ctx = Loaded::load(a)?;
            crate::output::report(
                a,
                json!({"configFile":ctx.file.as_deref().and_then(Path::to_str),"cwd":ctx.dir.to_str(),"config":ctx.cfg}),
            )
        }
        "migrate" => migration::run(a),
        "validate" => {
            let loaded = Loaded::load(a)?;
            let path = loaded.file.context("No config file found to validate")?;
            crate::output::result(a, json!({"valid":true,"configFile":path.to_str()}))
        }
        _ => unreachable!(),
    }
}
