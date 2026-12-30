use crate::{
    color::Mark,
    config::{Forge, Loaded, flag, strarg},
    git,
    hooks::Hooks,
    layout,
    output::printable,
};
use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use serde_json::Value;
use std::{
    fs,
    io::ErrorKind,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

fn template_path(input: &str, forge: &Forge) -> Result<()> {
    let source = layout::parse(input).context("Expected a template project path")?;
    let (owner, name) = source
        .address_for(forge)
        .context("Expected a template project path")?;
    ensure!(
        source.alias.is_none() && source.host.is_none() && format!("{owner}/{name}") == input,
        "Expected a template project path"
    );
    layout::check_depth(forge, owner)
}

/// Create with `repo create`, which `gh` and `gt` share.
fn with_cli(forge: &Forge, slug: &str, a: &ArgMatches, readme: &str) -> Result<()> {
    ensure!(
        !flag(a, "internal"),
        "--internal is only available on GitLab"
    );
    let visibility = if flag(a, "public") {
        "--public"
    } else {
        "--private"
    };
    let mut cmd = git::adapter(forge)?;
    cmd.args(["repo", "create", slug, visibility]);
    if let Some(description) = strarg(a, "description") {
        cmd.args(["--description", description]);
    }
    if let Some(template) = strarg(a, "template") {
        template_path(template, forge)?;
        cmd.args(["--template", template]);
    }
    if flag(a, "readme") {
        cmd.arg(readme);
    }
    let status = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::from(std::io::stderr()))
        .status()
        .context("Cannot run the forge CLI")?;
    ensure!(
        status.success(),
        "Repository creation failed on {}",
        forge.host
    );
    Ok(())
}

pub fn encoded(path: &str) -> String {
    url::form_urlencoded::byte_serialize(path.as_bytes()).collect()
}

pub fn api(forge: &Forge, endpoint: &str) -> Result<Command> {
    let mut cmd = git::adapter(forge)?;
    cmd.args(["api", endpoint]);
    // glab 1.x rejects ports in --hostname; GITLAB_HOST selects such instances.
    if !forge.host.contains(':') {
        cmd.args(["--hostname", &forge.host]);
    }
    Ok(cmd)
}

pub fn response(mut cmd: Command) -> Result<Value> {
    decode(git::network(&mut cmd).context("Cannot run the forge API client")?)
}

pub fn decode(out: Output) -> Result<Value> {
    Ok(serde_json::from_slice(&body(out)?)?)
}

pub fn body(out: Output) -> Result<Vec<u8>> {
    if !out.status.success() {
        let detail = serde_json::from_slice::<Value>(&out.stdout)
            .ok()
            .and_then(|v| v.get("message").cloned())
            .map(|v| v.to_string())
            .unwrap_or_else(|| String::from_utf8_lossy(&out.stderr).trim().to_owned());
        bail!("API request failed ({}) {detail}", out.status);
    }
    Ok(out.stdout)
}

fn gitlab_template(forge: &Forge, template: &str, owner: &str, create: &mut Command) -> Result<()> {
    if let Some(name) = template.strip_prefix("builtin:") {
        ensure!(
            !name.is_empty() && !name.contains([':', '/']),
            "Expected builtin:<template-name>"
        );
        create.args(["-f", &format!("template_name={name}")]);
    } else if let Some(path) = template.strip_prefix("import:") {
        template_path(path, forge)?;
        create.args([
            "-f",
            &format!("import_url=https://{}/{path}.git", forge.host),
        ]);
    } else {
        template_path(template, forge)?;
        let source = response(api(forge, &format!("projects/{}", encoded(template)))?)
            .with_context(|| format!("Cannot look up custom template {template}"))?;
        let id = source["id"]
            .as_u64()
            .context("Missing template project ID")?;
        create.args([
            "-F",
            "use_custom_template=true",
            "-F",
            &format!("template_project_id={id}"),
        ]);
        // A group template lives directly in its owner's configured template subgroup.
        // An instance template uses the instance configuration without a group selector.
        let source_namespace = source["namespace"]["full_path"]
            .as_str()
            .context("Missing template namespace path")?;
        if let Some((parent, _)) = source_namespace.rsplit_once('/')
            && (owner == parent
                || owner
                    .strip_prefix(parent)
                    .is_some_and(|suffix| suffix.starts_with('/')))
        {
            let group_id = source["namespace"]["id"]
                .as_u64()
                .context("Missing template group ID")?;
            create.args(["-F", &format!("group_with_project_templates_id={group_id}")]);
        }
    }
    Ok(())
}

fn wait_for_import(forge: &Forge, project_id: u64) -> Result<()> {
    let endpoint = format!("projects/{project_id}/import");
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let import = response(api(forge, &endpoint)?)?;
        match import["import_status"].as_str() {
            Some("finished") => {
                if let Some(failures) = import.get("failed_relations").filter(|v| !v.is_null()) {
                    let relations = failures
                        .as_array()
                        .context("Invalid GitLab failed_relations")?;
                    ensure!(
                        relations.is_empty(),
                        "GitLab template import incomplete. Failed relations: {}",
                        relations
                            .iter()
                            .map(|r| r["relation_name"].as_str().unwrap_or("unknown"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                }
                return Ok(());
            }
            Some("scheduled" | "started" | "created") if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_secs(1));
            }
            Some("failed") => {
                bail!("GitLab project import failed; check the project's import status")
            }
            status => bail!(
                "GitLab project import did not finish (status {})",
                status.unwrap_or("unknown")
            ),
        }
    }
}

fn gitlab(forge: &Forge, repo: &layout::Repo, a: &ArgMatches) -> Result<()> {
    let namespace = response(api(forge, &format!("namespaces/{}", encoded(&repo.owner)))?)
        .with_context(|| format!("Cannot resolve existing namespace {}", repo.owner))?;
    let owner = namespace["full_path"]
        .as_str()
        .context("Missing GitLab namespace path")?;
    ensure!(
        owner.eq_ignore_ascii_case(&repo.owner),
        "GitLab returned a different namespace for {}",
        repo.owner
    );
    let id = namespace["id"]
        .as_u64()
        .context("Missing GitLab namespace ID")?;
    let visibility = if flag(a, "internal") {
        "internal"
    } else if flag(a, "public") {
        "public"
    } else {
        "private"
    };
    let mut create = api(forge, "projects")?;
    create.args([
        "--method",
        "POST",
        "-F",
        &format!("namespace_id={id}"),
        "-f",
        &format!("name={}", repo.name),
        "-f",
        &format!("path={}", repo.name),
        "-f",
        &format!("visibility={visibility}"),
    ]);
    if let Some(description) = strarg(a, "description") {
        create.args(["-f", &format!("description={description}")]);
    }
    if flag(a, "readme") {
        create.args(["-F", "initialize_with_readme=true"]);
    }
    let template = strarg(a, "template");
    if let Some(t) = template {
        gitlab_template(forge, t, owner, &mut create)?;
    }
    let project = response(create)
        .with_context(|| format!("Could not create {} on GitLab", repo.qualified()))?;
    if template.is_some() {
        let id = project["id"]
            .as_u64()
            .context("GitLab created the project but did not return its ID")?;
        wait_for_import(forge, id).with_context(|| {
            format!(
                "Created {}. Check the template import on GitLab, then run forgemap clone {}",
                repo.qualified(),
                repo.qualified()
            )
        })?;
    }
    Ok(())
}

pub fn run(ctx: &Loaded, a: &ArgMatches) -> Result<()> {
    let input = strarg(a, "slug").unwrap();
    let repo = layout::parse(input)?
        .resolve(ctx)?
        .with_local_spelling(ctx)?;
    let forge = &ctx.cfg.forges[&repo.forge];
    let clone = !flag(a, "no-clone");
    if clone {
        crate::platform::check_names(&repo.path)?;
    }
    match fs::symlink_metadata(&repo.path) {
        Ok(_) => bail!("Local target already exists: {}", repo.path.display()),
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(e).context("Cannot check local clone target"),
    }
    if clone {
        layout::check_clone_destination(ctx, &repo)?;
    }
    let hooks = clone.then(|| Hooks::load(ctx, a)).transpose()?;
    match forge.kind.as_str() {
        "github" => with_cli(forge, &repo.slug(), a, "--add-readme")?,
        "gitea" => with_cli(forge, &repo.slug(), a, "--auto-init")?,
        "gitlab" => gitlab(forge, &repo, a)?,
        _ => bail!("Create is unsupported for forge type {}", forge.kind),
    }
    Mark::Success.say(format!("Created {}", printable(&repo.qualified())));
    if let Some(hooks) = hooks {
        let cloned = git::clone_one(
            ctx,
            input,
            a,
            git::CloneMode::Single,
            git::CloneIo::Terminal,
        )
        .with_context(|| {
            format!(
                "Repository created. To finish cloning, run forgemap clone {}",
                repo.qualified()
            )
        })?;
        hooks.run(ctx, &cloned)?;
        crate::t3::register(ctx, std::iter::once(cloned.repo.path.as_path()));
        return crate::output::path(a, &cloned.repo.path);
    }
    crate::output::result(a, serde_json::json!({"slug":repo.qualified()}))
}
