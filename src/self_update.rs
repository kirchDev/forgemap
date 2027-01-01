use crate::color::{self, Mark};
use crate::output::printable;
use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{
    VERSION,
    install::{Install, Kind, PROGRAM, standalone_dir},
    platform::{self, private_dir},
    release, update_check,
    update_files::open_plain,
    version::is_outdated,
};

pub fn run(args: &ArgMatches) -> Result<i32> {
    let install = Install::current()?;
    let blocker = install.blocker();
    let source = install.source();
    if args.get_flag("print") {
        let cached = update_check::read(source);
        let cmd = install
            .command(
                cached
                    .as_ref()
                    .filter(|c| args.get_flag("force") || !is_outdated(&c.latest, VERSION))
                    .map(|c| c.latest.as_str()),
            )
            .with_context(|| blocker.clone().unwrap_or_default())?;
        if crate::output::structured(args) {
            crate::output::report(args, json!({"command":cmd}))?;
        } else {
            println!("{cmd}");
        }
        return Ok(0);
    }
    let dev = install.kind == Kind::Linked;
    // Capture the running install before network access or prompting. A concurrent
    // updater may move a new version into the same path while this process waits.
    let report = crate::output::structured(args);
    let applying = !report && !args.get_flag("check");
    let before = if applying && install.kind == Kind::Curl && blocker.is_none() {
        Some(identity(&install.binary)?)
    } else {
        None
    };
    let lookup = if dev {
        Ok(None)
    } else {
        release::latest_version(source).map(Some)
    };
    let latest = lookup.as_ref().ok().and_then(|v| v.as_deref());
    let outdated = (!dev).then(|| latest.is_some_and(|v| is_outdated(VERSION, v)));
    if let Some(v) = latest
        && blocker.is_none()
    {
        update_check::record(source, v);
    }
    let command = install.command(latest);
    if report {
        crate::output::report(
            args,
            json!({
                "current": VERSION,
                "latest": latest,
                "outdated": outdated,
                "install": {
                    "kind": install.kind,
                    "packageRoot": install.wrapper.as_deref().and_then(Path::to_str),
                    "reason": install.reason(),
                    "writable": install.writable
                },
                "blocked": blocker,
                "command": command,
                "error": lookup.as_ref().err().map(ToString::to_string)
            }),
        )?;
        return Ok(i32::from(dev || lookup.is_err() || outdated == Some(true)));
    }
    if dev {
        bail!("{}", install.reason());
    }
    let latest = lookup?.context("No release version was advertised")?;
    if outdated != Some(true)
        && (args.get_flag("check") || !args.get_flag("force") || latest == VERSION)
    {
        let line = format!("forgemap v{VERSION} is up to date (latest: v{latest}).");
        println!("{}", Mark::Success.out(line));
        return Ok(0);
    }
    if install.kind == Kind::Homebrew && outdated != Some(true) {
        bail!(
            "The tap holds forgemap v{latest}, which is older than v{VERSION}, and `brew upgrade` cannot downgrade. Nothing was changed. To go back, run `brew uninstall forgemap`, `brew update` and `brew install kirchdev/tap/forgemap`."
        );
    }
    println!("forgemap v{VERSION} → v{latest}");
    if let Some(cmd) = command {
        println!("  command   {cmd}");
    }
    if args.get_flag("check") {
        return Ok(1);
    }
    if let Some(reason) = blocker {
        bail!("{reason}");
    }
    if !platform::REPLACES_RUNNING_PROGRAM
        && let Some(manager) = install.manager()
    {
        bail!(
            "{manager} cannot replace forgemap while it runs. Run the command above yourself. Nothing was changed."
        );
    }
    let yes = args.get_flag("yes");
    if !yes {
        ensure!(
            (crate::output::input_allowed() && std::io::stdin().is_terminal())
                && std::io::stderr().is_terminal(),
            "Refusing to update without --yes: nobody to confirm."
        );
        if source == "npm" {
            let options = [
                "Switch to the standalone binary".into(),
                format!("Update with {}", install.manager().unwrap()),
                "Cancel".into(),
            ];
            match dialoguer::Select::with_theme(&*color::theme())
                .with_prompt("How do you want to update?")
                .items(&options)
                .default(2)
                .interact_opt()?
            {
                Some(0) => {
                    switch(&install, &latest)?;
                    return Ok(0);
                }
                Some(1) => {}
                _ => return Ok(0),
            }
        } else if !dialoguer::Confirm::with_theme(&*color::theme())
            .with_prompt("Install the update?")
            .default(false)
            .interact()?
        {
            return Ok(0);
        }
    }
    if let Some(before) = before {
        ensure!(before.is_some(), "The running binary has disappeared");
        replace(&install.binary, &latest, before, false)?;
    } else {
        return update_managed(&install, &latest);
    }
    println!(
        "{}",
        Mark::Success.out(format!("Updated forgemap to v{latest}."))
    );
    Ok(0)
}

fn reported_version(path: &Path) -> Result<String> {
    let out = Command::new(path)
        .arg("--version")
        .env("FORGEMAP_NO_UPDATE_CHECK", "1")
        .output()?;
    ensure!(out.status.success(), "{} --version failed", path.display());
    let text = std::str::from_utf8(&out.stdout)?.trim();
    Ok(text.strip_prefix("forgemap ").unwrap_or(text).to_owned())
}

fn path_entries() -> impl Iterator<Item = PathBuf> {
    let entries = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&entries)
        .map(|d| d.join(PROGRAM))
        .collect::<Vec<_>>()
        .into_iter()
}

fn update_managed(install: &Install, latest: &str) -> Result<i32> {
    let stable = install.check_manager()?;
    // A generation-based manager may replace the whole image. Re-run the
    // stable launcher which belonged to this install before the command.
    let launcher = stable
        .or_else(|| path_entries().find(|p| install.owns_entry(p)))
        .or_else(|| install.shim.clone())
        .unwrap_or_else(|| install.binary.clone());
    let manager = install.manager().context("missing manager")?;
    let homebrew = install.kind == Kind::Homebrew;
    if homebrew {
        let status = Command::new(manager).arg("update").status()?;
        if !status.success() {
            return Ok(status.code().unwrap_or(1));
        }
    }
    let mut update = Command::new(manager);
    update.args(install.args(latest));
    if homebrew {
        update.env("HOMEBREW_NO_ASK", "1"); // the user has already confirmed
    }
    let status = update.status()?;
    if !status.success() {
        return Ok(status.code().unwrap_or(1));
    }
    let found = reported_version(&launcher).unwrap_or_else(|e| format!("unavailable ({e})"));
    let hint = if homebrew {
        "The formula may be pinned (`brew unpin forgemap`)."
    } else {
        "A release-age gate such as minimumReleaseAge may have kept an older version."
    };
    // `brew` installs what the tap holds by now, which may be newer than the lookup.
    ensure!(
        found == latest || (homebrew && is_outdated(latest, &found)),
        "Expected forgemap {latest}, but {} reports {found}. {hint}",
        launcher.display()
    );
    println!(
        "{}",
        Mark::Success.out(format!("Updated forgemap to v{found}."))
    );
    Ok(0)
}

// Compare the target without running it. Links and non-regular files are never replaced.
fn identity(path: &Path) -> Result<Option<[u8; 32]>> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(_) => {
            let mut f =
                open_plain(path, false).context("The install target is not a plain file")?;
            let mut h = Sha256::new();
            let mut buffer = [0; 65536];
            loop {
                let read = f.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                h.update(&buffer[..read]);
            }
            Ok(Some(h.finalize().into()))
        }
    }
}

fn replace(path: &Path, latest: &str, before: Option<[u8; 32]>, switching: bool) -> Result<()> {
    let dir = private_dir(path.parent().context("missing install directory")?)?;
    let target = dir.join(PROGRAM);
    let bytes = release::binary(latest)?;
    let hash: [u8; 32] = Sha256::digest(&bytes).into();
    let lock = platform::lock_target(&dir)?;
    lock.lock()?;
    let found = identity(&target)?;
    if found == Some(hash) {
        ensure!(
            reported_version(&target)? == latest,
            "Installed binary reports a different version"
        );
        return Ok(());
    }
    ensure!(
        found == before && (!switching || found.is_none()),
        "{} already contains a different binary. Nothing was replaced.",
        target.display()
    );
    let mut staged = tempfile::Builder::new()
        .suffix(std::env::consts::EXE_SUFFIX)
        .tempfile_in(&dir)?;
    staged.write_all(&bytes)?;
    platform::make_executable(staged.as_file())?;
    staged.as_file().sync_all()?;
    let staged = staged.into_temp_path(); // close the writable fd before exec
    ensure!(
        reported_version(&staged)? == latest,
        "The signed binary did not report {latest}. Nothing was replaced."
    );
    if crate::install::has_receipt(&target) {
        let receipt = tempfile::tempdir_in(&dir)?;
        let link = receipt.path().join("receipt");
        fs::hard_link(&staged, &link)?;
        fs::rename(link, dir.join(crate::install::RECEIPT))?;
    }
    platform::replace_program(staged, &target)
}

fn switch(install: &Install, latest: &str) -> Result<()> {
    install.check_manager()?;
    let dir = standalone_dir().context("No absolute HOME for standalone installation")?;
    // A umask such as 002 would share the new directories, which private_dir refuses.
    platform::create_dir(&dir, 0o755)?;
    let dir = private_dir(&dir)?;
    let target = dir.join(PROGRAM);
    let mut on_path = false;
    for entry in path_entries() {
        if entry
            .parent()
            .and_then(|p| platform::canonicalize(p).ok())
            .as_ref()
            == Some(&dir)
        {
            on_path = true;
            break;
        }
        if platform::is_executable(&entry) && !install.owns_entry(&entry) {
            bail!("{} would shadow the standalone binary", entry.display());
        }
    }
    ensure!(
        on_path,
        "{} must be on PATH before switching",
        dir.display()
    );
    ensure!(
        !install.owns_entry(&target),
        "The manager owns the standalone destination"
    );
    let before = identity(&target)?;
    replace(&target, latest, before, true)?;
    let manager = install.manager().context("No owning manager")?;
    install.check_manager().with_context(||format!(
        "Standalone forgemap {latest} is installed at {}. The {manager} install changed before removal", target.display()
    ))?;
    let result = Command::new(manager).args(install.removal()).status();
    ensure!(
        result.is_ok_and(|s| s.success()),
        "Standalone forgemap {latest} is installed at {}. Removal failed; the {manager} install may remain.",
        target.display()
    );
    // A pnpm store can retain the package bytes after unlinking a global install.
    // Check the user-facing launchers, including a stale shim later on PATH.
    let mut launchers = path_entries().filter(|p| platform::is_executable(p));
    ensure!(
        launchers
            .next()
            .and_then(|p| platform::canonicalize(&p).ok())
            .as_ref()
            == Some(&target)
            && !launchers.any(|p| install.owns_entry(&p)),
        "Standalone forgemap {latest} is installed at {}. Check PATH: another launcher remains after {manager} removal.",
        target.display()
    );
    let path = printable(&target.to_string_lossy());
    let line = format!("Installed standalone forgemap {latest} at {path}.");
    println!("{}", Mark::Success.out(line));
    Ok(())
}
