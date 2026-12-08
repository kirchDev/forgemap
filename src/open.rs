use crate::{
    config::{Forge, Loaded, flag, parse_web_base, strarg},
    git,
    layout::{self, Repo},
    platform, worktrees,
};
use anyhow::{Context, Result, ensure};
use clap::ArgMatches;
use std::{
    env,
    ffi::OsString,
    path::Path,
    process::{Command, Stdio},
};
use url::Url;

pub fn web_url(forge: &Forge, repo: &Repo) -> Result<Url> {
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

/// Open a folder in the user's editor and wait for it.
pub fn edit(path: &Path, quiet: bool) -> Result<()> {
    let (name, value) = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|name| Some((name, env::var_os(name)?)))
        .find(|(_, value)| !value.as_encoded_bytes().trim_ascii().is_empty())
        .context("No editor is set. Set VISUAL or EDITOR to your editor command")?;
    let value = value
        .to_str()
        .with_context(|| format!("${name} is not valid UTF-8"))?;
    let words = platform::split_command(value).with_context(|| format!("Cannot read ${name}"))?;
    let (program, args) = words
        .split_first()
        .with_context(|| format!("${name} names no program"))?;
    let search = env::var_os("PATH").unwrap_or_default();
    let mut editor = Command::new(platform::program(
        program.as_ref(),
        &env::current_dir()?,
        &search,
    ));
    platform::protect_lookup(&mut editor);
    editor.args(args).arg(path);
    if quiet {
        editor.stdout(Stdio::from(std::io::stderr()));
    }
    let status = platform::wait_for_editor(&mut editor)
        .with_context(|| format!("Cannot start the editor {program} from ${name}"))?;
    ensure!(
        status.success(),
        "The editor {program} from ${name} failed ({status})"
    );
    Ok(())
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
        edit(&repo.path, crate::output::structured(a))?;
        return crate::output::result(a, serde_json::json!({"opened":repo.path.to_str()}));
    }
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
    } else {
        platform::opener_path(repo.path)
    };
    let mut launch = platform::opener(&target);
    if crate::output::structured(a) {
        launch.stdout(Stdio::from(std::io::stderr()));
    }
    launch.spawn()?;
    crate::output::result(a, serde_json::json!({"opened":target.to_str()}))
}
