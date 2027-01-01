//! Install ownership and manager commands, adapted from kirchDev/gitignore-sync (MIT).
use anyhow::{Context, Result, ensure};
use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{
    platform::{self, canonicalize, private_dir, writable},
    update_files::read_plain,
};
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
    platform::home().map(|h| h.join(".local").join("bin"))
}

/// The name of the installed program.
pub const PROGRAM: &str = if cfg!(windows) {
    "forgemap.exe"
} else {
    "forgemap"
};

pub const RECEIPT: &str = ".forgemap-standalone";

pub fn has_receipt(binary: &Path) -> bool {
    binary
        .parent()
        .is_some_and(|dir| platform::is_hard_link(binary, &dir.join(RECEIPT)))
}

pub fn has_record(binary: &Path) -> bool {
    binary.parent().is_some_and(|dir| {
        ["receipt","updating","committed","preparing"].iter().any(|suffix| {
        let path = dir.join(format!(".{PROGRAM}.{suffix}"));
        !matches!(path.symlink_metadata(),Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    })
    })
}

pub fn manager_directory(dir: &Path) -> bool {
    let owned = |name| {
        env_path(name)
            .and_then(|root| canonicalize(&root.join("bin")).ok())
            .as_deref()
            == Some(dir)
    };
    dir.ends_with(".cargo/bin")
        || owned("CARGO_HOME")
        || owned("CARGO_INSTALL_ROOT")
        || dir.iter().any(|segment| {
            ["Cellar", "node_modules", "_npx", ".pnpm", ".volta"]
                .iter()
                .any(|name| platform::same_name(&segment.to_string_lossy(), name))
        })
        || [
            "VOLTA_HOME",
            "PNPM_HOME",
            "BUN_INSTALL",
            "npm_config_prefix",
        ]
        .iter()
        .any(|name| {
            env_path(name)
                .and_then(|root| canonicalize(&root).ok())
                .is_some_and(|base| dir.starts_with(base))
        })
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
    let path = platform::git_text(&root.to_string_lossy());
    let parts: Vec<_> = path.split('/').collect();
    let under = |name| env_path(name).is_some_and(|p| shim.starts_with(&p) || root.starts_with(p));
    if [shim, root].iter().any(|p| {
        p.components()
            .any(|c| c.as_os_str() == "_npx" || c.as_os_str() == "dlx")
            || platform::git_text(&p.to_string_lossy()).contains("/install/cache/")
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
        let path = platform::git_text(&path.to_string_lossy());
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
    if root.parent().and_then(Path::parent).is_some_and(|p| {
        // On Windows, npm puts its launchers next to node_modules.
        (p.ends_with("lib") || cfg!(windows) && p.join("forgemap.cmd").is_file())
            && !p.join("package.json").exists()
    }) || under("npm_config_prefix")
    {
        return Kind::NpmGlobal;
    }
    Kind::Project
}

fn wrapper_root(shim: &Path, binary: &Path) -> Option<PathBuf> {
    let real = canonicalize(shim).ok()?;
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
        ("windows", "x86_64") => "win32-x64",
        _ => return None,
    };
    let package = format!("@kirchdev/forgemap-{platform}");
    let platform = root
        .ancestors()
        .map(|dir| dir.join("node_modules").join(&package))
        .find(|p| p.join("package.json").is_file())?;
    (canonicalize(&platform.join("bin").join(PROGRAM)).ok()? == binary).then(|| root.to_owned())
}

impl Install {
    pub fn current() -> Result<Self> {
        let binary = canonicalize(&env::current_exe()?)?;
        let shim = env::var_os("FORGEMAP_NPM_BIN").map(PathBuf::from);
        let wrapper = shim.as_deref().and_then(|p| wrapper_root(p, &binary));
        let dir = binary.parent().context("missing binary directory")?;
        let cargo = env_path("CARGO_INSTALL_ROOT")
            .or_else(|| env_path("CARGO_HOME"))
            .or_else(|| platform::home().map(|p| p.join(".cargo")));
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
        } else if binary.ends_with(PROGRAM)
            && cargo
                .and_then(|p| canonicalize(&p.join("bin")).ok())
                .as_deref()
                == Some(dir)
        {
            Kind::Cargo
        } else if binary.ends_with(PROGRAM)
            && (standalone_dir()
                .and_then(|p| canonicalize(&p).ok())
                .as_deref()
                == Some(dir)
                || has_receipt(&binary)
                || has_record(&binary))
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
        if self.kind != Kind::Curl && has_record(&self.binary) {
            return Some(
                "Conflicting standalone and package manager ownership. Nothing was changed.".into(),
            );
        }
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
                let dir = self.binary.parent()?;
                if manager_directory(dir) {
                    return Some("Conflicting standalone and package manager ownership. Nothing was changed.".into());
                }
                private_dir(dir).err().map(|e| e.to_string())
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
        // Where it cannot run the manager, it names the command with the version.
        let resolve = if platform::REPLACES_RUNNING_PROGRAM {
            "forgemap self-update --yes"
        } else {
            "forgemap self-update --check"
        };
        Some(version.map_or_else(
            || resolve.into(),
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
            canonicalize(&target).ok().as_ref() == Some(&self.binary)
        } else {
            canonicalize(&target).ok().as_ref() == self.wrapper.as_ref()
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
        let Ok(real) = canonicalize(entry) else {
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
            .filter_map(|p| canonicalize(&p).ok())
            .any(|p| p == wrapper.join("bin/forgemap.mjs"))
    }
}
