//! Version lookup and signed release downloads, adapted from kirchDev/gitignore-sync (MIT).
//! Only self-update and the detached refresh worker make requests. Each redirect
//! shares the request deadline. Both signed assets bind the tag, filename and digest.

use std::io::Read;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

/// The release key, as committed in minisign.pub.
const RELEASE_KEY_FILE: &str = include_str!("../minisign.pub");

const API: &str = "https://api.github.com/repos/kirchDev/forgemap";
const GITHUB_JSON: &str = "application/vnd.github+json";
const GITHUB_API_VERSION: &str = "2026-03-10";
const DOWNLOADS: &str = "https://github.com/kirchDev/forgemap/releases/download";
const TAP: &str = "https://raw.githubusercontent.com/kirchDev/homebrew-tap/main";
const WINDOWS_PACKAGE: &str = "@kirchdev/forgemap-win32-x64";
/// How long asking for the latest version may take, redirects included.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
/// How long downloading an archive, its SHA256SUMS and its signature may
/// take together, redirects included.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// The release archive's target triple for this build, if one is shipped.
pub fn target() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("x86_64-unknown-linux-musl"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-musl"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("windows", "x86_64") => Some("x86_64-pc-windows-msvc"),
        _ => None,
    }
}

fn archive_name(target: &str) -> String {
    format!("forgemap-{target}.tar.gz")
}

/// The hosts GitHub serves releases from: the API, the release page and the
/// asset storage its downloads redirect to.
const GITHUB_HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
/// How many redirects one request may follow.
const MAX_REDIRECTS: usize = 5;
/// The most an API answer, SHA256SUMS or a signature may weigh.
const METADATA_LIMIT: u64 = 1024 * 1024;
/// The most a release archive, and the binary inside it, may weigh.
pub(crate) const ARCHIVE_LIMIT: u64 = 64 * 1024 * 1024;
/// The most the unpacked tar stream may weigh, headers, long names and
/// every other entry included: the binary plus room for the rest.
const UNPACKED_LIMIT: u64 = ARCHIVE_LIMIT + METADATA_LIMIT;

#[cfg(test)]
pub(crate) const TEST_KEY_VAR: &str = "FORGEMAP_TEST_RELEASE_KEY";

const API_VAR: &str = "FORGEMAP_API_URL";
const DOWNLOAD_VAR: &str = "FORGEMAP_DOWNLOAD_URL";

/// `FORGEMAP_API_URL` / `FORGEMAP_DOWNLOAD_URL` point at a mirror
/// (or a test server). Safe to expose: what comes back must still be signed
/// by the release key, and the mirror is held to HTTPS like GitHub.
fn base(var: &str, default: &str) -> String {
    std::env::var(var)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_owned())
        .trim_end_matches('/')
        .to_owned()
}

/// A request may follow redirects to its configured origin or GitHub's asset hosts.
fn allowed_hosts(origin: &str) -> Vec<String> {
    let mut hosts: Vec<String> = GITHUB_HOSTS.iter().map(|h| (*h).to_owned()).collect();
    if let Ok(uri) = origin.parse::<ureq::http::Uri>()
        && let Some(host) = uri.host()
    {
        hosts.push(host.to_owned());
    }
    hosts
}

/// Plain HTTP is for the test suite's server on this machine, and only
/// loopback requests may use it. Every other hop requires HTTPS.
fn plain_http_allowed(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

/// Whether `url` may be requested: HTTPS (see [`plain_http_allowed`]) to
/// one of `hosts`.
fn check_url(url: &str, hosts: &[String]) -> Result<(), Failure> {
    let uri: ureq::http::Uri = url
        .parse()
        .map_err(|_| Failure::Network(format!("{url} is not a URL")))?;
    let host = uri.host().unwrap_or("");
    match uri.scheme_str() {
        Some("https") => {}
        Some("http") if plain_http_allowed(host) => {}
        _ => {
            return Err(Failure::Network(format!(
                "{url} is not HTTPS, and forgemap downloads over HTTPS only"
            )));
        }
    }
    if !hosts.iter().any(|h| h == host) {
        return Err(Failure::Network(format!(
            "{url} is not a host forgemap downloads from"
        )));
    }
    Ok(())
}

/// Where a redirect from `from` to `location` leads.
fn redirect(from: &str, location: &str) -> Result<String, Failure> {
    url::Url::parse(from)
        .and_then(|base| base.join(location))
        .map(|url| url.to_string())
        .map_err(|e| Failure::Network(e.to_string()))
}

/// Redirects are followed by hand, each hop checked by [`check_url`]. The
/// time limit is set per request, from one deadline ([`get`]).
fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(false)
        .max_redirects(0)
        .http_status_as_error(false)
        .user_agent(format!("forgemap/{}", crate::VERSION))
        .build()
        .into()
}

/// Why a lookup or download failed, worded for a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// No answer, a timeout, or an error status.
    Network(String),
    /// The release exists but this file is not on it (yet).
    Missing(String),
    /// The npm release with this version cannot run on Windows.
    NoPackage(String),
    /// The archive does not match SHA256SUMS.
    Checksum,
    /// The signature does not verify against the release key.
    Signature,
    /// Authentic, but signed for another release or file: an old archive
    /// served under a new tag. Holds the comment it was signed with.
    OtherRelease(String),
    /// This build carries no usable release key.
    NoKey(String),
    /// The archive could not be unpacked.
    Archive(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network(e) => write!(f, "{e}"),
            Self::Missing(file) => write!(
                f,
                "the release has no {file} yet; it may still be being published, try again in a few minutes"
            ),
            Self::NoPackage(version) => write!(
                f,
                "forgemap {version} has no npm package for Windows. Keep this version, or install with Cargo or from GitHub Releases"
            ),
            Self::Checksum => write!(f, "the download does not match the release's SHA256SUMS"),
            Self::Signature => write!(f, "the download is not signed by the forgemap release key"),
            Self::OtherRelease(signed) => {
                write!(f, "the download is signed for another release ('{signed}')")
            }
            Self::NoKey(e) => write!(f, "{e}"),
            Self::Archive(e) => write!(f, "the archive could not be unpacked: {e}"),
        }
    }
}

/// `url`'s body, at most `limit` bytes, following up to [`MAX_REDIRECTS`]
/// redirects that each pass [`check_url`] — all before `deadline`: each hop
/// gets only the time that is left, so redirects cannot add up to more.
fn get(
    agent: &ureq::Agent,
    url: &str,
    accept: &str,
    limit: u64,
    deadline: Instant,
) -> Result<Vec<u8>, Failure> {
    let hosts = allowed_hosts(url);
    let mut at = url.to_owned();
    let mut versioned = accept == GITHUB_JSON;
    let mut redirects = 0;
    while redirects <= MAX_REDIRECTS {
        check_url(&at, &hosts)?;
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Failure::Network(format!("{at} did not answer in time")));
        }
        let mut request = agent.get(&at).header("Accept", accept);
        if versioned {
            request = request.header("X-GitHub-Api-Version", GITHUB_API_VERSION);
        }
        let request = request.config().timeout_global(Some(left)).build();
        let mut response = match request.call() {
            Ok(r) => r,
            Err(ureq::Error::Timeout(_)) => {
                return Err(Failure::Network(format!("{at} did not answer in time")));
            }
            Err(e) => return Err(Failure::Network(format!("{at}: {e}"))),
        };
        let status = response.status().as_u16();
        // GitHub returns 410 after retiring an API version. Only retry the
        // original release lookup, once, within the same request deadline.
        if status == 410 && versioned && redirects == 0 {
            versioned = false;
            continue;
        }
        if (300..400).contains(&status) {
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| Failure::Network(format!("{at} redirected nowhere")))?;
            at = redirect(&at, location)?;
            redirects += 1;
            continue;
        }
        return match status {
            200..=299 => response
                .body_mut()
                .with_config()
                .limit(limit)
                .read_to_vec()
                .map_err(|e| Failure::Network(format!("{at}: {e}"))),
            404 => Err(Failure::Missing(
                url.rsplit('/').next().unwrap_or(url).to_owned(),
            )),
            code => Err(Failure::Network(format!("{at} answered {code}"))),
        };
    }
    Err(Failure::Network(format!("{url} redirected too often")))
}

/// The latest release's version, without a `v`: the tag checked as exactly
/// `v` and a release version ([`crate::version::release_version`]), so
/// nothing else the API might answer reaches a URL, a package manager or
/// the cache.
pub fn latest_version(source: &str) -> Result<String, Failure> {
    if source == "npm" {
        let registry = base("FORGEMAP_REGISTRY", "https://registry.npmjs.org");
        let timeout = std::env::var("FORGEMAP_REGISTRY_TIMEOUT_MS")
            .ok()
            .and_then(|ms| ms.parse::<u32>().ok())
            .filter(|ms| *ms > 0)
            .map_or(LOOKUP_TIMEOUT, |ms| Duration::from_millis(ms.into()));
        let body = get(
            &agent(),
            &format!("{registry}/forgemap/latest"),
            "application/json",
            METADATA_LIMIT,
            Instant::now() + timeout,
        )?;
        let json: serde_json::Value =
            serde_json::from_slice(&body).map_err(|e| Failure::Network(e.to_string()))?;
        let version = json["version"]
            .as_str()
            .and_then(crate::version::release_version)
            .map(str::to_owned)
            .ok_or_else(|| Failure::Network("the registry named no release version".into()))?;
        // The release workflow can leave this package out, and only this one.
        if cfg!(windows) && json["optionalDependencies"][WINDOWS_PACKAGE].is_null() {
            return Err(Failure::NoPackage(version));
        }
        return Ok(version);
    }
    if source == "homebrew" {
        let url = format!("{}/Formula/forgemap.rb", base("FORGEMAP_TAP_URL", TAP));
        let body = get(
            &agent(),
            &url,
            "text/plain",
            METADATA_LIMIT,
            Instant::now() + LOOKUP_TIMEOUT,
        )?;
        // Homebrew reads the formula's version from its download URLs too.
        return String::from_utf8_lossy(&body)
            .split_once(&format!("{DOWNLOADS}/v"))
            .and_then(|(_, rest)| rest.split_once('/'))
            .and_then(|(version, _)| crate::version::release_version(version))
            .map(str::to_owned)
            .ok_or_else(|| Failure::Network(format!("{url} named no release version")));
    }
    let url = format!("{}/releases/latest", base(API_VAR, API));
    let body = get(
        &agent(),
        &url,
        GITHUB_JSON,
        METADATA_LIMIT,
        Instant::now() + LOOKUP_TIMEOUT,
    )?;
    let json: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| Failure::Network(format!("{url} sent no JSON: {e}")))?;
    let tag = json["tag_name"]
        .as_str()
        .ok_or_else(|| Failure::Network(format!("{url} named no tag")))?;
    tag.strip_prefix('v')
        .and_then(crate::version::release_version)
        .map(str::to_owned)
        .ok_or_else(|| {
            Failure::Network(format!(
                "{url} named {}, which is no release tag",
                serde_json::Value::from(tag)
            ))
        })
}

pub fn key_blocker() -> Option<String> {
    release_key().err().map(|e| e.to_string())
}

fn release_key() -> Result<minisign_verify::PublicKey, Failure> {
    // Unit-test builds only: the throwaway key their loopback releases are signed with.
    #[cfg(test)]
    if let Ok(line) = std::env::var(TEST_KEY_VAR) {
        return minisign_verify::PublicKey::from_base64(&line)
            .map_err(|e| Failure::NoKey(e.to_string()));
    }
    let line = RELEASE_KEY_FILE.lines().nth(1).unwrap_or("");
    if line.contains("PLACEHOLDER") {
        return Err(Failure::NoKey(
            "this build carries no release key, so it cannot check a download; install the update yourself".into(),
        ));
    }
    minisign_verify::PublicKey::from_base64(line)
        .map_err(|e| Failure::NoKey(format!("the built-in release key is unusable: {e}")))
}

/// The trusted comment the release workflow signs with each file. minisign
/// signs it together with the file, so it binds the bytes to their release
/// tag, their name (which carries the platform) and their digest.
fn trusted_comment(tag: &str, file: &str, sha256: &str) -> String {
    format!("forgemap tag={tag} file={file} sha256={sha256}")
}

fn digest_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Check `archive` against SHA256SUMS, its minisign signature and the
/// signature's trusted comment, which must name `tag`, `name` and the
/// archive's digest. Pure.
fn verify(
    archive: &[u8],
    name: &str,
    tag: &str,
    sums: &str,
    signature: &str,
    key: &minisign_verify::PublicKey,
) -> Result<(), Failure> {
    let digest = digest_hex(archive);
    let mut entries = sums.lines().filter_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        (file.trim_start() == name).then_some(hash)
    });
    if entries.next() != Some(digest.as_str()) || entries.next().is_some() {
        return Err(Failure::Checksum);
    }
    verify_signature(archive, name, tag, &digest, signature, key)
}

fn verify_signature(
    archive: &[u8],
    name: &str,
    tag: &str,
    digest: &str,
    signature: &str,
    key: &minisign_verify::PublicKey,
) -> Result<(), Failure> {
    let signature =
        minisign_verify::Signature::decode(signature).map_err(|_| Failure::Signature)?;
    key.verify(archive, &signature, false)
        .map_err(|_| Failure::Signature)?;
    let signed = signature.trusted_comment();
    if signed != trusted_comment(tag, name, digest) {
        return Err(Failure::OtherRelease(signed.to_owned()));
    }
    Ok(())
}

/// The `forgemap` executable inside a release archive.
fn unpack(archive: &[u8]) -> Result<Vec<u8>, Failure> {
    let bad = |e: std::io::Error| Failure::Archive(e.to_string());
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive).take(UNPACKED_LIMIT));
    let mut entries = tar.entries().map_err(bad)?;
    let entry = entries
        .next()
        .transpose()
        .map_err(bad)?
        .ok_or_else(|| Failure::Archive("empty archive".into()))?;
    if entry.path().map_err(bad)?.as_ref() != std::path::Path::new(crate::install::PROGRAM)
        || !entry.header().entry_type().is_file()
        || entry.size() > ARCHIVE_LIMIT
    {
        return Err(Failure::Archive(
            "expected one regular forgemap binary".into(),
        ));
    }
    let size = entry.size();
    let mut bytes = Vec::new();
    entry
        .take(ARCHIVE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(bad)?;
    if bytes.len() as u64 != size || entries.next().is_some() {
        return Err(Failure::Archive("unexpected archive contents".into()));
    }
    Ok(bytes)
}

/// Verify both signed assets and their release-specific trusted comments before unpacking.
pub fn binary(version: &str) -> Result<Vec<u8>, Failure> {
    let key = release_key()?;
    let target = target().ok_or_else(|| Failure::Archive("Unsupported platform".into()))?;
    let name = archive_name(target);
    let base = format!("{}/v{version}", base(DOWNLOAD_VAR, DOWNLOADS));
    let agent = agent();
    let deadline = Instant::now() + DOWNLOAD_TIMEOUT;
    let archive = get(
        &agent,
        &format!("{base}/{name}"),
        "application/octet-stream",
        ARCHIVE_LIMIT,
        deadline,
    )?;
    let sums = get(
        &agent,
        &format!("{base}/SHA256SUMS"),
        "text/plain",
        METADATA_LIMIT,
        deadline,
    )?;
    let signature = get(
        &agent,
        &format!("{base}/{name}.sig"),
        "text/plain",
        METADATA_LIMIT,
        deadline,
    )?;
    let sums_sig = get(
        &agent,
        &format!("{base}/SHA256SUMS.sig"),
        "text/plain",
        METADATA_LIMIT,
        deadline,
    )?;
    let tag = format!("v{version}");
    verify_signature(
        &sums,
        "SHA256SUMS",
        &tag,
        &digest_hex(&sums),
        &String::from_utf8_lossy(&sums_sig),
        &key,
    )?;
    verify(
        &archive,
        &name,
        &tag,
        &String::from_utf8_lossy(&sums),
        &String::from_utf8_lossy(&signature),
        &key,
    )?;
    unpack(&archive)
}

impl std::error::Error for Failure {}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_shipped_release_key_is_usable() {
        assert_eq!(key_blocker(), None);
    }
    #[test]
    fn default_npm_registry_is_an_allowed_lookup() {
        assert!(
            check_url(
                "https://registry.npmjs.org/forgemap/latest",
                &allowed_hosts("https://registry.npmjs.org")
            )
            .is_ok()
        );
    }
}
