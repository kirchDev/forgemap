//! Install ownership and manager commands, adapted from kirchDev/gitignore-sync (MIT).
use anyhow::{Context, Result, bail, ensure};
use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::update_files::read_plain;
use serde::Serialize;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Curl,
    Cargo,
    Homebrew,
    NpmGlobal,
    PnpmGlobal,
    YarnGlobal,
    BunGlobal,
    Volta,
    Project,
    Ephemeral,
    Linked,
    Unknown,
}

pub struct Install {
    pub kind: Kind,
    pub binary: PathBuf,
    pub wrapper: Option<PathBuf>,
    pub shim: Option<PathBuf>,
    pub writable: bool,
}

fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

pub fn standalone_dir() -> Option<PathBuf> {
    env_path("HOME").map(|h| h.join(".local/bin"))
}

pub const RECEIPT: &str = ".forgemap-standalone";

pub fn has_receipt(binary: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Some(dir) = binary.parent() else {
        return false;
    };
    match (
        binary.symlink_metadata(),
        dir.join(RECEIPT).symlink_metadata(),
    ) {
        (Ok(exe), Ok(receipt)) => {
            receipt.is_file() && exe.dev() == receipt.dev() && exe.ino() == receipt.ino()
        }
        _ => false,
    }
}

/// The full name, so that `brew` never picks a formula of another tap.
const FORMULA: &str = "kirchdev/tap/forgemap";

/// The rack `<prefix>/Cellar/forgemap` of a keg's `<version>/bin/forgemap`, whatever the prefix.
fn homebrew_rack(binary: &Path) -> Option<&Path> {
    let rack = binary.ancestors().nth(3)?;
    (binary.ends_with("bin/forgemap") && rack.ends_with("Cellar/forgemap")).then_some(rack)
}

fn generation(s: &str) -> bool {
    let n = s.strip_prefix('v').unwrap_or(s);
    !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit())
}

fn managed_kind(shim: &Path, root: &Path) -> Kind {
    let path = root.to_string_lossy();
    let parts: Vec<_> = path.split('/').collect();
    let under = |name| env_path(name).is_some_and(|p| shim.starts_with(&p) || root.starts_with(p));
    if [shim, root].iter().any(|p| {
        p.components()
            .any(|c| c.as_os_str() == "_npx" || c.as_os_str() == "dlx")
            || p.to_string_lossy().contains("/install/cache/")
    }) {
        return Kind::Ephemeral;
    }
    if under("VOLTA_HOME") || parts.contains(&".volta") {
        return Kind::Volta;
    }
    if under("BUN_INSTALL") || path.contains("/.bun/install/global/") {
        return Kind::BunGlobal;
    }
    let store = parts
        .windows(3)
        .any(|p| p[0] == "store" && generation(p[1]) && p[2] == "links");
    let is_global = |path: &Path| {
        let path = path.to_string_lossy();
        path.split('/')
            .zip(path.split('/').skip(1))
            .any(|(parent, child)| parent == "global" && generation(child))
    };
    if is_global(shim)
        || is_global(root)
        || env_path("PNPM_HOME")
            .is_some_and(|p| shim.starts_with(&p) && !shim.starts_with(p.join("store")))
    {
        return Kind::PnpmGlobal;
    }
    if store {
        return Kind::Unknown;
    }
    if parts.contains(&"yarn") && parts.contains(&"global") {
        return Kind::YarnGlobal;
    }
    if root
        .parent()
        .and_then(Path::parent)
        .is_some_and(|p| p.ends_with("lib") && !p.join("package.json").exists())
        || under("npm_config_prefix")
    {
        return Kind::NpmGlobal;
    }
    Kind::Project
}

fn wrapper_root(shim: &Path, binary: &Path) -> Option<PathBuf> {
    let real = shim.canonicalize().ok()?;
    let root = real.parent()?.parent()?;
    if !root.ends_with("node_modules/forgemap") || real != root.join("bin/forgemap.mjs") {
        return None;
    }
    // Resolve the platform package as Node would from this wrapper, including a hoisted dependency.
    let platform = match (env::consts::OS, env::consts::ARCH) {
        ("macos", "aarch64") => "darwin-arm64",
        ("macos", "x86_64") => "darwin-x64",
        ("linux", "aarch64") => "linux-arm64",
        ("linux", "x86_64") => "linux-x64",
        _ => return None,
    };
    let package = format!("@kirchdev/forgemap-{platform}");
    let platform = root
        .ancestors()
        .map(|dir| dir.join("node_modules").join(&package))
        .find(|p| p.join("package.json").is_file())?;
    (platform.join("bin/forgemap").canonicalize().ok()? == binary).then(|| root.to_owned())
}

impl Install {
    pub fn current() -> Result<Self> {
        let binary = env::current_exe()?.canonicalize()?;
        let shim = env::var_os("FORGEMAP_NPM_BIN").map(PathBuf::from);
        let wrapper = shim.as_deref().and_then(|p| wrapper_root(p, &binary));
        let dir = binary.parent().context("missing binary directory")?;
        let cargo = env_path("CARGO_HOME").or_else(|| env_path("HOME").map(|p| p.join(".cargo")));
        let kind = if crate::VERSION.contains("-dev.") {
            Kind::Linked
        } else if let Some(shim) = &shim {
            wrapper
                .as_ref()
                .map_or(Kind::Unknown, |root| managed_kind(shim, root))
        } else if binary.components().any(|c| c.as_os_str() == "node_modules") {
            Kind::Unknown
        } else if homebrew_rack(&binary).is_some() {
            Kind::Homebrew
        } else if binary.ends_with("forgemap")
            && cargo
                .and_then(|p| p.join("bin").canonicalize().ok())
                .as_deref()
                == Some(dir)
        {
            Kind::Cargo
        } else if binary.ends_with("forgemap")
            && (standalone_dir()
                .and_then(|p| p.canonicalize().ok())
                .as_deref()
                == Some(dir)
                || has_receipt(&binary))
        {
            Kind::Curl
        } else {
            Kind::Unknown
        };
        let writable = matches!(
            kind,
            Kind::Cargo
                | Kind::Curl
                | Kind::Homebrew
                | Kind::BunGlobal
                | Kind::NpmGlobal
                | Kind::PnpmGlobal
                | Kind::YarnGlobal
                | Kind::Volta
        ) && writable(
            wrapper
                .as_deref()
                .and_then(Path::parent)
                .or_else(|| homebrew_rack(&binary))
                .unwrap_or(dir),
        );
        Ok(Self {
            kind,
            binary,
            wrapper,
            shim,
            writable,
        })
    }

    pub fn manager(&self) -> Option<&'static str> {
        match self.kind {
            Kind::NpmGlobal => Some("npm"),
            Kind::PnpmGlobal => Some("pnpm"),
            Kind::BunGlobal => Some("bun"),
            Kind::YarnGlobal => Some("yarn"),
            Kind::Volta => Some("volta"),
            Kind::Cargo => Some("cargo"),
            Kind::Homebrew => Some("brew"),
            _ => None,
        }
    }

    pub fn source(&self) -> &'static str {
        match self.kind {
            Kind::Homebrew => "homebrew",
            Kind::NpmGlobal
            | Kind::PnpmGlobal
            | Kind::BunGlobal
            | Kind::YarnGlobal
            | Kind::Volta => "npm",
            _ => "github",
        }
    }

    pub fn reason(&self) -> &'static str {
        match self.kind {
            Kind::Linked => "This is a dev build, update it with git",
            Kind::Project => "This is a project dependency, update its package.json",
            Kind::Ephemeral => "This one-off cache is discarded after the run",
            Kind::Unknown => "The install layout was not recognised",
            Kind::Cargo => "Cargo's bin directory",
            Kind::Homebrew => "Homebrew's Cellar",
            Kind::Curl => "The standalone install directory",
            Kind::Volta => "Volta's package image",
            Kind::NpmGlobal => "npm's global node_modules",
            Kind::PnpmGlobal => "pnpm's global store",
            Kind::BunGlobal => "bun's global install directory",
            Kind::YarnGlobal => "yarn's global node_modules",
        }
    }

    pub fn blocker(&self) -> Option<String> {
        match self.kind {
            Kind::Unknown | Kind::Ephemeral | Kind::Project | Kind::Linked => {
                Some(self.reason().into())
            }
            _ if !self.writable => {
                Some("The install directory is not writable by this user".into())
            }
            Kind::Curl if crate::release::target().is_none() => {
                Some("No standalone release for this platform".into())
            }
            Kind::Curl => crate::release::key_blocker().or_else(|| {
                private_dir(self.binary.parent()?)
                    .err()
                    .map(|e| e.to_string())
            }),
            _ => None,
        }
    }

    pub fn args(&self, version: &str) -> Vec<String> {
        let words: &[&str] = match self.kind {
            Kind::PnpmGlobal | Kind::BunGlobal => &["add", "-g"],
            Kind::NpmGlobal => &["install", "-g"],
            Kind::Volta => &["install"],
            Kind::YarnGlobal => &["global", "add"],
            Kind::Cargo => &["install", "--locked"],
            // A formula has one version, the tap's.
            Kind::Homebrew => return vec!["upgrade".into(), FORMULA.into()],
            _ => return vec![],
        };
        words
            .iter()
            .map(|s| s.to_string())
            .chain([format!("forgemap@{version}")])
            .collect()
    }

    pub fn command(&self, version: Option<&str>) -> Option<String> {
        if self.kind == Kind::Curl {
            return Some("forgemap self-update".into());
        }
        if self.kind == Kind::Homebrew {
            // `brew upgrade` alone may use a copy of the tap that is a day old.
            return Some(format!("brew update && brew upgrade {FORMULA}"));
        }
        let manager = self.manager()?;
        // With no advertised version offline, delegate resolution to the same updater.
        Some(version.map_or_else(
            || "forgemap self-update --yes".into(),
            |v| format!("{manager} {}", self.args(v).join(" ")),
        ))
    }

    pub fn removal(&self) -> &[&str] {
        match self.kind {
            Kind::NpmGlobal => &["uninstall", "-g", "forgemap"],
            Kind::PnpmGlobal | Kind::BunGlobal => &["remove", "-g", "forgemap"],
            Kind::YarnGlobal => &["global", "remove", "forgemap"],
            Kind::Volta => &["uninstall", "forgemap"],
            _ => &[],
        }
    }

    // Before allowing a global mutation, ask the manager on PATH which prefix it owns.
    // Returns the launcher that outlives an update where the manager names one.
    pub fn check_manager(&self) -> Result<Option<PathBuf>> {
        let (args, relative): (&[&str], &str) = match self.kind {
            Kind::NpmGlobal | Kind::PnpmGlobal => (&["root", "-g"], "forgemap"),
            Kind::YarnGlobal => (&["global", "dir"], "node_modules/forgemap"),
            Kind::Volta => (&["which", "forgemap"], ""),
            Kind::BunGlobal => (&["pm", "bin", "-g"], "forgemap"),
            Kind::Homebrew => (&["--prefix", FORMULA], "bin/forgemap"),
            _ => return Ok(None),
        };
        let manager = self.manager().unwrap();
        let result = Command::new(manager)
            .args(args)
            .output()
            .with_context(|| format!("Could not run {manager}"))?;
        let answer = PathBuf::from(std::str::from_utf8(&result.stdout)?.trim());
        ensure!(
            result.status.success() && answer.is_absolute(),
            "The package manager did not identify this install"
        );
        let target = answer.join(relative);
        let owned = if self.kind == Kind::Volta {
            self.owns_entry(&answer)
        } else if self.kind == Kind::BunGlobal {
            self.owns_entry(&target)
        } else if self.kind == Kind::Homebrew {
            target.canonicalize().ok().as_ref() == Some(&self.binary)
        } else {
            target.canonicalize().ok().as_ref() == self.wrapper.as_ref()
        };
        ensure!(
            owned,
            "The package manager on PATH owns a different install"
        );
        Ok((self.kind == Kind::Homebrew).then_some(target))
    }

    pub fn owns_entry(&self, entry: &Path) -> bool {
        let Some(wrapper) = &self.wrapper else {
            return false;
        };
        let Ok(real) = entry.canonicalize() else {
            return false;
        };
        if real == wrapper.join("bin/forgemap.mjs") {
            return true;
        }
        let Some(text) = read_plain(&real, 65536).and_then(|b| String::from_utf8(b).ok()) else {
            return false;
        };
        if !text.starts_with("#!") {
            return false;
        }
        text.lines()
            .filter(|l| l.trim_start().starts_with("exec "))
            .flat_map(|l| l.split('"').skip(1).step_by(2))
            .filter_map(|s| {
                if let Some(rest) = s.strip_prefix("$basedir/") {
                    Some(real.parent()?.join(rest))
                } else {
                    Some(PathBuf::from(s)).filter(|p| p.is_absolute())
                }
            })
            .filter_map(|p| p.canonicalize().ok())
            .any(|p| p == wrapper.join("bin/forgemap.mjs"))
    }
}

pub fn private_dir(path: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let dir = path.canonicalize()?;
    for (depth, ancestor) in dir.ancestors().enumerate() {
        let meta = ancestor.metadata()?;
        let sticky = depth > 0 && meta.mode() & 0o1000 != 0;
        // SAFETY: geteuid has no preconditions.
        if (meta.uid() != 0 && meta.uid() != unsafe { libc::geteuid() })
            || (meta.mode() & 0o022 != 0 && !sticky)
        {
            bail!(
                "Directory {} is writable by other users",
                ancestor.display()
            );
        }
    }
    Ok(dir)
}
pub fn writable(dir: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: a valid NUL-terminated path; access only reads it.
        unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        std::fs::metadata(dir).is_ok_and(|m| !m.permissions().readonly())
    }
}
