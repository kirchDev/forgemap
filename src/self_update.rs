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
use zunder::update::{self, BuildIdentity, Installation, Ownership, Update};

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
    let mut blocker = install.blocker();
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
    // The existing updater locks the directory on Unix and .forgemap.lock on
    // Windows. Keep that lock across ownership checks, lookup and replacement.
    let _standalone_lock = if applying && install.kind == Kind::Curl && blocker.is_none() {
        let dir = private_dir(
            install
                .binary
                .parent()
                .context("missing installation directory")?,
        )?;
        let lock = install_lock(&dir)?;
        ensure!(
            probe(&install.binary) == Ownership::Unmanaged,
            "Standalone ownership changed. Nothing was replaced."
        );
        Some(lock)
    } else {
        None
    };
    let mut recorded = None;
    if install.kind == Kind::Curl
        && blocker.is_none()
        && crate::install::has_record(&install.binary)
    {
        match recorded_install(&install.binary) {
            Ok((current,update::Kind::Standalone)) => recorded = Some(current),
            Ok((current,update::Kind::Interrupted)) if applying => {
                let restored = release::product()?.recover(&current, || probe(&install.binary)).map_err(update_error)?;
                return recovered(restored);
            }
            Ok((_,update::Kind::Interrupted)) => blocker=Some("An update was interrupted. Run forgemap self-update to recover the installation.".into()),
            Ok(_) => blocker=Some("The standalone receipt does not match this installation. Reinstall with the verified installer.".into()),
            Err(error) => blocker=Some(error.to_string()),
        }
        if applying && let Some(message) = &blocker {
            bail!("{message}");
        }
    }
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
        let outcome = replace(
            &install.binary,
            &latest,
            before,
            false,
            recorded.as_ref(),
            args.get_flag("force"),
        )?;
        if matches!(outcome, Update::Restored | Update::Completed) {
            return recovered(outcome);
        }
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

fn update_error(error: update::Error) -> anyhow::Error {
    match error {
        update::Error::Busy => {
            anyhow::anyhow!("Another update is in progress. Try again after it exits.")
        }
        update::Error::RepairRequired(dir) => anyhow::anyhow!(
            "Update recovery needs manual repair. Keep the saved files in {}.",
            dir.display()
        ),
        update::Error::RolledBack(_) => anyhow::anyhow!(
            "The update failed. The previous binary and receipt have been restored."
        ),
        update::Error::Io(error) => error.into(),
        _ => anyhow::anyhow!(
            "Cannot verify standalone ownership or installation access. Reinstall with the verified installer."
        ),
    }
}

fn probe(binary: &Path) -> Ownership {
    match Install::current() {
        Ok(i) if i.kind == Kind::Curl && i.binary == binary && i.blocker().is_none() => {
            Ownership::Unmanaged
        }
        _ => Ownership::Conflict,
    }
}

fn recorded_install(binary: &Path) -> Result<(Installation, update::Kind)> {
    let dir = binary.parent().context("missing installation directory")?;
    let build = BuildIdentity::release(env!("CARGO_PKG_VERSION"), Some(VERSION))?;
    let current = Installation::new(dir, build, &fs::read(binary)?).map_err(update_error)?;
    let kind = release::product()?
        .detect(&current, probe(binary))
        .map_err(update_error)?;
    Ok((current, kind))
}

fn recovered(result: Update) -> Result<i32> {
    match result {
        Update::Restored => println!(
            "Restored the previous binary and receipt. Run forgemap self-update again to continue."
        ),
        Update::Completed => println!("Completed the previous update."),
        _ => bail!("Installation changed during recovery. Run forgemap self-update again."),
    }
    Ok(0)
}

pub fn installer_receipt(assets: &Path, target: &Path) -> Result<()> {
    let dir = private_dir(target)?;
    let dest = dir.join(PROGRAM);
    ensure!(
        !crate::install::manager_directory(&dir),
        "A package manager owns this installation directory"
    );
    for suffix in ["updating", "preparing", "committed"] {
        let work = dir.join(format!(".{PROGRAM}.{suffix}"));
        ensure!(
            matches!(work.symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound),
            "Recover the interrupted update before installing again"
        );
    }
    ensure!(
        !dest.is_symlink() && !dir.join(crate::install::RECEIPT).is_symlink(),
        "Refusing to overwrite an installation link"
    );
    let verified = release::installer_assets(assets)?;
    ensure!(
        verified.executable() == fs::read(std::env::current_exe()?)?,
        "The selected archive contains a different executable"
    );
    std::io::stdout().write_all(&verified.receipt(&dir).map_err(update_error)?)?;
    Ok(())
}

fn install_lock(dir: &Path) -> Result<fs::File> {
    let lock = platform::lock_target(dir)?;
    lock.try_lock().map_err(|error| match error {
        fs::TryLockError::WouldBlock => update_error(update::Error::Busy),
        fs::TryLockError::Error(error) => error.into(),
    })?;
    Ok(lock)
}

fn replace(
    path: &Path,
    latest: &str,
    before: Option<[u8; 32]>,
    switching: bool,
    recorded: Option<&Installation>,
    force: bool,
) -> Result<Update> {
    let dir = private_dir(path.parent().context("missing install directory")?)?;
    let target = dir.join(PROGRAM);
    let release = release::binary(latest)?;
    let bytes = release.executable();
    let hash: [u8; 32] = Sha256::digest(bytes).into();
    let _switch_lock = switching.then(|| install_lock(&dir)).transpose()?;
    let found = identity(&target)?;
    if found == Some(hash) {
        ensure!(
            reported_version(&target)? == latest,
            "Installed binary reports a different version"
        );
        return Ok(Update::Current);
    }
    ensure!(
        found == before && (!switching || found.is_none()),
        "{} already contains a different binary. Nothing was replaced.",
        target.display()
    );
    ensure!(
        private_dir(&dir)? == dir
            && !crate::install::manager_directory(&dir)
            && (switching || probe(&target) == Ownership::Unmanaged),
        "Standalone ownership changed. Nothing was replaced."
    );
    let mut staged = tempfile::Builder::new()
        .suffix(std::env::consts::EXE_SUFFIX)
        .tempfile_in(&dir)?;
    staged.write_all(bytes)?;
    platform::make_executable(staged.as_file())?;
    staged.as_file().sync_all()?;
    let staged = staged.into_temp_path();
    ensure!(
        reported_version(&staged)? == latest,
        "The signed binary did not report {latest}. Nothing was replaced."
    );
    if let Some(installation) = recorded {
        return release::product()?
            .apply_verified(installation, release, force, || probe(&target))
            .map_err(update_error);
    }
    ensure!(
        !crate::install::has_record(&target) && identity(&target)? == before,
        "Standalone ownership changed. Nothing was replaced."
    );
    if switching {
        let receipt = dir.join(format!(".{PROGRAM}.receipt"));
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        file.write_all(&release.receipt(&dir).map_err(update_error)?)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(&receipt)?;
        if let Err(error) = staged.persist_noclobber(&target) {
            fs::remove_file(receipt)?;
            return Err(error.into());
        }
        return Ok(Update::Updated);
    }

    // Only the old updater may maintain the original inode-bound receipt.
    // A verified reinstall is the explicit switch to a Zunder receipt.
    eprintln!(
        "Legacy standalone installation. Reinstall with the verified install.sh to bind the installation to its verified release."
    );
    if crate::install::has_receipt(&target) {
        let receipt = tempfile::tempdir_in(&dir)?;
        let link = receipt.path().join("receipt");
        let prior = receipt.path().join("prior");
        let dest = dir.join(crate::install::RECEIPT);
        fs::hard_link(&target, &prior)?;
        fs::hard_link(&staged, &link)?;
        fs::rename(link, &dest)?;
        if let Err(error) = platform::replace_program(staged, &target) {
            fs::rename(prior, dest)?;
            return Err(error);
        }
    } else {
        platform::replace_program(staged, &target)?;
    }
    Ok(Update::Updated)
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
    replace(&target, latest, before, true, None, false)?;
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
