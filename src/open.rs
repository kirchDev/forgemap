use crate::{
    config::{Forge, Loaded, flag, parse_web_base, strarg},
    git,
    layout::{self, Repo},
    worktrees,
};
use anyhow::{Context, Result, ensure};
use clap::ArgMatches;
use std::{
    env,
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
    process::{Command, ExitStatus, Stdio},
};
use url::Url;

fn web_url(forge: &Forge, repo: &Repo) -> Result<Url> {
    let mut url = if forge.kind == "git" {
        let base = forge
            .web_base
            .as_deref()
            .context("Configure webBase for this git forge to open its web page")?;
        parse_web_base(base)?
    } else {
        let url =
            parse_web_base(&format!("https://{}", forge.host)).context("Invalid forge host")?;
        ensure!(url.path() == "/", "Invalid forge host");
        url
    };
    url.path_segments_mut()
        .expect("HTTPS URL supports path segments")
        .pop_if_empty()
        .extend(repo.owner.split('/'))
        .extend(forge.is_azure().then_some("_git"))
        .push(&repo.name);
    Ok(url)
}

fn edit(a: &ArgMatches, path: &Path) -> Result<()> {
    let (name, value) = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|name| Some((name, env::var_os(name)?)))
        .find(|(_, value)| !value.as_bytes().trim_ascii().is_empty())
        .context("No editor is set. Set VISUAL or EDITOR to your editor command")?;
    let value = value
        .to_str()
        .with_context(|| format!("${name} is not valid UTF-8"))?;
    let words = shell_words::split(value).with_context(|| format!("Cannot read ${name}"))?;
    let (program, args) = words
        .split_first()
        .with_context(|| format!("${name} names no program"))?;
    let mut editor = Command::new(program);
    editor.args(args).arg(path);
    if crate::output::structured(a) {
        editor.stdout(Stdio::from(std::io::stderr()));
    }
    let status = wait_for_editor(&mut editor)
        .with_context(|| format!("Cannot start the editor {program} from ${name}"))?;
    ensure!(
        status.success(),
        "The editor {program} from ${name} failed ({status})"
    );
    crate::output::result(a, serde_json::json!({"opened":path.to_str()}))
}

/// Terminal editors can use the interrupt and quit keys themselves. Those signals
/// also reach forgemap, which must not exit and leave the editor in the background.
fn wait_for_editor(editor: &mut Command) -> std::io::Result<ExitStatus> {
    let mut child = editor.spawn()?;
    // Ignored only after the start, because a child inherits ignored signals.
    let previous = [libc::SIGINT, libc::SIGQUIT]
        .map(|signal| (signal, unsafe { libc::signal(signal, libc::SIG_IGN) }));
    let status = child.wait();
    for (signal, handler) in previous {
        unsafe { libc::signal(signal, handler) };
    }
    status
}

pub fn run(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let web = flag(a, "web") || flag(a, "print");
    let repo = if let Some(slug) = strarg(a, "slug") {
        layout::locate_named(ctx, slug, !web)?
    } else {
        let path = git::current_checkout()
            .context("Run open inside a checkout, or pass a repository slug")?;
        let origin = git::checkout_git(&path, &["remote", "get-url", "origin"])
            .context("Cannot read the current checkout’s origin")?;
        let parent = worktrees::layout_parent(ctx, &worktrees::records(&path)?)?;
        let remote =
            layout::resolve_remote(ctx, &origin, parent.as_ref().map(|r| r.forge.as_str()))?;
        Repo { path, ..remote }
    };
    if flag(a, "editor") {
        return edit(a, &repo.path);
    }
    let wsl = env::var("WSL_DISTRO_NAME").ok();
    let target = if web {
        let url = web_url(&ctx.cfg.forges[&repo.forge], &repo)?;
        if flag(a, "print") {
            if crate::output::structured(a) {
                return crate::output::report(a, serde_json::json!({"url":url.as_str()}));
            }
            println!("{url}");
            return Ok(());
        }
        OsString::from(url.as_str())
    } else if let Some(distro) = &wsl {
        let mut bytes = format!(r"\\wsl$\{distro}").into_bytes();
        bytes.extend(
            repo.path
                .as_os_str()
                .as_bytes()
                .iter()
                .map(|&b| if b == b'/' { b'\\' } else { b }),
        );
        OsString::from_vec(bytes)
    } else {
        repo.path.into_os_string()
    };
    let opener = if wsl.is_some() {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut launch = Command::new(opener);
    if crate::output::structured(a) {
        launch.stdout(Stdio::from(std::io::stderr()));
    }
    launch.arg(&target).spawn()?;
    crate::output::result(a, serde_json::json!({"opened":target.to_str()}))
}
