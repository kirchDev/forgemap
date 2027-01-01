use crate::{
    color::{self, Mark},
    config::{BITBUCKET_SSH_HOST, Forge, Loaded, flag, global_dir, home, strarg},
    output::{invisible, printable, visible},
    platform,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::ArgMatches;
use nucleo_matcher::{
    Config as MatcherConfig, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, VecDeque},
    env, fs,
    io::{ErrorKind, IsTerminal, Write},
    path::{Component, Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};

pub const MAX_DEPTH: usize = 10;
pub fn check_depth(forge: &Forge, owner: &str) -> Result<()> {
    let limit = match forge.kind.as_str() {
        "gitlab" | "git" => MAX_DEPTH - 1,
        "azure-devops" => 2,
        _ => 1,
    };
    ensure!(
        owner.split('/').count() <= limit,
        "Namespace {owner} exceeds the {} namespace limit of {limit}",
        forge.kind
    );
    Ok(())
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Repo {
    pub forge: String,
    pub owner: String,
    pub name: String,
    pub path: PathBuf,
}
impl Repo {
    pub fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
    /// The path of this repository in a clone URL.
    pub fn remote_path(&self, forge: &Forge, ssh: bool) -> String {
        if !forge.is_azure() {
            return format!("{}.git", self.slug());
        }
        if ssh {
            percent_encode(&format!("v3/{}", self.slug()))
        } else {
            percent_encode(&format!("{}/_git/{}", self.owner, self.name))
        }
    }
    pub fn report(&self, path: &Path) -> serde_json::Value {
        serde_json::json!({
            "forge": self.forge,
            "owner": self.owner,
            "repo": self.name,
            "localPath": path.to_str()
        })
    }
    pub fn identity(&self, ctx: &Loaded) -> (String, String) {
        (self.forge.clone(), self.identity_slug(ctx, self.slug()))
    }
    fn identity_slug(&self, ctx: &Loaded, mut slug: String) -> String {
        if ctx.cfg.forges[&self.forge].case_insensitive_slugs() {
            slug.make_ascii_lowercase();
        }
        slug
    }
    fn find_in(&self, ctx: &Loaded, repos: &[Repo]) -> Result<Option<Self>> {
        if let Some(exact) = repos
            .iter()
            .find(|r| r.forge == self.forge && r.path == self.path)
        {
            return Ok(Some(exact.clone()));
        }
        let key = self.identity(ctx);
        let mut candidates = repos
            .iter()
            .filter(|r| r.forge == self.forge && r.identity(ctx) == key);
        let found = candidates.next();
        ensure!(
            candidates.next().is_none(),
            "Multiple checkouts match {}",
            self.qualified()
        );
        Ok(found.cloned())
    }
    pub fn with_local_spelling(self, ctx: &Loaded) -> Result<Self> {
        let forge = &ctx.cfg.forges[&self.forge];
        if !forge.case_insensitive_slugs() {
            return Ok(self);
        }
        let mut layout = Layout::default();
        let base = ctx.forge_dir(forge)?;
        walk(
            &mut layout,
            &self.forge,
            &base,
            Some(self.path.strip_prefix(&base)?),
        );
        Ok(self.find_in(ctx, &layout.repos)?.unwrap_or(self))
    }
    pub fn qualified(&self) -> String {
        format!("{}:{}", self.forge, self.slug())
    }
}
#[derive(Default)]
pub struct Layout {
    pub repos: Vec<Repo>,
    pub hints: Vec<(PathBuf, String)>,
    pub unreadable: Vec<Unreadable>,
    /// The forges whose root could not be read, with a message.
    pub unavailable: Vec<(String, String)>,
}
/// A folder the scan could not look into. It may be a repo or hold some.
pub struct Unreadable {
    pub forge: String,
    pub path: PathBuf,
    pub error: String,
    /// Relative to the forge directory and empty for that directory itself.
    folder: String,
}
impl Unreadable {
    pub fn parent(&self) -> Option<&str> {
        self.folder.rsplit_once('/').map(|(parent, _)| parent)
    }
    /// Whether a repo selected by `--forge` and `--filter` could be in here.
    /// A fuzzy query cannot rule out names nobody can read.
    pub fn may_match(&self, a: &ArgMatches) -> bool {
        let holds = |owner: &str| {
            let owner = owner.to_ascii_lowercase();
            let folder = self.folder.to_ascii_lowercase();
            folder.is_empty()
                || self
                    .parent()
                    .is_some_and(|p| p.eq_ignore_ascii_case(&owner))
                || owner
                    .strip_prefix(&folder)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        let filters = filters(a);
        strarg(a, "forge").is_none_or(|f| self.forge == f)
            && (filters.is_empty()
                || filters
                    .iter()
                    .any(|f| self.forge.eq_ignore_ascii_case(f) || holds(f)))
    }
}
/// A relative folder as a namespace writes it.
pub fn slashed(path: &Path) -> String {
    path.to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/")
}

static REPORTED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

impl Layout {
    /// Name the forges that are missing from this result and make the command exit 1.
    /// A command limited to one forge does not depend on the others.
    pub fn report_unavailable(&self, only: Option<&str>) {
        let mut reported = REPORTED.lock().unwrap();
        for (forge, message) in &self.unavailable {
            if only.is_none_or(|key| key == forge) && reported.insert(message.clone()) {
                Mark::Error.say(printable(message));
            }
        }
    }
}

/// Whether a scan of this process had to leave out a forge.
pub fn incomplete() -> bool {
    !REPORTED.lock().unwrap().is_empty()
}

/// Whether a path is missing because it leads through a symbolic link without a target.
pub fn dangling(path: &Path) -> bool {
    path.ancestors().any(|p| p.is_symlink() && !p.exists())
}

/// With several roots, one of them may be on a disk that is not mounted. A forge
/// directory that does not exist yet is an empty forge. A config with only the
/// global root creates that root on demand.
pub fn check_root(ctx: &Loaded, key: &str) -> Result<()> {
    if !ctx.cfg.has_forge_roots() {
        return Ok(());
    }
    let forge = &ctx.cfg.forges[key];
    let root = ctx.forge_root(forge)?;
    let dir = ctx.forge_dir(forge)?;
    let result = match fs::read_dir(&dir) {
        Err(e) if e.kind() == ErrorKind::NotFound && !dangling(&dir) => {
            match fs::metadata(&root) {
                // Windows reports a folder below a file as missing.
                Ok(meta) if !meta.is_dir() => Err(ErrorKind::NotADirectory.into()),
                other => other.map(drop),
            }
        }
        other => other.map(drop),
    };
    result.with_context(|| format!("Cannot read forge {key} in root {}", root.display()))
}
fn inspect(
    out: &mut Layout,
    alias: &str,
    base: &Path,
    rel: &Path,
    target: Option<&Path>,
) -> Option<Vec<PathBuf>> {
    let depth = rel.components().count();
    let path = base.join(rel);
    if depth > MAX_DEPTH {
        out.hints
            .push((path, format!("is deeper than {MAX_DEPTH} levels")));
        return None;
    }
    let marker = path.join(".git").symlink_metadata();
    if marker.is_ok() {
        if depth < 2 {
            out.hints
                .push((path, "is a repo with no namespace above it".into()));
        } else {
            out.repos.push(Repo {
                forge: alias.into(),
                owner: slashed(rel.parent().unwrap()),
                name: rel.file_name().unwrap().to_string_lossy().into(),
                path,
            });
        }
        return None;
    }
    let entries = match marker {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => fs::read_dir(&path),
    };
    if let Err(e) = &entries
        && e.kind() != ErrorKind::NotFound
    {
        out.unreadable.push(Unreadable {
            forge: alias.into(),
            path: path.clone(),
            error: e.to_string(),
            folder: slashed(rel),
        });
    }
    let mut dirs = entries
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name())
        .collect::<Vec<_>>();
    // A targeted lookup follows only possible spellings of the requested slug.
    if let Some(target) = target {
        let next = target.iter().nth(depth);
        dirs.retain(|name| next.is_some_and(|part| part.eq_ignore_ascii_case(name)));
    }
    // JavaScript's Array.sort compares UTF-16 code units, including case and punctuation.
    dirs.sort_by(|a, b| {
        a.to_string_lossy()
            .encode_utf16()
            .cmp(b.to_string_lossy().encode_utf16())
    });
    if dirs.is_empty() && depth > 0 {
        out.hints.push((path, "holds no git repo".into()));
    }
    Some(dirs.into_iter().map(|name| rel.join(name)).collect())
}

// S0 walks up to 32 siblings concurrently in each directory. With one filesystem
// worker, reads complete in submission order. A namespace awaits its stat before
// submitting child reads, and frees its parent's slot only after its subtree finishes.
const SIBLING_LIMIT: usize = 32;

struct Branch {
    parent: Option<usize>,
    remaining: std::vec::IntoIter<PathBuf>,
    active: usize,
}

enum Visit {
    Read(PathBuf, Option<usize>),
    Open(usize),
}

fn walk(out: &mut Layout, alias: &str, base: &Path, target: Option<&Path>) {
    let mut branches = Vec::<Branch>::new();
    let mut queue = VecDeque::from([Visit::Read(PathBuf::new(), None)]);
    while let Some(visit) = queue.pop_front() {
        let mut parent = match visit {
            Visit::Open(id) => {
                let branch = &mut branches[id];
                for child in branch.remaining.by_ref().take(SIBLING_LIMIT) {
                    queue.push_back(Visit::Read(child, Some(id)));
                    branch.active += 1;
                }
                if branch.active > 0 {
                    continue;
                }
                branch.parent
            }
            Visit::Read(rel, parent) => {
                if let Some(children) = inspect(out, alias, base, &rel, target) {
                    queue.push_back(Visit::Open(branches.len()));
                    branches.push(Branch {
                        parent,
                        remaining: children.into_iter(),
                        active: 0,
                    });
                    continue;
                }
                parent
            }
        };
        // One subtree finished. Refill that sibling slot or retire the parent.
        while let Some(id) = parent {
            let branch = &mut branches[id];
            if let Some(next) = branch.remaining.next() {
                queue.push_back(Visit::Read(next, Some(id)));
                break;
            }
            branch.active -= 1;
            if branch.active > 0 {
                break;
            }
            parent = branch.parent;
        }
    }
}

/// Refuse a place with a folder name that Git reserves, also behind a link.
pub fn check_reserved(path: &Path) -> Result<()> {
    for place in [path, &crate::config::physical(path)] {
        for part in place.components() {
            let part = part.as_os_str().to_string_lossy();
            ensure!(
                !reserved_by_git(&part),
                "Cannot put a checkout at {}: Git reserves the name {}",
                visible(&path.to_string_lossy()),
                visible(&part)
            );
        }
    }
    Ok(())
}

/// The scanner starts at the configured forge directory, skips symlink entries,
/// and stops descending when it reaches a checkout.
pub fn check_clone_destination(ctx: &Loaded, repo: &Repo) -> Result<()> {
    // Windows would find another folder, or a device, under such a name.
    platform::check_names(&repo.path)?;
    check_reserved(&repo.path)?;
    check_root(ctx, &repo.forge)?;
    let base = ctx.forge_dir(&ctx.cfg.forges[&repo.forge])?;
    for path in repo.path.ancestors().take_while(|p| p.starts_with(&base)) {
        if path != base && path.is_symlink() {
            bail!(
                "Cannot clone {}: the layout scanner skips symbolic link {}",
                repo.path.display(),
                path.display()
            );
        }
        if path == repo.path {
            continue;
        }
        match path.join(".git").symlink_metadata() {
            Ok(_) => bail!(
                "Cannot clone {} inside existing checkout {}",
                repo.path.display(),
                path.display()
            ),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Cannot inspect {}", path.display()));
            }
        }
    }
    // An existing repository is not cloned again, so it stays usable.
    if !repo.path.exists() {
        ctx.check_placement(&repo.path)?;
    }
    Ok(())
}

pub fn scan(ctx: &Loaded) -> Result<Layout> {
    scan_for(ctx, None)
}

/// Scan for a command with a `--forge` option.
pub fn scan_for(ctx: &Loaded, forge: Option<&str>) -> Result<Layout> {
    let layout = scan_quietly(ctx)?;
    layout.report_unavailable(forge);
    Ok(layout)
}

/// For lookups of one exact checkout, which do not depend on the other forges.
pub fn scan_quietly(ctx: &Loaded) -> Result<Layout> {
    let mut out = Layout::default();
    for (alias, f) in &ctx.cfg.forges {
        if let Err(error) = check_root(ctx, alias) {
            out.unreadable.push(Unreadable {
                forge: alias.clone(),
                path: ctx.forge_root(f)?,
                error: error.root_cause().to_string(),
                folder: String::new(),
            });
            out.unavailable.push((alias.clone(), format!("{error:#}")));
            continue;
        }
        let first_hint = out.hints.len();
        walk(&mut out, alias, &ctx.forge_dir(f)?, None);
        // Validate previews the first few diagnostics in directory order.
        out.hints[first_hint..].sort_by(|a, b| a.0.cmp(&b.0));
    }
    Ok(out)
}
#[derive(Serialize, Deserialize)]
struct Cache {
    version: u32,
    dirs: Vec<PathBuf>,
    forges: String,
    written: u64,
    repos: Vec<Repo>,
}
pub fn cached(ctx: &Loaded, a: &ArgMatches) -> Result<Vec<Repo>> {
    // A root can disappear while the cache is fresh, and a partial scan is never cached.
    let mut keys = ctx.cfg.forges.keys();
    if flag(a, "no-cache") || keys.any(|key| check_root(ctx, key).is_err()) {
        return Ok(scan_for(ctx, strarg(a, "forge"))?.repos);
    }
    let ttl = env::var("FORGEMAP_CACHE_TTL_MS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60000);
    match cache_home() {
        Some(base) => cached_in(ctx, &base, ttl),
        None => Ok(scan(ctx)?.repos),
    }
}

/// There is no cache without a home directory.
fn cache_home() -> Option<PathBuf> {
    env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(home().ok()?.join(".cache")))
}

pub fn cached_in(ctx: &Loaded, base: &Path, ttl_ms: u64) -> Result<Vec<Repo>> {
    let dirs = ctx
        .cfg
        .forges
        .values()
        .map(|forge| ctx.forge_dir(forge))
        .collect::<Result<Vec<_>>>()?;
    let forges = serde_json::to_string(&ctx.cfg.forges)?;
    let dir = base.join("forgemap");
    let file = dir.join("scan-native-v1.json");
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_millis() as u64;
    if let Some(c) = fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice::<Cache>(&b).ok())
        && c.version == 3
        && c.dirs == dirs
        && c.forges == forges
        && now.checked_sub(c.written).is_some_and(|age| age < ttl_ms)
    {
        return Ok(c.repos);
    }
    let c = Cache {
        version: 3,
        dirs,
        forges,
        written: now,
        repos: scan(ctx)?.repos,
    };
    // A JSON cache cannot round-trip native paths that are not UTF-8.
    let mut paths = c.dirs.iter().chain(c.repos.iter().map(|repo| &repo.path));
    if paths.any(|path| path.to_str().is_none()) {
        return Ok(c.repos);
    }
    // The scan counts without its cache. Windows refuses to replace the file while another
    // process does the same.
    let _ = save(&dir, &file, &c);
    Ok(c.repos)
}
fn save(dir: &Path, file: &Path, cache: &Cache) -> Result<()> {
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, cache)?;
    tmp.persist(file)?;
    Ok(())
}
/// Call this after a change. The cache expires by itself, so the change counts either way.
pub fn invalidate() {
    let Some(base) = cache_home() else {
        return;
    };
    let file = base.join("forgemap/scan-native-v1.json");
    let mut tries = 20;
    while let Err(error) = fs::remove_file(&file) {
        match error.kind() {
            ErrorKind::NotFound => return,
            // On Windows, another process may be replacing the file right now.
            ErrorKind::PermissionDenied if tries > 0 => {
                tries -= 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => {
                let line = format!("Cannot refresh the list of repositories: {error}");
                let _ = writeln!(std::io::stderr(), "{}", Mark::Warning.err(line));
                return;
            }
        }
    }
}
fn filters(a: &ArgMatches) -> Vec<&str> {
    a.try_get_many::<String>("filter")
        .ok()
        .flatten()
        .into_iter()
        .flatten()
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .collect()
}
/// Applies every filter but `--tag`. Commands select through `tags::select`.
pub fn matches(mut repos: Vec<Repo>, a: &ArgMatches, query: Option<&str>) -> Vec<Repo> {
    let filters = filters(a);
    repos.retain(|r| {
        strarg(a, "forge").is_none_or(|f| r.forge == f)
            && (filters.is_empty()
                || filters
                    .iter()
                    .any(|f| r.owner.eq_ignore_ascii_case(f) || r.forge.eq_ignore_ascii_case(f)))
    });
    if let Some(q) = query.filter(|s| !s.is_empty()) {
        rank(repos, q)
    } else {
        repos
    }
}
pub fn rank(repos: Vec<Repo>, q: &str) -> Vec<Repo> {
    let mut matcher = Matcher::new(MatcherConfig::DEFAULT);
    let pat = Pattern::parse(q, CaseMatching::Ignore, Normalization::Smart);
    let mut buf = Vec::new();
    let mut scored: Vec<_> = repos
        .into_iter()
        .filter_map(|r| {
            let slug = r.slug();
            let exact = q == slug || q == r.qualified();
            let score = if exact {
                u32::MAX
            } else {
                pat.score(Utf32Str::new(&slug, &mut buf), &mut matcher)?
            };
            Some((score, r))
        })
        .collect();
    scored.sort_by_key(|r| std::cmp::Reverse(r.0));
    scored.into_iter().map(|(_, r)| r).collect()
}
pub fn no_match(ctx: &Loaded) -> Result<anyhow::Error> {
    no_match_in(ctx, &ctx.roots()?)
}
fn no_match_in<'a>(
    ctx: &Loaded,
    roots: impl IntoIterator<Item = &'a PathBuf>,
) -> Result<anyhow::Error> {
    let root = roots
        .into_iter()
        .map(|root| root.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Ok(if let Some(file) = &ctx.file {
        anyhow!("No matching repos in {root} (config: {})", file.display())
    } else {
        let hint = global_dir().map_or_else(
            |_| String::new(),
            |dir| {
                format!(
                    ". To search the same root from anywhere, set `root` in {}",
                    dir.join("forgemap.config.yaml").display()
                )
            },
        );
        anyhow!(
            "No matching repos in {root}\nNo config file was found, so only the current directory was searched{hint}"
        )
    })
}
/// Candidates for a read-only lookup of one repository. Exact names exclude fuzzy matches.
pub fn candidates(ctx: &Loaded, query: Option<&str>) -> Result<Vec<Repo>> {
    Ok(candidates_in(ctx, scan(ctx)?.repos, query))
}
pub fn candidates_in(ctx: &Loaded, repos: Vec<Repo>, query: Option<&str>) -> Vec<Repo> {
    let Some(q) = query.filter(|s| !s.is_empty()) else {
        return repos;
    };
    let named: Vec<_> = repos
        .iter()
        .filter(|r| {
            if ctx.cfg.forges[&r.forge].case_insensitive_slugs() {
                r.name.eq_ignore_ascii_case(q)
            } else {
                r.name == q
            }
        })
        .cloned()
        .collect();
    if named.is_empty() {
        rank(repos, q)
    } else {
        named
    }
}
pub fn pick(ctx: &Loaded, repos: &[Repo]) -> Result<Repo> {
    match repos {
        [] => Err(no_match(ctx)?),
        [one] => Ok(one.clone()),
        many if std::io::stderr().is_terminal()
            && (crate::output::input_allowed() && std::io::stdin().is_terminal()) =>
        {
            let names: Vec<_> = many.iter().map(|r| printable(&r.qualified())).collect();
            let i = dialoguer::Select::with_theme(&*color::theme())
                .with_prompt("Select a repository")
                .items(&names)
                .interact()?;
            Ok(many[i].clone())
        }
        many => {
            const SHOWN: usize = 10;
            let mut message = String::from("Multiple matching repos. Pass a qualified slug.");
            for repo in many.iter().take(SHOWN) {
                message.push_str(&format!("\n  {}", printable(&repo.qualified())));
            }
            if many.len() > SHOWN {
                message.push_str(&format!("\n  and {} more", many.len() - SHOWN));
            }
            bail!(message)
        }
    }
}
pub fn write_path(p: &Path) -> Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(p.as_os_str().as_encoded_bytes())?;
    out.write_all(b"\n")?;
    Ok(())
}
pub struct Slug {
    pub alias: Option<String>,
    pub host: Option<String>,
    scheme: Option<String>,
    literal_web_path: Option<String>,
    /// Or why the address cannot be read this way.
    plain: Result<(String, String), String>,
    azure: Option<(String, String)>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum AddressKind {
    UserInput,
    GitRemote,
}

pub fn parse(input: &str) -> Result<Slug> {
    parse_address(input, AddressKind::UserInput)
}

pub fn parse_remote(input: &str) -> Result<Slug> {
    parse_address(input, AddressKind::GitRemote)
}

fn parse_address(input: &str, kind: AddressKind) -> Result<Slug> {
    let s = input.trim();
    let mut alias = None;
    let mut host = None;
    let mut scheme = None;
    let is_url = s.starts_with("https://") || s.starts_with("http://") || s.starts_with("ssh://");
    let path = if is_url {
        let url = url::Url::parse(s).context("Invalid URL")?;
        scheme = Some(url.scheme().into());
        let h = url.host_str().context("Missing hostname")?;
        host = Some(
            if let Some(p) = url.port().filter(|_| url.scheme() != "ssh") {
                format!("{h}:{p}")
            } else {
                h.into()
            },
        );
        url.path().to_owned()
    } else if let Some((key, p)) = s.split_once(':') {
        if let Some((user, h)) = key.rsplit_once('@') {
            ensure!(
                !user.is_empty()
                    && !user.starts_with('-')
                    && !user.contains('/')
                    && !user.chars().any(char::is_control)
                    && !h.is_empty(),
                "Invalid SSH authority"
            );
            host = Some(h.into());
            scheme = Some("ssh".into())
        } else if kind == AddressKind::GitRemote {
            // A bare SCP prefix is a hostname in an origin and may be a forge key in user input.
            host = Some(key.into());
            scheme = Some("ssh".into());
        } else {
            alias = Some(key.into())
        }
        p.into()
    } else {
        s.to_owned()
    };
    if kind == AddressKind::GitRemote {
        ensure!(host.is_some(), "Origin does not identify a forge host");
    }
    let path = if is_url {
        path.trim_matches('/')
    } else {
        &path
    };
    // Only a GitLab web link can identify the project before a page suffix.
    // Keep the full path until the host has been matched to a configured forge.
    let web_project =
        if kind == AddressKind::UserInput && matches!(scheme.as_deref(), Some("http" | "https")) {
            path.split_once("/-/")
                .and_then(|(project, _)| repository_parts(project).ok())
        } else {
            None
        };
    let plain = match web_project {
        Some(parts) => Ok(parts),
        None => repository_parts(path),
    };
    // The host decides later which reading applies, so keep every valid one.
    let azure = azure_parts(s, path, scheme.as_deref());
    let plain = match plain {
        Err(error) if azure.is_none() => return Err(error),
        plain => plain.map_err(|error| error.to_string()),
    };
    Ok(Slug {
        alias,
        host,
        scheme,
        literal_web_path: web_project.map(|_| path.to_owned()),
        plain: plain.map(|(owner, name)| (owner.into(), name.into())),
        azure,
    })
}

/// Encode the names in an Azure DevOps path and keep its slashes.
pub fn percent_encode(path: &str) -> String {
    let mut url = url::Url::parse("https://localhost").unwrap();
    url.path_segments_mut().unwrap().extend(path.split('/'));
    url.path().trim_start_matches('/').to_owned()
}

pub fn percent_decode(part: &str) -> Option<String> {
    let mut chunks = part.split('%');
    let mut bytes = chunks.next()?.as_bytes().to_vec();
    for chunk in chunks {
        let hex = chunk.get(..2)?;
        if !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        bytes.push(u8::from_str_radix(hex, 16).ok()?);
        bytes.extend(&chunk.as_bytes()[2..]);
    }
    String::from_utf8(bytes).ok()
}

/// Whether a decoded name is safe as a folder and possible on Azure DevOps.
pub fn azure_name(name: &str) -> bool {
    let refused = |c: char| {
        c.is_control()
            || (c.is_whitespace() && c != ' ')
            // Without % a decoded name cannot hide a second encoding.
            || "%\\/:*?\"<>|;#${},+=[]".contains(c)
            // Azure DevOps refuses surrogates, so nothing above this plane.
            || c > '\u{ffff}'
            || invisible(c)
    };
    !name.is_empty()
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name.trim() == name
        && !name.contains(refused)
        && !reserved_by_git(name)
}

/// Whether some system takes this name for `.git`. Windows ignores dots and spaces at the
/// end, knows a short name and reads a colon as the start of a stream. macOS ignores the
/// case and some invisible characters. A collection can move between systems.
pub fn reserved_by_git(name: &str) -> bool {
    let name: String = name.chars().filter(|c| !invisible(*c)).collect();
    let name = name.split([':', '\\']).next().unwrap_or_default();
    let name = name.trim_end_matches(['.', ' ']);
    name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case("git~1")
}

/// Read an Azure DevOps address as organization/project and repository.
fn azure_parts(input: &str, path: &str, scheme: Option<&str>) -> Option<(String, String)> {
    // The URL parser drops control characters, turns backslashes into slashes and
    // resolves dot segments, encoded ones too. Look for them in the original input.
    let raw = input.split(['?', '#']).next()?;
    if raw.contains(|c: char| c == '\\' || c.is_control())
        || raw
            .split('/')
            .filter_map(percent_decode)
            .any(|part| part == "." || part == "..")
    {
        return None;
    }
    let parts: Vec<_> = path.split('/').collect();
    let names = match (scheme, parts.as_slice()) {
        (Some("http" | "https"), [org, project, "_git", repo]) => [org, project, repo],
        // Azure DevOps shortens the address of a repository named like its project.
        (Some("http" | "https"), [org, "_git", repo]) => [org, repo, repo],
        (Some("ssh") | None, ["v3", org, project, repo]) => [org, project, repo],
        (None, [org, project, repo]) => [org, project, repo],
        _ => return None,
    };
    let [org, project, repo] =
        names.map(|part| percent_decode(part).filter(|name| azure_name(name)));
    let org = org.filter(|org| !org.starts_with('-'))?;
    Some((format!("{org}/{}", project?), repo?))
}

fn repository_parts(path: &str) -> Result<(&str, &str)> {
    let (owner, last) = path
        .rsplit_once('/')
        .context("Expected a namespace and repository")?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    let check = |kind: &str, part: &str| {
        ensure!(
            !matches!(part, "" | "." | ".."),
            "Invalid repository path: the {kind} is empty, . or .."
        );
        ensure!(
            !reserved_by_git(part),
            "Invalid repository path: Git reserves the {kind} {}",
            visible(part)
        );
        // The part can be a misplaced password, so the message does not repeat it.
        ensure!(
            part.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c)),
            "Invalid repository path: the {kind} has characters other than letters, digits, \
             -, _ and ."
        );
        Ok(())
    };
    for part in owner.split('/') {
        check("namespace", part)?;
    }
    check("repository name", name)?;
    // No forge has an owner with a leading dash.
    ensure!(
        !owner.starts_with('-'),
        "Invalid repository path: the namespace {owner} starts with a dash"
    );
    Ok((owner, name))
}

fn refused(path: &str) -> bool {
    path.starts_with('-') || path.split('/').any(reserved_by_git)
}

/// Like `locate_to_change`, for a command that creates something below the name it finds.
pub fn locate_to_extend(ctx: &Loaded, q: &str) -> Result<Repo> {
    let repo = locate_to_change(ctx, q)?;
    if refused(&repo.slug()) {
        // Says why.
        parse(&repo.qualified())?;
    }
    Ok(repo)
}

/// Find an existing checkout by its exact name if no new one could have that name.
pub fn find_refused(ctx: &Loaded, input: &str) -> Result<Option<Repo>> {
    let input = input.trim();
    let (_, path) = input.split_once(':').unwrap_or(("", input));
    if !refused(path) {
        return Ok(None);
    }
    // A folder of the default forge can look like a qualified name.
    let repos = scan_quietly(ctx)?.repos;
    let found = repos.iter().find(|r| r.qualified() == input).or_else(|| {
        let mut own = repos.iter().filter(|r| r.forge == ctx.cfg.default_forge);
        own.find(|r| r.slug() == input)
    });
    Ok(found.cloned())
}
impl Slug {
    pub fn matches_host(&self, forge: &Forge) -> bool {
        if self.ssh_alias(forge).is_some() || self.on_bitbucket_ssh(forge) {
            return true;
        }
        let Some(h) = &self.host else { return false };
        let scheme = self.scheme.as_deref().unwrap_or("https");
        let host = if scheme == "ssh" && forge.is_azure() {
            forge.ssh_host()
        } else {
            &forge.host
        };
        url::Url::parse(&format!("{scheme}://{host}"))
            .ok()
            .is_some_and(|u| {
                let name = u.host_str().unwrap_or("");
                let value = if let Some(p) = u.port().filter(|_| scheme != "ssh") {
                    format!("{name}:{p}")
                } else {
                    name.into()
                };
                value.eq_ignore_ascii_case(h)
            })
    }
    /// Whether this is an address on the separate SSH host of a Bitbucket Cloud forge.
    pub fn on_bitbucket_ssh(&self, forge: &Forge) -> bool {
        self.scheme.as_deref() == Some("ssh")
            && forge.ssh_host() == BITBUCKET_SSH_HOST
            && self
                .host
                .as_ref()
                .is_some_and(|h| h.eq_ignore_ascii_case(BITBUCKET_SSH_HOST))
    }
    pub fn ssh_alias<'a>(&'a self, forge: &Forge) -> Option<&'a str> {
        let host = match self.scheme.as_deref() {
            Some("ssh") => self.host.as_deref(),
            None => self.alias.as_deref(), // SCP host without a username
            _ => None,
        };
        host.filter(|h| forge.aliases.iter().any(|a| a.eq_ignore_ascii_case(h)))
    }
    pub fn resolve(&self, ctx: &Loaded) -> Result<Repo> {
        if let Some(alias) = &self.alias
            && ctx.cfg.forges.contains_key(alias)
        {
            return self.in_forge(ctx, alias);
        }
        if self.host.is_some() || self.alias.is_some() {
            return self.resolve_host(ctx, None);
        }
        self.in_forge(ctx, &ctx.cfg.default_forge)
    }

    fn resolve_host(&self, ctx: &Loaded, preferred: Option<&str>) -> Result<Repo> {
        let mut matches = ctx.cfg.forges.iter().filter(|(_, f)| self.matches_host(f));
        let first = matches.next().context(if self.alias.is_some() {
            "Forge is not configured"
        } else {
            "No forge configured for this host"
        })?;
        let mut eligible = Vec::new();
        for (alias, forge) in std::iter::once(first).chain(matches) {
            if self.parts_for(forge).is_ok() {
                if Some(alias.as_str()) == preferred {
                    return self.in_forge(ctx, alias);
                }
                eligible.push(alias.as_str());
            }
        }
        // A forge that names the SSH host of Bitbucket Cloud comes before one that implies it.
        let named = |alias: &&str| {
            let forge = &ctx.cfg.forges[*alias];
            !self.on_bitbucket_ssh(forge) || forge.names_bitbucket_ssh()
        };
        if eligible.iter().any(named) {
            eligible.retain(named);
        }
        match eligible.as_slice() {
            // Let the forge report its namespace limit when every match rejected the depth.
            [] => self.in_forge(ctx, first.0),
            [only] => self.in_forge(ctx, only),
            _ => bail!(
                "Multiple forges match this remote: {}. Choose a qualified slug or configure a distinct SSH host alias.",
                eligible.join(", ")
            ),
        }
    }

    /// The namespace and repository as this forge type reads the address.
    pub fn address_for(&self, forge: &Forge) -> Result<(&str, &str)> {
        let parts = if forge.is_azure() {
            self.azure.as_ref().context(
                "Invalid Azure DevOps address. Expected an organization, a project and a repository",
            )?
        } else if let Some(path) = &self.literal_web_path
            && forge.kind != "gitlab"
        {
            return repository_parts(path);
        } else {
            self.plain
                .as_ref()
                .map_err(|error| anyhow!(error.clone()))?
        };
        Ok((&parts.0, &parts.1))
    }

    fn parts_for(&self, forge: &Forge) -> Result<(&str, &str)> {
        let parts = self.address_for(forge)?;
        check_depth(forge, parts.0)?;
        Ok(parts)
    }

    fn in_forge(&self, ctx: &Loaded, alias: &str) -> Result<Repo> {
        let f = ctx
            .cfg
            .forges
            .get(alias)
            .context("Forge is not configured")?;
        let (owner, name) = self.parts_for(f)?;
        Ok(Repo {
            forge: alias.to_owned(),
            owner: owner.into(),
            name: name.into(),
            path: platform::native(ctx.forge_dir(f)?.join(owner).join(name)),
        })
    }
}
/// Resolve an actual Git remote, preferring the checkout's existing forge when eligible.
pub fn resolve_remote(ctx: &Loaded, origin: &str, preferred_forge: Option<&str>) -> Result<Repo> {
    parse_remote(origin)?.resolve_host(ctx, preferred_forge)
}

const LOOKUP_FORMS: &str = "Expected `repo`, `owner/repo`, or `forge:owner/repo`";

/// `locate` for commands that change nothing: an exact repository name beats fuzzy matches.
pub fn locate_named(ctx: &Loaded, q: &str, cloned: bool) -> Result<Repo> {
    let input = q.trim();
    let term = input.strip_prefix('/').unwrap_or(input);
    let term = term.strip_suffix('/').unwrap_or(term);
    // A qualified slug starts with a configured forge key. Leave URLs, SSH
    // authorities and OS paths to their existing parsing rules.
    let q = if term != input
        && !input.contains("://")
        && !term.starts_with('~')
        && !term.contains('\\')
        && !matches!(
            Path::new(term).components().next(),
            Some(Component::Prefix(_))
        )
        && term
            .split_once(':')
            .is_none_or(|(key, _)| !key.contains('@') && ctx.cfg.forges.contains_key(key))
    {
        term
    } else {
        q
    };
    ensure!(!matches!(q.trim(), "" | "." | ".."), LOOKUP_FORMS);
    if q.contains(['/', ':', '\\']) {
        return locate_slug(ctx, q, cloned, Some(LOOKUP_FORMS));
    }
    pick(ctx, &candidates(ctx, Some(q))?)
}

/// `locate` for commands that change the repository. A root that cannot be read
/// may hold another match, so only a qualified slug or URL is safe then.
pub fn locate_to_change(ctx: &Loaded, q: &str) -> Result<Repo> {
    let exact = match parse(q) {
        Ok(slug) => slug.alias.is_some() || slug.host.is_some(),
        Err(_) => find_refused(ctx, q)?.is_some_and(|repo| repo.qualified() == q.trim()),
    };
    if !exact {
        for key in ctx.cfg.forges.keys() {
            check_root(ctx, key).with_context(|| {
                format!(
                    "{q:?} may also match a repository that is out of reach. Pass a qualified slug"
                )
            })?;
        }
    }
    locate(ctx, q, true)
}

pub fn locate(ctx: &Loaded, q: &str, cloned: bool) -> Result<Repo> {
    if q.contains('/') || q.trim().is_empty() {
        return locate_slug(ctx, q, cloned, None);
    }
    pick(ctx, &rank(scan(ctx)?.repos, q))
}

fn locate_slug(ctx: &Loaded, q: &str, cloned: bool, hint: Option<&'static str>) -> Result<Repo> {
    let slug = match parse(q) {
        Ok(slug) => slug,
        Err(error) => {
            let error = if let Some(hint) = hint {
                error.context(hint)
            } else {
                error
            };
            return find_refused(ctx, q)?.ok_or(error);
        }
    };
    let result = slug.resolve(ctx);
    let result = if let Some(hint) = hint {
        result.context(hint)
    } else {
        result
    };
    if !cloned {
        return result?.with_local_spelling(ctx);
    }
    let layout = scan_quietly(ctx)?;
    if let Ok(expected) = &result
        && let Some(repo) = expected.find_in(ctx, &layout.repos)?
    {
        return Ok(repo);
    }
    if slug.alias.is_some() || slug.host.is_some() {
        let forge = result?.forge;
        check_root(ctx, &forge)?;
        return Err(no_match_in(
            ctx,
            [&ctx.forge_root(&ctx.cfg.forges[&forge])?],
        )?);
    }
    layout.report_unavailable(None);
    let requested = |r: &Repo| {
        let (owner, name) = slug.address_for(&ctx.cfg.forges[&r.forge]).ok()?;
        Some(format!("{owner}/{name}"))
    };
    pick(
        ctx,
        &layout
            .repos
            .into_iter()
            .filter(|r| {
                requested(r).is_some_and(|slug| {
                    r.identity_slug(ctx, r.slug()) == r.identity_slug(ctx, slug)
                })
            })
            .collect::<Vec<_>>(),
    )
}
