//! `self-update` end to end: a copy of this unit-test executable is installed in a
//! temporary home and runs the real command there ([`installed_cli`]) against a loopback
//! release server. Its environment is built from nothing, and its `PATH` holds only the
//! fixture, so neither this machine's installation nor its package managers are in reach.

use std::collections::HashMap;
use std::fs;
#[cfg(unix)]
use std::io::Read;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
#[cfg(unix)]
use std::os::{
    fd::{AsRawFd, FromRawFd, OwnedFd},
    unix::{
        fs::{MetadataExt, PermissionsExt, symlink},
        process::CommandExt,
    },
};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use minisign::KeyPair;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    VERSION,
    install::{PROGRAM, RECEIPT},
    platform, release,
};

#[path = "../tests/shim/mod.rs"]
mod shim;

const ARGS_VAR: &str = "FORGEMAP_TEST_ARGS";
const LATEST: &str = "1.1.0";

/// The process under test, not a test of its own: `Fixture::command` starts it from the
/// installed copy, so the running executable is the install being updated.
#[test]
#[ignore = "started by the self-update tests"]
fn installed_cli() {
    let Ok(args) = std::env::var(ARGS_VAR) else {
        return;
    };
    if let Some((crate::update_check::WORKER, ticket)) = args.split_once(' ') {
        crate::update_check::refresh(ticket);
        return;
    }
    let _ = crate::cli::app(|matches, globals| {
        crate::output::configure(&matches, globals);
        let code = crate::self_update::run(matches.subcommand().unwrap().1).unwrap_or_else(|e| {
            eprintln!("{e:#}");
            1
        });
        std::process::exit(code);
    })
    .run_from(
        ["forgemap", "self-update"]
            .into_iter()
            .chain(args.split(' ')),
        std::io::stdout(),
        std::io::stderr(),
    );
    panic!("invalid self-update fixture arguments");
}

enum Reply {
    Body(Vec<u8>),
    /// GitHub has retired the requested version but still serves its default.
    RetiredVersion(Vec<u8>),
    Status(u16),
    /// Announces the whole body and closes the connection half way through it.
    Interrupted(Vec<u8>),
    Redirect(String),
    /// Answers after running something, such as another updater.
    After(Box<dyn Fn() + Send>, Vec<u8>),
}

type Replies = HashMap<String, Reply>;

#[derive(Default)]
struct Requests {
    paths: Vec<String>,
    github_versions: Vec<(String, String)>,
}

/// Serves `replies` on loopback until the test process ends and records what was asked for.
fn serve(replies: Replies) -> (String, Arc<Mutex<Requests>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Requests::default()));
    let log = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(&stream).lines();
            let Some(Ok(request)) = lines.next() else {
                continue;
            };
            let path = request.split(' ').nth(1).unwrap().to_owned();
            let mut versioned = false;
            for line in lines
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
            {
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("X-GitHub-Api-Version")
                {
                    versioned = true;
                    log.lock()
                        .unwrap()
                        .github_versions
                        .push((path.clone(), value.trim().to_owned()));
                }
            }
            let (status, sent, length) = match replies.get(&path) {
                Some(Reply::RetiredVersion(_)) if versioned => ("410 Gone".into(), &[][..], 0),
                Some(Reply::Body(body) | Reply::RetiredVersion(body)) => {
                    ("200 OK".into(), &body[..], body.len())
                }
                Some(Reply::Status(code)) => (format!("{code} Error"), &[][..], 0),
                Some(Reply::Interrupted(body)) => {
                    ("200 OK".into(), &body[..body.len() / 2], body.len())
                }
                Some(Reply::Redirect(to)) => (format!("302 Found\r\nLocation: {to}"), &[][..], 0),
                Some(Reply::After(act, body)) => {
                    act();
                    ("200 OK".into(), &body[..], body.len())
                }
                None => ("404 Not Found".into(), &[][..], 0),
            };
            log.lock().unwrap().paths.push(path);
            // A client that refuses a reply may hang up before all of it is written.
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
            )
            .and_then(|()| stream.write_all(sent));
        }
    });
    (url, requests)
}

/// A program which reports `version` the way forgemap does.
fn program(version: &str) -> Vec<u8> {
    shim::printer(&format!("forgemap {version}"))
}

fn archive_name() -> String {
    format!("forgemap-{}.tar.gz", release::target().unwrap())
}

fn download(file: &str) -> String {
    format!("/v{LATEST}/{file}")
}

fn signing_key() -> KeyPair {
    // Match the release key even though minisign now defaults to SLH-DSA.
    KeyPair::generate_unencrypted_keypair(minisign::KeyAlgorithm::Ed25519).unwrap()
}

/// What the release workflow signs and uploads. The defaults are a valid release.
struct Release {
    key: KeyPair,
    program: Vec<u8>,
    /// The executable's name inside the archive.
    entry: &'static str,
    /// The tag and file name in the archive's signature.
    signed_as: (String, String),
    /// The archive digest listed in SHA256SUMS, when it is not the archive's own.
    listed_digest: Option<String>,
}

impl Release {
    fn new() -> Self {
        Self {
            key: signing_key(),
            program: program(LATEST),
            entry: PROGRAM,
            signed_as: (format!("v{LATEST}"), archive_name()),
            listed_digest: None,
        }
    }

    fn sign(key: &KeyPair, bytes: &[u8], tag: &str, file: &str) -> Reply {
        let comment = format!("forgemap tag={tag} file={file} sha256={}", hex(bytes));
        let signature = minisign::sign(None, &key.sk, bytes, Some(&comment), None).unwrap();
        Reply::Body(signature.to_string().into_bytes())
    }

    fn archive(&self) -> Vec<u8> {
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_size(self.program.len() as u64);
        header.set_mode(0o755);
        tar.append_data(&mut header, self.entry, &self.program[..])
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap()
    }

    /// Both lookup answers and the four assets.
    fn publish(&self) -> Replies {
        let name = archive_name();
        let archive = self.archive();
        let digest = self.listed_digest.clone().unwrap_or_else(|| hex(&archive));
        let sums = format!("{digest}  {name}\n").into_bytes();
        let latest = json!({"tag_name": format!("v{LATEST}")});
        let npm = json!({
            "version": LATEST,
            "optionalDependencies": {"@kirchdev/forgemap-win32-x64": LATEST},
        });
        let (tag, file) = &self.signed_as;
        HashMap::from([
            (
                "/releases/latest".into(),
                Reply::Body(latest.to_string().into()),
            ),
            (
                "/forgemap/latest".into(),
                Reply::Body(npm.to_string().into()),
            ),
            (
                download(&format!("{name}.sig")),
                Self::sign(&self.key, &archive, tag, file),
            ),
            (
                download("SHA256SUMS.sig"),
                Self::sign(&self.key, &sums, &format!("v{LATEST}"), "SHA256SUMS"),
            ),
            (download(&name), Reply::Body(archive)),
            (download("SHA256SUMS"), Reply::Body(sums)),
        ])
    }
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A temporary home with one forgemap installed in it.
struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    /// The installed executable.
    binary: PathBuf,
    env: Vec<(&'static str, PathBuf)>,
    path: Vec<PathBuf>,
    /// The updater's umask, when it is not this process's own.
    #[cfg(unix)]
    umask: Option<u32>,
}

impl Fixture {
    /// Installs the executable at `binary`, relative to the home.
    fn new(binary: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        // Like `dir`, private under any umask.
        platform::restrict_dir(temp.path()).unwrap();
        let root = platform::canonicalize(temp.path()).unwrap();
        let binary = format!("{binary}{}", std::env::consts::EXE_SUFFIX);
        let fixture = Self {
            binary: root.join(binary),
            path: vec![root.join("tools")],
            env: vec![],
            #[cfg(unix)]
            umask: None,
            _temp: temp,
            root,
        };
        fixture.dir("tools");
        fixture.parent(&fixture.binary);
        fs::copy(std::env::current_exe().unwrap(), &fixture.binary).unwrap();
        fixture
    }

    fn standalone() -> Self {
        Self::new(".local/bin/forgemap")
    }

    /// Installs the npm wrapper package in `modules` with its platform package beside it.
    /// `entry` is the script path Node was started with, which the wrapper passes on.
    fn npm(modules: &str, entry: &str) -> Self {
        let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "aarch64") => "darwin-arm64",
            ("macos", _) => "darwin-x64",
            ("windows", _) => "win32-x64",
            (_, "aarch64") => "linux-arm64",
            _ => "linux-x64",
        };
        let package = format!("{modules}/@kirchdev/forgemap-{platform}");
        let mut fixture = Self::new(&format!("{package}/bin/forgemap"));
        fixture.write(&format!("{package}/package.json"), "{}");
        fixture.write(
            &format!("{modules}/forgemap/bin/forgemap.mjs"),
            program(VERSION),
        );
        fixture
            .env
            .push(("FORGEMAP_NPM_BIN", fixture.root.join(entry)));
        fixture
    }

    /// npm's global prefix, with the standalone directory ahead of it on `PATH`.
    #[cfg(unix)]
    fn npm_global() -> Self {
        let mut fixture = Self::npm("prefix/lib/node_modules", "prefix/bin/forgemap");
        fixture.link(
            "../lib/node_modules/forgemap/bin/forgemap.mjs",
            "prefix/bin/forgemap",
        );
        fixture.path.insert(0, fixture.root.join("prefix/bin"));
        fixture.path.insert(0, fixture.root.join(".local/bin"));
        fixture
    }

    /// A Homebrew keg with the links `brew` makes for it, the way it lays out any prefix.
    #[cfg(unix)]
    fn homebrew() -> Self {
        let mut fixture = Self::new(&format!("brew/Cellar/forgemap/{VERSION}/bin/forgemap"));
        fixture.link(
            &format!("../Cellar/forgemap/{VERSION}"),
            "brew/opt/forgemap",
        );
        fixture.link(
            &format!("../Cellar/forgemap/{VERSION}/bin/forgemap"),
            "brew/bin/forgemap",
        );
        fixture.path.push(fixture.root.join("brew/bin"));
        fixture
    }

    /// Directories are 0755 under any umask: the updater refuses shared ones.
    fn dir(&self, path: &str) {
        platform::create_dir(&self.root.join(path), 0o755).unwrap();
    }

    fn parent(&self, path: &Path) {
        let parent = path.parent().unwrap().strip_prefix(&self.root).unwrap();
        self.dir(parent.to_str().unwrap());
    }

    fn write(&self, path: &str, text: impl AsRef<[u8]>) {
        let path = self.root.join(path);
        self.parent(&path);
        fs::write(&path, text).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    fn link(&self, to: &str, path: &str) {
        let path = self.root.join(path);
        self.parent(&path);
        symlink(to, path).unwrap();
    }

    /// A package manager which logs its arguments, answers `query` with `answer` and runs
    /// `act` for anything else.
    #[cfg(unix)]
    fn manager(&self, name: &str, query: &str, answer: &str, act: &str) {
        let root = self.root.display();
        self.write(
            &format!("tools/{name}"),
            format!(
                "#!/bin/sh\necho \"{name} $*\" >> '{root}/manager.log'\nif [ \"$*\" = '{query}' ]; then echo '{root}/{answer}'; exit; fi\ncd '{root}' && {act}\n"
            ),
        );
    }

    #[cfg(unix)]
    fn manager_calls(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("manager.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn command(&self, args: &str, server: &str, key: &KeyPair) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .args(["--exact", "self_update_tests::installed_cli"])
            .args(["--ignored", "--nocapture"])
            .env_clear()
            .envs(shim::environment())
            .env(ARGS_VAR, args)
            .env(release::TEST_KEY_VAR, key.pk.to_base64())
            .env("HOME", &self.root)
            .env("PATH", std::env::join_paths(&self.path).unwrap())
            .env("FORGEMAP_API_URL", server)
            .env("FORGEMAP_REGISTRY", server)
            .env("FORGEMAP_DOWNLOAD_URL", server)
            .env("FORGEMAP_TAP_URL", server)
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .current_dir(&self.root)
            .stdin(Stdio::null());
        #[cfg(unix)]
        if let Some(umask) = self.umask {
            // SAFETY: umask is async-signal-safe and cannot fail.
            unsafe {
                command.pre_exec(move || {
                    libc::umask(umask as libc::mode_t);
                    Ok(())
                });
            }
        }
        command
    }

    fn run(&self, args: &str, server: &str, key: &KeyPair) -> Output {
        let mut command = self.command(args, server, key);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        spawn(&mut command).wait_with_output().unwrap()
    }

    /// The installed executable is the original, still runs, and nothing lies beside it.
    fn assert_untouched(&self, case: &str) {
        let original = fs::read(std::env::current_exe().unwrap()).unwrap();
        assert!(fs::read(&self.binary).unwrap() == original, "{case}");
        let left: Vec<_> = fs::read_dir(self.binary.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n != PROGRAM && n != RECEIPT && n != ".forgemap.lock")
            .collect();
        assert!(left.is_empty(), "{case}: {left:?}");
        let key = signing_key();
        let again = self.run("--print", "http://127.0.0.1:9", &key);
        assert!(again.status.success(), "{case}: {}", stderr(&again));
    }
}

/// Another test's fork can briefly hold the just-copied executable open for writing.
fn spawn(command: &mut Command) -> std::process::Child {
    loop {
        match command.spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            child => return child.unwrap(),
        }
    }
}

/// Windows can hold the program that just exited for a moment longer.
#[cfg(windows)]
fn rename_when_released(from: &Path, to: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match fs::rename(from, to) {
            // ERROR_SHARING_VIOLATION
            Err(e) if e.raw_os_error() == Some(32) && std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            result => return result.unwrap(),
        }
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The `--json` report, which follows the test harness's own first line.
fn report(output: &Output) -> Value {
    let text = String::from_utf8_lossy(&output.stdout);
    let start = text
        .find('{')
        .unwrap_or_else(|| panic!("{text}{}", stderr(output)));
    serde_json::from_str(&text[start..]).unwrap()
}

#[test]
fn a_valid_release_replaces_the_standalone_binary() {
    let fixture = Fixture::standalone();
    let release = Release::new();
    let (server, requests) = serve(release.publish());

    let output = fixture.run("--yes", &server, &release.key);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stderr(&output).contains("verified install.sh"));
    assert!(
        !fixture
            .binary
            .with_file_name(format!(".{PROGRAM}.receipt"))
            .exists()
    );
    assert!(fs::read(&fixture.binary).unwrap() == program(LATEST));
    #[cfg(unix)]
    assert_eq!(fs::metadata(&fixture.binary).unwrap().mode() & 0o777, 0o755);
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.paths.len(), 5);
        assert_eq!(
            requests.github_versions,
            [("/releases/latest".to_owned(), "2026-03-10".to_owned())]
        );
    }
    // The program that has run the update. The next one deletes it.
    #[cfg(windows)]
    {
        let old = fixture.binary.with_extension("exe.old");
        let original = fs::read(std::env::current_exe().unwrap()).unwrap();
        assert!(fs::read(&old).unwrap() == original);
        rename_when_released(&fixture.binary, &old);
        fs::write(&fixture.binary, &original).unwrap();
        let output = fixture.run("--yes", &server, &release.key);
        assert!(output.status.success(), "{}", stderr(&output));
        assert!(fs::read(&old).unwrap() == original);
        assert!(fs::read(&fixture.binary).unwrap() == program(LATEST));
    }
}

#[test]
fn a_background_refresh_consumes_one_fresh_claim_even_if_offline() {
    let fixture = Fixture::standalone();
    fixture.dir(".cache/forgemap");
    let dir = fixture.root.join(".cache/forgemap");
    let marker = dir.join("update-check.attempt");
    let cache = dir.join("update-check.json");
    let release = Release::new();
    let (server, requests) = serve(release.publish());
    let refresh = |server: &str, ticket: &str| {
        let args = format!("{} {ticket}", crate::update_check::WORKER);
        let output = fixture.run(&args, server, &release.key);
        assert!(output.status.success(), "{}", stderr(&output));
    };

    fs::write(&marker, "expired").unwrap();
    fs::File::options()
        .write(true)
        .open(&marker)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(60))
        .unwrap();
    refresh(&server, "expired");
    fs::write(&marker, "new").unwrap();
    refresh(&server, "old");
    assert!(requests.lock().unwrap().paths.is_empty());
    assert!(!cache.exists());
    assert_eq!(fs::read(&marker).unwrap(), b"new");

    refresh(&server, "new");
    refresh(&server, "new");
    assert_eq!(requests.lock().unwrap().paths, ["/releases/latest"]);
    let saved = fs::read(&cache).unwrap();
    let data: Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(data["source"], "github");
    assert_eq!(data["latest"], LATEST);

    let (offline, attempts) = serve(HashMap::from([(
        "/releases/latest".into(),
        Reply::Status(503),
    )]));
    fs::write(&marker, "offline").unwrap();
    refresh(&offline, "offline");
    refresh(&offline, "offline");
    assert_eq!(attempts.lock().unwrap().paths, ["/releases/latest"]);
    assert_eq!(fs::read(&cache).unwrap(), saved);
    assert!(fs::read(&marker).unwrap().is_empty());
}

#[test]
fn competing_updates_fail_before_lookup() {
    let fixture = Fixture::standalone();
    let dir = fixture.binary.parent().unwrap();
    let lock = platform::lock_target(dir).unwrap();
    lock.lock().unwrap();
    let release = Release::new();
    let (server, requests) = serve(release.publish());
    let output = fixture.run("--yes", &server, &release.key);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("Another update is in progress"),
        "{}",
        stderr(&output)
    );
    assert!(requests.lock().unwrap().paths.is_empty());
    drop(lock);
    fixture.assert_untouched("busy");
}

#[test]
fn an_untrusted_receipt_cannot_fall_back_to_the_legacy_directory() {
    let fixture = Fixture::standalone();
    let receipt = fixture.binary.with_file_name(format!(".{PROGRAM}.receipt"));
    fs::write(&receipt, b"stale").unwrap();
    let release = Release::new();
    let (server, requests) = serve(release.publish());
    let output = fixture.run("--yes", &server, &release.key);
    assert_eq!(output.status.code(), Some(1));
    assert!(requests.lock().unwrap().paths.is_empty());
    assert_eq!(fs::read(&receipt).unwrap(), b"stale");
    fs::remove_file(receipt).unwrap();
    fixture.assert_untouched("conflicting receipt");
}

#[test]
fn manager_ownership_conflicts_with_a_standalone_record() {
    let fixture = Fixture::new(".cargo/bin/forgemap");
    let receipt = fixture.binary.with_file_name(format!(".{PROGRAM}.receipt"));
    fs::write(&receipt, b"record").unwrap();
    let release = Release::new();
    let (server, _) = serve(release.publish());
    let found = report(&fixture.run("--json", &server, &release.key));
    assert_eq!(found["install"]["kind"], "cargo");
    assert!(found["blocked"].as_str().unwrap().contains("Conflicting"));
    assert_eq!(fs::read(&receipt).unwrap(), b"record");
}

#[test]
fn a_retired_github_api_version_still_allows_a_signed_update() {
    let fixture = Fixture::standalone();
    let release = Release::new();
    let mut replies = release.publish();
    let path = "/releases/latest";
    let Some(Reply::Body(body)) = replies.remove(path) else {
        unreachable!()
    };
    replies.insert(path.into(), Reply::RetiredVersion(body));
    let (server, requests) = serve(replies);
    let output = fixture.run("--yes", &server, &release.key);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(fs::read(&fixture.binary).unwrap() == program(LATEST));
    let requests = requests.lock().unwrap();
    assert_eq!(requests.paths.len(), 6);
    assert_eq!(&requests.paths[..2], [path, path]);
    assert_eq!(
        requests.github_versions,
        [(path.to_owned(), "2026-03-10".to_owned())]
    );
}

#[test]
fn only_the_first_github_metadata_410_is_retried() {
    let latest = "/releases/latest";
    for (path, code, count) in [
        (latest.to_owned(), 410, 2),
        (latest.to_owned(), 400, 1),
        (latest.to_owned(), 403, 1),
        (download("SHA256SUMS"), 410, 1),
        ("/redirected".to_owned(), 410, 1),
    ] {
        let fixture = Fixture::standalone();
        let release = Release::new();
        let mut replies = release.publish();
        if path == "/redirected" {
            replies.insert(latest.into(), Reply::Redirect(path.clone()));
        }
        replies.insert(path.clone(), Reply::Status(code));
        let (server, requests) = serve(replies);
        let output = fixture.run("--yes", &server, &release.key);
        assert_eq!(output.status.code(), Some(1), "{path}: {code}");
        assert!(
            stderr(&output).contains(&format!("answered {code}")),
            "{}",
            stderr(&output)
        );
        let calls = requests.lock().unwrap();
        assert_eq!(
            calls.paths.iter().filter(|p| **p == path).count(),
            count,
            "{path}: {code}"
        );
        fixture.assert_untouched(&path);
    }
}

// Only install.sh writes a receipt.
#[cfg(unix)]
#[test]
fn a_standalone_binary_outside_the_home_keeps_its_receipt() {
    let fixture = Fixture::new("opt/forgemap");
    let receipt = fixture.root.join("opt").join(RECEIPT);
    fs::hard_link(&fixture.binary, &receipt).unwrap();
    let release = Release::new();
    let (server, _) = serve(release.publish());

    let output = fixture.run("--yes", &server, &release.key);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(fs::read(&fixture.binary).unwrap() == program(LATEST));
    assert!(crate::install::has_receipt(&fixture.binary));
}

#[test]
fn an_unauthentic_release_leaves_the_binary_untouched() {
    type Forge = fn(&mut Release);
    let other_key = |file: &str| {
        let mut release = Release::new();
        let mut replies = release.publish();
        let trusted = std::mem::replace(&mut release.key, signing_key());
        let forged = release.publish().remove(&download(file)).unwrap();
        replies.insert(download(file), forged);
        (replies, trusted)
    };
    let forged = |forge: Forge| {
        let mut release = Release::new();
        forge(&mut release);
        (release.publish(), release.key)
    };
    let unsigned = "not signed by the forgemap release key";
    let cases = [
        (
            "archive signature",
            other_key(&format!("{}.sig", archive_name())),
            unsigned,
        ),
        (
            "SHA256SUMS signature",
            other_key("SHA256SUMS.sig"),
            unsigned,
        ),
        (
            "checksum",
            forged(|r| r.listed_digest = Some("0".repeat(64))),
            "does not match the release's SHA256SUMS",
        ),
        (
            "signed version",
            forged(|r| r.signed_as.0 = "v0.9.0".into()),
            "signed for another release ('forgemap tag=v0.9.0",
        ),
        (
            "signed file name",
            forged(|r| r.signed_as.1 = "forgemap-riscv64.tar.gz".into()),
            "signed for another release",
        ),
        (
            "archived file name",
            forged(|r| r.entry = "other"),
            "expected one regular forgemap binary",
        ),
        (
            "reported version",
            forged(|r| r.program = program("0.9.0")),
            "did not report 1.1.0. Nothing was replaced.",
        ),
    ];
    for (case, (replies, key), message) in cases {
        let fixture = Fixture::standalone();
        let (server, _) = serve(replies);
        let output = fixture.run("--yes", &server, &key);
        assert_eq!(output.status.code(), Some(1), "{case}");
        assert!(
            stderr(&output).contains(message),
            "{case}: {}",
            stderr(&output)
        );
        fixture.assert_untouched(case);
    }
}

#[test]
fn a_failed_download_leaves_the_binary_untouched() {
    let elsewhere = || Reply::Redirect("https://example.invalid/forgemap".into());
    let plain = || Reply::Redirect("http://github.com/forgemap".into());
    let files = [
        archive_name(),
        format!("{}.sig", archive_name()),
        "SHA256SUMS".into(),
        "SHA256SUMS.sig".into(),
    ];
    let mut cases: Vec<(String, Option<Reply>, &str)> = vec![
        (
            archive_name(),
            Some(elsewhere()),
            "not a host forgemap downloads from",
        ),
        (archive_name(), Some(plain()), "over HTTPS only"),
        (
            archive_name(),
            Some(Reply::Redirect(download(&archive_name()))),
            "redirected too often",
        ),
    ];
    for file in files {
        let Some(Reply::Body(body)) = Release::new().publish().remove(&download(&file)) else {
            unreachable!()
        };
        cases.push((file.clone(), Some(Reply::Interrupted(body)), "127.0.0.1"));
        cases.push((file, None, "may still be being published"));
    }
    for (file, reply, message) in cases {
        let fixture = Fixture::standalone();
        let release = Release::new();
        let mut replies = release.publish();
        replies.remove(&download(&file));
        replies.extend(reply.map(|r| (download(&file), r)));
        let (server, _) = serve(replies);
        let output = fixture.run("--yes", &server, &release.key);
        let case = format!("{file}: {message}");
        assert_eq!(output.status.code(), Some(1), "{case}");
        assert!(
            stderr(&output).contains(message),
            "{case}: {}",
            stderr(&output)
        );
        fixture.assert_untouched(&case);
    }
}

/// Another program keeps the place that the running one has to move to.
#[cfg(windows)]
#[test]
fn a_replacement_that_cannot_keep_the_old_program_changes_nothing() {
    let fixture = Fixture::standalone();
    let old = fixture.binary.with_extension("exe.old");
    fs::create_dir(&old).unwrap();
    let release = Release::new();
    let (server, _) = serve(release.publish());

    let output = fixture.run("--yes", &server, &release.key);

    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("Cannot delete"),
        "{}",
        stderr(&output)
    );
    fs::remove_dir(old).unwrap();
    fixture.assert_untouched("old program");
}

/// Windows does not let a package manager replace the running program.
#[cfg(windows)]
#[test]
fn a_managed_install_names_the_command_to_run() {
    let mut cargo = Fixture::new("cargo/bin/forgemap");
    cargo.env.push(("CARGO_HOME", cargo.root.join("cargo")));
    let npm = Fixture::npm(
        "prefix/node_modules",
        "prefix/node_modules/forgemap/bin/forgemap.mjs",
    );
    npm.write("prefix/forgemap.cmd", "");
    for (kind, fixture, command) in [
        ("cargo", cargo, "cargo install --locked forgemap@1.1.0"),
        ("npm-global", npm, "npm install -g forgemap@1.1.0"),
    ] {
        let release = Release::new();
        let (server, _) = serve(release.publish());
        let found = report(&fixture.run("--json", &server, &release.key));
        assert_eq!(found["install"]["kind"], kind);
        assert_eq!(found["command"], command);
        assert_eq!(found["blocked"], Value::Null, "{kind}");

        let output = fixture.run("--yes", &server, &release.key);
        assert_eq!(output.status.code(), Some(1), "{kind}");
        assert!(String::from_utf8_lossy(&output.stdout).contains(command));
        assert!(
            stderr(&output).contains("Nothing was changed"),
            "{kind}: {}",
            stderr(&output)
        );
        fixture.assert_untouched(kind);

        let _ = fs::remove_dir_all(fixture.root.join(".cache"));
        let output = fixture.run("--print", "http://127.0.0.1:9", &release.key);
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let offline = "forgemap self-update --check";
        assert!(text.lines().any(|line| line == offline), "{text}");
    }
}

/// An npm release that went out without the Windows package would not start here.
#[cfg(windows)]
#[test]
fn an_npm_release_without_a_windows_package_is_not_offered() {
    let npm = Fixture::npm(
        "prefix/node_modules",
        "prefix/node_modules/forgemap/bin/forgemap.mjs",
    );
    npm.write("prefix/forgemap.cmd", "");
    let release = Release::new();
    let mut replies = release.publish();
    let latest = json!({
        "version": LATEST,
        "optionalDependencies": {"@kirchdev/forgemap-linux-x64": LATEST},
    });
    replies.insert(
        "/forgemap/latest".into(),
        Reply::Body(latest.to_string().into()),
    );
    let (server, _) = serve(replies);
    let found = report(&npm.run("--json", &server, &release.key));
    assert_eq!(found["outdated"], false);
    assert!(
        found["error"]
            .as_str()
            .unwrap()
            .contains("no npm package for Windows")
    );
    let output = npm.run("--check", &server, &release.key);
    assert_eq!(output.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("npm install"));
    // Nothing is recorded, so no notice names that version either.
    let output = npm.run("--print", "http://127.0.0.1:9", &release.key);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("npm install"));
}

// Uses a script that deletes itself. A Windows program cannot do that.
#[cfg(unix)]
#[test]
fn a_failed_replacement_leaves_the_binary_untouched() {
    let fixture = Fixture::standalone();
    let mut release = Release::new();
    // The staged file vanishes after its version check, so the final rename fails.
    release.program.extend(b"/bin/rm \"$0\"\n");
    let (server, _) = serve(release.publish());

    let output = fixture.run("--yes", &server, &release.key);

    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("No such file"),
        "{}",
        stderr(&output)
    );
    fixture.assert_untouched("rename");
}

#[test]
fn a_concurrent_update_is_not_overwritten() {
    let fixture = Fixture::standalone();
    let release = Release::new();
    let mut replies = release.publish();
    let file = download("SHA256SUMS");
    let Some(Reply::Body(sums)) = replies.remove(&file) else {
        unreachable!()
    };
    let target = fixture.binary.clone();
    let other_updater = move || {
        let staged = target.with_extension("other");
        fs::write(&staged, program("1.2.0")).unwrap();
        #[cfg(windows)]
        fs::rename(&target, target.with_extension("exe.old")).unwrap();
        fs::rename(staged, &target).unwrap();
    };
    replies.insert(file, Reply::After(Box::new(other_updater), sums));
    let (server, _) = serve(replies);

    let output = fixture.run("--yes", &server, &release.key);

    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("already contains a different binary"));
    assert!(fs::read(&fixture.binary).unwrap() == program("1.2.0"));
}

// The rest of the manager tests run an update through the package manager or switch away
// from it. `self-update` refuses both on Windows.

/// A supported install, the question which proves its manager owns it, and its update.
#[cfg(unix)]
struct Managed {
    kind: &'static str,
    fixture: Fixture,
    query: (&'static str, &'static str),
    update: &'static str,
    /// The program an update replaces.
    program: &'static str,
}

#[cfg(unix)]
fn managed_installs() -> Vec<Managed> {
    let npm = Managed {
        kind: "npm-global",
        fixture: Fixture::npm_global(),
        query: ("root -g", "prefix/lib/node_modules"),
        update: "npm install -g forgemap@1.1.0",
        program: "prefix/lib/node_modules/forgemap/bin/forgemap.mjs",
    };

    // pnpm links the package out of its virtual store and starts it from a shell shim.
    let mut pnpm = Fixture::npm(
        "pnpm/global/5/.pnpm/forgemap@1.0.0/node_modules",
        "pnpm/global/5/node_modules/forgemap/bin/forgemap.mjs",
    );
    pnpm.link(
        "../.pnpm/forgemap@1.0.0/node_modules/forgemap",
        "pnpm/global/5/node_modules/forgemap",
    );
    pnpm.write(
        "pnpm/forgemap",
        "#!/bin/sh\nbasedir=${0%/*}\nexec node \"$basedir/global/5/node_modules/forgemap/bin/forgemap.mjs\" \"$@\"\n",
    );
    pnpm.write("tools/node", "#!/bin/sh\nexec /bin/sh \"$@\"\n");
    pnpm.path.push(pnpm.root.join("pnpm"));
    pnpm.env.push(("PNPM_HOME", pnpm.root.join("pnpm")));
    let pnpm = Managed {
        kind: "pnpm-global",
        fixture: pnpm,
        query: ("root -g", "pnpm/global/5/node_modules"),
        update: "pnpm add -g forgemap@1.1.0",
        program: "pnpm/global/5/.pnpm/forgemap@1.0.0/node_modules/forgemap/bin/forgemap.mjs",
    };

    let mut yarn = Fixture::npm(".config/yarn/global/node_modules", ".yarn/bin/forgemap");
    yarn.link(
        "../../.config/yarn/global/node_modules/forgemap/bin/forgemap.mjs",
        ".yarn/bin/forgemap",
    );
    yarn.path.push(yarn.root.join(".yarn/bin"));
    let yarn = Managed {
        kind: "yarn-global",
        fixture: yarn,
        query: ("global dir", ".config/yarn/global"),
        update: "yarn global add forgemap@1.1.0",
        program: ".config/yarn/global/node_modules/forgemap/bin/forgemap.mjs",
    };

    let mut bun = Fixture::npm(".bun/install/global/node_modules", ".bun/bin/forgemap");
    bun.link(
        "../install/global/node_modules/forgemap/bin/forgemap.mjs",
        ".bun/bin/forgemap",
    );
    bun.path.push(bun.root.join(".bun/bin"));
    let bun = Managed {
        kind: "bun-global",
        fixture: bun,
        query: ("pm bin -g", ".bun/bin"),
        update: "bun add -g forgemap@1.1.0",
        program: ".bun/install/global/node_modules/forgemap/bin/forgemap.mjs",
    };

    // Volta's own launcher says nothing about the package, so none is on PATH here.
    let image = ".volta/tools/image/packages/forgemap";
    let volta = Fixture::npm(
        &format!("{image}/lib/node_modules"),
        &format!("{image}/bin/forgemap"),
    );
    volta.link(
        "../lib/node_modules/forgemap/bin/forgemap.mjs",
        &format!("{image}/bin/forgemap"),
    );
    let volta = Managed {
        kind: "volta",
        fixture: volta,
        query: (
            "which forgemap",
            ".volta/tools/image/packages/forgemap/bin/forgemap",
        ),
        update: "volta install forgemap@1.1.0",
        program: ".volta/tools/image/packages/forgemap/lib/node_modules/forgemap/bin/forgemap.mjs",
    };

    let mut cargo = Fixture::new("cargo/bin/forgemap");
    cargo.env.push(("CARGO_HOME", cargo.root.join("cargo")));
    let cargo = Managed {
        kind: "cargo",
        fixture: cargo,
        query: ("", ""),
        update: "cargo install --locked forgemap@1.1.0",
        program: "cargo/bin/forgemap",
    };
    vec![npm, pnpm, yarn, bun, volta, cargo]
}

#[cfg(unix)]
#[test]
fn each_manager_is_recognised_and_runs_its_own_update() {
    for install in managed_installs() {
        let Managed {
            kind,
            fixture,
            query: (query, answer),
            update,
            program: installed,
        } = install;
        let name = update.split(' ').next().unwrap();
        fixture.write("next", program(LATEST));
        let act = format!("/bin/mv -f next '{installed}'");
        fixture.manager(name, query, answer, &act);
        let release = Release::new();
        let (server, requests) = serve(release.publish());

        let found = report(&fixture.run("--json", &server, &release.key));
        assert_eq!(found["install"]["kind"], kind);
        assert_eq!(found["command"], update);
        assert_eq!(found["blocked"], Value::Null, "{kind}");
        assert_eq!(found["outdated"], true, "{kind}");
        assert!(fixture.manager_calls().is_empty(), "{kind}");

        let output = fixture.run("--yes", &server, &release.key);
        assert!(output.status.success(), "{kind}: {}", stderr(&output));
        assert_eq!(fixture.manager_calls().last().unwrap(), update);
        // Each channel is asked for the version it can supply, and nothing is downloaded.
        let lookup = if kind == "cargo" {
            "/releases/latest"
        } else {
            "/forgemap/latest"
        };
        let requests = requests.lock().unwrap();
        assert_eq!(requests.paths, [lookup, lookup], "{kind}");
        if kind != "cargo" {
            assert!(requests.github_versions.is_empty(), "{kind}");
        }
    }
}

#[cfg(unix)]
#[test]
fn a_manager_that_owns_another_install_is_not_run() {
    let fixture = Fixture::npm_global();
    fixture.dir("other/forgemap");
    fixture.manager("npm", "root -g", "other", "exit 0");
    let release = Release::new();
    let (server, _) = serve(release.publish());

    let output = fixture.run("--yes", &server, &release.key);

    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("owns a different install"));
    assert_eq!(fixture.manager_calls(), ["npm root -g"]);
}

#[cfg(unix)]
#[test]
fn a_manager_that_keeps_the_old_version_is_reported() {
    let fixture = Fixture::npm_global();
    fixture.manager("npm", "root -g", "prefix/lib/node_modules", "exit 0");
    let release = Release::new();
    let (server, _) = serve(release.publish());

    let output = fixture.run("--yes", &server, &release.key);

    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("reports 1.0.0"),
        "{}",
        stderr(&output)
    );
}

#[cfg(unix)]
const BREW_COMMAND: &str = "brew update && brew upgrade kirchdev/tap/forgemap";
#[cfg(unix)]
const BREW_QUERY: &str = "--prefix kirchdev/tap/forgemap";

/// The tap's formula for `version`, with the lines the updater has to pick it out of.
#[cfg(unix)]
fn formula(version: &str) -> Reply {
    let url = format!("https://github.com/kirchDev/forgemap/releases/download/v{version}");
    Reply::Body(
        format!(
            "class Forgemap < Formula\n  homepage \"https://github.com/kirchDev/forgemap\"\n  on_macos do\n    url \"{url}/forgemap-aarch64-apple-darwin.tar.gz\"\n  end\n  on_linux do\n    url \"{url}/forgemap-x86_64-unknown-linux-musl.tar.gz\"\n  end\nend\n"
        )
        .into_bytes(),
    )
}

#[cfg(unix)]
const FORMULA_PATH: &str = "/Formula/forgemap.rb";

/// `brew upgrade` as Homebrew does it: a new keg, the links moved to it, the old keg removed.
#[cfg(unix)]
fn brew_upgrades_to(fixture: &Fixture, version: &str) {
    fixture.write("next", program(version));
    fixture.manager(
        "brew",
        BREW_QUERY,
        "brew/opt/forgemap",
        &format!(
            "if [ \"$1\" = upgrade ]; then echo \"ask=$HOMEBREW_NO_ASK\" >> manager.log; /bin/mkdir -p brew/Cellar/forgemap/{version}/bin && /bin/mv next brew/Cellar/forgemap/{version}/bin/forgemap && /bin/rm -r brew/Cellar/forgemap/{VERSION} brew/opt/forgemap && /bin/ln -s ../Cellar/forgemap/{version} brew/opt/forgemap; fi"
        ),
    );
}

#[cfg(unix)]
#[test]
fn a_homebrew_install_is_updated_by_brew() {
    let fixture = Fixture::homebrew();
    brew_upgrades_to(&fixture, LATEST);
    let release = Release::new();
    let mut replies = release.publish();
    replies.insert(FORMULA_PATH.into(), formula(LATEST));
    let (server, requests) = serve(replies);

    let offline = fixture.run("--print", "http://127.0.0.1:9", &release.key);
    assert!(String::from_utf8_lossy(&offline.stdout).contains(BREW_COMMAND));
    let found = report(&fixture.run("--json", &server, &release.key));
    assert_eq!(found["install"]["kind"], "homebrew");
    assert_eq!(found["command"], BREW_COMMAND);
    assert_eq!(found["blocked"], Value::Null);
    assert_eq!(found["latest"], LATEST);
    assert!(fixture.manager_calls().is_empty());

    let output = fixture.run("--yes", &server, &release.key);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        fixture.manager_calls(),
        [
            "brew --prefix kirchdev/tap/forgemap",
            "brew update",
            "brew upgrade kirchdev/tap/forgemap",
            "ask=1"
        ]
    );
    let requests = requests.lock().unwrap();
    assert_eq!(requests.paths, [FORMULA_PATH, FORMULA_PATH]);
    assert!(requests.github_versions.is_empty());
}

#[cfg(unix)]
#[test]
fn a_tap_updated_after_the_lookup_is_no_failure() {
    let fixture = Fixture::homebrew();
    brew_upgrades_to(&fixture, "1.2.0");
    let release = Release::new();
    let mut replies = release.publish();
    replies.insert(FORMULA_PATH.into(), formula(LATEST));
    let (server, _) = serve(replies);

    let output = fixture.run("--yes", &server, &release.key);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(String::from_utf8_lossy(&output.stdout).contains("Updated forgemap to v1.2.0."));
}

#[cfg(unix)]
#[test]
fn a_release_the_tap_does_not_carry_yet_is_no_homebrew_update() {
    let fixture = Fixture::homebrew();
    let release = Release::new();
    let mut replies = release.publish();
    replies.insert(FORMULA_PATH.into(), formula(VERSION));
    let (server, _) = serve(replies);

    let output = fixture.run("--yes", &server, &release.key);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(String::from_utf8_lossy(&output.stdout).contains("is up to date"));
    fixture.assert_untouched("tap lag");
}

#[cfg(unix)]
#[test]
fn a_homebrew_downgrade_is_refused_before_brew_runs() {
    let fixture = Fixture::homebrew();
    // `brew upgrade` succeeds and keeps a version newer than the formula. The stand-in
    // can answer `--version`, which the test executable cannot.
    fixture.write("same", program(VERSION));
    fixture.manager(
        "brew",
        BREW_QUERY,
        "brew/opt/forgemap",
        "if [ -e same ]; then /bin/mv -f same brew/opt/forgemap/bin/forgemap; fi",
    );
    let release = Release::new();
    let mut replies = release.publish();
    replies.insert(FORMULA_PATH.into(), formula("0.9.0"));
    let (server, _) = serve(replies);

    let output = fixture.run("--force --yes", &server, &release.key);

    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("`brew upgrade` cannot downgrade"),
        "{}",
        stderr(&output)
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Updated"));
    assert!(fixture.manager_calls().is_empty());
    fixture.assert_untouched("downgrade");

    // Without --force an older formula is no update, as for the other channels.
    let output = fixture.run("--yes", &server, &release.key);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(String::from_utf8_lossy(&output.stdout).contains("is up to date"));
}

#[cfg(unix)]
#[test]
fn a_homebrew_update_needs_brew_on_the_path() {
    let fixture = Fixture::homebrew();
    let release = Release::new();
    let mut replies = release.publish();
    replies.insert(FORMULA_PATH.into(), formula(LATEST));
    let (server, _) = serve(replies);

    let output = fixture.run("--yes", &server, &release.key);

    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("Could not run brew"));
    fixture.assert_untouched("no brew");
}

#[cfg(unix)]
#[test]
fn a_failed_homebrew_update_leaves_the_keg_untouched() {
    let no_version = Reply::Body(b"class Forgemap < Formula\nend\n".to_vec());
    let cases = [
        (
            "no version",
            no_version,
            "brew/opt/forgemap",
            "exit 0",
            "named no release",
            1,
        ),
        (
            "other prefix",
            formula(LATEST),
            "other",
            "exit 0",
            "owns a different install",
            1,
        ),
        (
            "brew update",
            formula(LATEST),
            "brew/opt/forgemap",
            "exit 3",
            "",
            3,
        ),
        (
            "pinned",
            formula(LATEST),
            "brew/opt/forgemap",
            "exit 0",
            "may be pinned",
            1,
        ),
    ];
    for (case, reply, prefix, act, message, code) in cases {
        let fixture = Fixture::homebrew();
        // A receipt does not turn a keg into a standalone install.
        fs::hard_link(&fixture.binary, fixture.binary.with_file_name(RECEIPT)).unwrap();
        // Another Homebrew's forgemap, which the `brew` on PATH may answer for.
        fixture.write("other/bin/forgemap", program(LATEST));
        fixture.manager("brew", BREW_QUERY, prefix, act);
        let release = Release::new();
        let mut replies = release.publish();
        replies.insert(FORMULA_PATH.into(), reply);
        let (server, requests) = serve(replies);

        let output = fixture.run("--yes", &server, &release.key);

        assert_eq!(output.status.code(), Some(code), "{case}");
        assert!(
            stderr(&output).contains(message),
            "{case}: {}",
            stderr(&output)
        );
        assert_eq!(requests.lock().unwrap().paths, [FORMULA_PATH], "{case}");
        fixture.assert_untouched(case);
    }
}

#[test]
fn the_standalone_install_is_recognised() {
    let fixture = Fixture::standalone();
    let release = Release::new();
    let (server, _) = serve(release.publish());
    let found = report(&fixture.run("--json", &server, &release.key));
    assert_eq!(found["install"]["kind"], "curl");
    assert_eq!(found["command"], "forgemap self-update");
    assert_eq!(found["blocked"], Value::Null);
}

#[test]
fn other_installs_block_the_update() {
    let mut mismatched = Fixture::new("somewhere/forgemap");
    mismatched
        .env
        .push(("FORGEMAP_NPM_BIN", mismatched.root.join("missing")));
    let cases = [
        ("unknown", Fixture::new("somewhere/forgemap")),
        ("unknown", mismatched),
        ("unknown", Fixture::new("app/node_modules/x/bin/forgemap")),
        (
            "project",
            Fixture::npm(
                "app/node_modules",
                "app/node_modules/forgemap/bin/forgemap.mjs",
            ),
        ),
        (
            "ephemeral",
            Fixture::npm(
                ".npm/_npx/1a2b/node_modules",
                ".npm/_npx/1a2b/node_modules/forgemap/bin/forgemap.mjs",
            ),
        ),
    ];
    for (kind, fixture) in cases {
        let release = Release::new();
        let (server, requests) = serve(release.publish());

        let found = report(&fixture.run("--json", &server, &release.key));
        assert_eq!(found["install"]["kind"], kind);
        assert_eq!(found["command"], Value::Null, "{kind}");
        assert_eq!(found["blocked"], found["install"]["reason"], "{kind}");

        let output = fixture.run("--yes", &server, &release.key);
        assert_eq!(output.status.code(), Some(1), "{kind}");
        let reason = found["blocked"].as_str().unwrap();
        assert!(
            stderr(&output).contains(reason),
            "{kind}: {}",
            stderr(&output)
        );
        assert!(
            !requests
                .lock()
                .unwrap()
                .paths
                .iter()
                .any(|r| r.contains("/v")),
            "{kind}"
        );
        let original = fs::read(std::env::current_exe().unwrap()).unwrap();
        assert!(fs::read(&fixture.binary).unwrap() == original, "{kind}");
    }
}

/// Runs `self-update` on a terminal and picks the first choice, the standalone binary.
#[cfg(unix)]
fn choose_standalone(fixture: &Fixture, server: &str, key: &KeyPair) -> (Option<i32>, String) {
    let (mut terminal, side) = {
        let (mut a, mut b) = (-1, -1);
        use std::ptr::null_mut as null;
        // SAFETY: both descriptors are out-parameters; the name, modes and size are optional.
        assert_eq!(
            unsafe { libc::openpty(&mut a, &mut b, null(), null(), null()) },
            0
        );
        // SAFETY: openpty succeeded, so both are open and owned here alone.
        unsafe { (fs::File::from_raw_fd(a), OwnedFd::from_raw_fd(b)) }
    };
    for fd in [terminal.as_raw_fd(), side.as_raw_fd()] {
        // SAFETY: an open descriptor; a child of another test must not keep it open.
        assert_eq!(
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
            0
        );
    }
    let mut command = fixture.command("--force", server, key);
    command
        .env("TERM", "xterm")
        .stdin(side.try_clone().unwrap())
        .stdout(Stdio::null())
        .stderr(side);
    let mut child = spawn(&mut command);
    drop(command); // the last copy of the child's side, so reading ends with the child

    let mut screen = Vec::new();
    let mut answered = false;
    let mut buffer = [0; 4096];
    // Linux reports the closed side as an error, macOS as the end of the file.
    while let Ok(read @ 1..) = terminal.read(&mut buffer) {
        screen.extend_from_slice(&buffer[..read]);
        if !answered && String::from_utf8_lossy(&screen).contains("Cancel") {
            // Cancel is preselected; one step down wraps around to the first choice.
            terminal.write_all(b"j\r").unwrap();
            answered = true;
        }
    }
    let status = child.wait().unwrap();
    (status.code(), String::from_utf8_lossy(&screen).into_owned())
}

#[cfg(unix)]
const REMOVE_NPM: &str = "/bin/rm -r prefix/bin/forgemap prefix/lib/node_modules";

#[cfg(unix)]
#[test]
fn switching_from_npm_installs_the_standalone_binary() {
    let fixture = Fixture::npm_global();
    fixture.manager("npm", "root -g", "prefix/lib/node_modules", REMOVE_NPM);
    let release = Release::new();
    let (server, _) = serve(release.publish());

    fixture.dir(".local/bin");
    let (code, screen) = choose_standalone(&fixture, &server, &release.key);

    assert_eq!(code, Some(0), "{screen}");
    assert!(fs::read(fixture.root.join(".local/bin/forgemap")).unwrap() == program(LATEST));
    assert_eq!(
        fixture.manager_calls().last().unwrap(),
        "npm uninstall -g forgemap"
    );
    assert!(!fixture.root.join("prefix/bin/forgemap").exists());
}

#[cfg(unix)]
#[test]
fn a_failed_switch_keeps_the_npm_install() {
    type Break = fn(&mut Fixture, &mut Release);
    let cases: [(Break, &str, bool); 5] = [
        (
            |_, r| r.listed_digest = Some("0".repeat(64)),
            "does not match",
            false,
        ),
        (
            |f, _| {
                f.path.remove(0);
            },
            "must be on PATH",
            false,
        ),
        (
            |f, _| {
                f.write("first/forgemap", program("0.1.0"));
                f.path.insert(0, f.root.join("first"));
            },
            "would shadow the standalone binary",
            false,
        ),
        (
            |f, _| f.manager("npm", "root -g", "prefix/lib/node_modules", "exit 1"),
            "Removal failed",
            true,
        ),
        (
            |f, _| f.manager("npm", "root -g", "prefix/lib/node_modules", "exit 0"),
            "another launcher remains after npm removal",
            true,
        ),
    ];
    for (break_it, message, installed) in cases {
        let mut fixture = Fixture::npm_global();
        fixture.manager("npm", "root -g", "prefix/lib/node_modules", REMOVE_NPM);
        let mut release = Release::new();
        break_it(&mut fixture, &mut release);
        let (server, _) = serve(release.publish());

        let (code, screen) = choose_standalone(&fixture, &server, &release.key);

        assert_eq!(code, Some(1), "{message}: {screen}");
        assert!(screen.contains(message), "{message}: {screen}");
        let uninstalled = fixture
            .manager_calls()
            .contains(&"npm uninstall -g forgemap".into());
        assert_eq!(uninstalled, installed, "{message}");
        let standalone = fixture.root.join(".local/bin/forgemap");
        assert_eq!(standalone.exists(), installed, "{message}");
        assert!(fixture.root.join("prefix/bin/forgemap").exists());
        fixture.assert_untouched(message);
    }
}

#[cfg(unix)]
#[test]
fn an_npm_install_that_changes_during_the_switch_is_not_removed() {
    let fixture = Fixture::npm_global();
    // npm names this install when first asked and another one after the download.
    fixture.manager(
        "npm",
        "",
        "",
        "if [ -e asked ]; then echo \"$PWD/other\"; else : > asked; echo \"$PWD/prefix/lib/node_modules\"; fi",
    );
    let release = Release::new();
    let (server, _) = serve(release.publish());

    let (code, screen) = choose_standalone(&fixture, &server, &release.key);

    assert_eq!(code, Some(1), "{screen}");
    assert!(
        screen.contains("install changed before removal"),
        "{screen}"
    );
    assert_eq!(fixture.manager_calls(), ["npm root -g", "npm root -g"]);
    assert!(fixture.root.join(".local/bin/forgemap").exists());
    fixture.assert_untouched("changed install");
}

#[cfg(unix)]
#[test]
fn switching_creates_a_private_standalone_directory_under_any_umask() {
    for umask in [0o002, 0o022, 0o077] {
        let mut fixture = Fixture::npm_global();
        fixture.umask = Some(umask);
        fixture.manager("npm", "root -g", "prefix/lib/node_modules", REMOVE_NPM);
        let release = Release::new();
        let (server, _) = serve(release.publish());

        let (code, screen) = choose_standalone(&fixture, &server, &release.key);

        assert_eq!(code, Some(0), "{umask:03o}: {screen}");
        for created in [".local", ".local/bin"] {
            let mode = fs::metadata(fixture.root.join(created)).unwrap().mode();
            let expected = 0o755 & !umask;
            assert_eq!(mode & 0o777, expected, "{umask:03o}: {created}");
        }
    }
}

#[cfg(unix)]
#[test]
fn switching_refuses_a_shared_standalone_directory_and_keeps_its_mode() {
    let fixture = Fixture::npm_global();
    fixture.manager("npm", "root -g", "prefix/lib/node_modules", REMOVE_NPM);
    fixture.dir(".local/bin");
    let shared = fixture.root.join(".local/bin");
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o775)).unwrap();
    let release = Release::new();
    let (server, _) = serve(release.publish());

    let (code, screen) = choose_standalone(&fixture, &server, &release.key);

    assert_eq!(code, Some(1), "{screen}");
    assert!(screen.contains("is writable by other users"), "{screen}");
    assert_eq!(fs::metadata(&shared).unwrap().mode() & 0o777, 0o775);
    assert_eq!(fixture.manager_calls(), ["npm root -g"]);
    fixture.assert_untouched("shared directory");
}
