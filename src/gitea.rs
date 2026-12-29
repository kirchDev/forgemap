//! Gitea through its official CLI `gt`. Other programs share that name, and a new major
//! version can change the flags, so no call happens before the program has been checked.

use crate::{
    address::Address,
    config::{Forge, Loaded},
    git,
    layout::Repo,
    output::printable,
    version::Version,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::Value;
use std::{
    process::{Command, Output, Stdio},
    sync::OnceLock,
};

pub const CLI_URL: &str = "https://gitea.com/gitea/cli";

/// `gt --version` prints `gt version 2.1.0 (<date>)` and ends with `built with go<version>`.
fn check_version(output: &str) -> Result<Version> {
    let version = output
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("gt version "))
        .filter(|_| output.lines().any(|line| line.starts_with("built with go")))
        .and_then(|rest| rest.split_whitespace().next())
        .with_context(|| {
            format!(
                "The gt on PATH is not Gitea's CLI. Graphite's CLI has the same name. \
                 Install Gitea's from {CLI_URL} and put it first on PATH"
            )
        })?;
    Version::parse(version)
        .filter(|_| version.starts_with("2."))
        .with_context(|| format!("gt {version} is not supported. Install version 2 from {CLI_URL}"))
}

/// The supported version of Gitea's CLI on PATH. Asks it once.
pub fn check_cli() -> Result<&'static Version> {
    static CHECKED: OnceLock<Result<Version, String>> = OnceLock::new();
    let check = || {
        ensure!(
            git::installed("gt"),
            "gt is not installed. Install Gitea's CLI from {CLI_URL}"
        );
        let out = git::network(git::tool("gt").arg("--version")).context("Cannot run gt")?;
        ensure!(out.status.success(), "gt --version failed ({})", out.status);
        check_version(&String::from_utf8_lossy(&out.stdout))
    };
    CHECKED
        .get_or_init(|| check().map_err(|e| format!("{e:#}")))
        .as_ref()
        .map_err(|e| anyhow!(e.clone()))
}

/// `gt`, bound to the host of the forge.
pub fn command(forge: &Forge) -> Result<Command> {
    // gt would choose an instance of its own.
    ensure!(!forge.host.trim().is_empty(), "The forge has no host");
    check_cli()?;
    let mut cmd = git::tool("gt");
    cmd.args(["--host", &forge.host])
        .env_remove("GITEA_CLI_REPO")
        // The notifier asks gitea.com.
        .env("GITEA_CLI_NO_UPDATE_NOTIFIER", "1");
    Ok(cmd)
}

fn request(forge: &Forge, args: &[&str]) -> Result<Command> {
    let mut cmd = git::adapter(forge)?;
    cmd.arg("--no-input")
        .args(args)
        .env("GITEA_CLI_ERROR_FORMAT", "json");
    Ok(cmd)
}

/// The JSON that a command printed, or the error object of one that failed.
fn answer(out: std::io::Result<Output>) -> Result<Result<Value, Value>> {
    let out = out.context("Cannot run gt")?;
    if out.status.success() {
        return Ok(Ok(
            serde_json::from_slice(&out.stdout).context("Unexpected output of gt")?
        ));
    }
    // Warnings can come first.
    let stderr = String::from_utf8_lossy(&out.stderr);
    let error = stderr
        .lines()
        .last()
        .and_then(|line| serde_json::from_str::<Value>(line).ok())
        .map(|mut line| line["error"].take())
        .filter(|error| error["message"].is_string());
    Ok(Err(error.unwrap_or_else(
        || serde_json::json!({"message": stderr.trim()}),
    )))
}

fn failure(error: &Value) -> anyhow::Error {
    anyhow!(
        "gt failed: {}",
        printable(error["message"].as_str().unwrap_or_default())
    )
}

fn query(forge: &Forge, args: &[&str]) -> Result<Value> {
    answer(git::network(&mut request(forge, args)?))?.map_err(|error| failure(&error))
}

/// gt also accepts options, a name alone, HOST/OWNER/REPO and URLs, and drops a final
/// `.git`. Each of them could select another repository or host.
pub fn check_slug(slug: &str) -> Result<()> {
    let valid = |part: &str| {
        !matches!(part, "" | "." | "..")
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
    };
    ensure!(
        slug.split_once('/')
            .is_some_and(|(owner, name)| valid(owner) && valid(name))
            && !slug.starts_with('-')
            && !slug.ends_with(".git"),
        "{} is not a Gitea repository. Expected owner/repo",
        printable(slug)
    );
    Ok(())
}

/// `None` only if the instance says that this repository does not exist.
pub fn view(forge: &Forge, slug: &str) -> Result<Option<Value>> {
    check_slug(slug)?;
    let fields = "id,full_name,clone_url,ssh_url,empty";
    let mut cmd = request(forge, &["repo", "view", slug, "--json", fields])?;
    match answer(git::network(&mut cmd))? {
        Ok(repo) => Ok(Some(repo)),
        // A server that is not Gitea answers other requests with 404 as well.
        Err(error)
            if error["status"] == 404
                && error["message"] == format!("repository {slug} not found") =>
        {
            Ok(None)
        }
        Err(error) => Err(failure(&error)),
    }
}

/// Whether gt clones from this host over SSH if nothing else is asked for.
pub fn prefers_ssh(forge: &Forge) -> Result<bool> {
    let key = "git_protocol";
    match query(forge, &["config", "get", key, "--json", key])?[key].as_str() {
        Some("ssh") => Ok(true),
        Some("https") => Ok(false),
        _ => bail!("Cannot read the Git protocol of gt"),
    }
}

/// The addresses that the instance announces for a repository.
pub struct Addresses {
    pub web: String,
    pub ssh: String,
}

/// The host and port for SSH can differ from those of the web address, so only the
/// instance knows them. Both addresses must belong to the forge.
pub fn addresses(ctx: &Loaded, repo: &Repo) -> Result<Addresses> {
    let forge = &ctx.cfg.forges[&repo.forge];
    let found = view(forge, &repo.slug())?
        .with_context(|| format!("{} does not exist on {}", repo.slug(), forge.host))?;
    let name = found["full_name"].as_str().context("Missing Gitea path")?;
    check_slug(name)?;
    ensure!(
        name.eq_ignore_ascii_case(&repo.slug()),
        "{} is now {name} on {}. Clone it under that name",
        repo.qualified(),
        forge.host
    );
    let address = |field: &str, ssh: bool| {
        let url = found[field].as_str().context("Missing clone address")?;
        let address = Address::parse(url)
            .filter(|address| address.is_ssh() == ssh && !address.has_web_login())
            .filter(|address| git::belongs_to(ctx, repo, address));
        // Git gets what was checked, and not the text of the server.
        address.map(|address| address.to_string()).with_context(|| {
            format!(
                "{} announces the address {url:?}, which does not belong to {}. \
                 If its SSH host is missing in the config, add it to the aliases of the forge",
                forge.host,
                repo.qualified()
            )
        })
    };
    Ok(Addresses {
        web: address("clone_url", false)?,
        ssh: address("ssh_url", true)?,
    })
}

/// The account that gt uses on this host, after the instance accepted its credentials.
pub fn login(forge: &Forge) -> Result<String> {
    let mut args = vec!["auth", "status"];
    // gt trims the selection and filters status rows by it. Adding --active
    // would exclude a selected account other than the host's default.
    let selected = std::env::var("GITEA_CLI_USER").unwrap_or_default();
    let selected = selected.trim();
    if selected.is_empty() && check_cli()?.at_least(2, 3, 0) {
        args.push("--active");
    }
    args.extend(["--verify", "--json", "user,active,verified,error"]);
    let accounts = query(forge, &args)?;
    let account = match accounts
        .as_array()
        .context("Unexpected output of gt")?
        .as_slice()
    {
        [only] => Some(only),
        all => all.iter().find(|account| account["active"] == true),
    };
    let Some(account) = account else {
        bail!("Not logged in. Run gt auth login --host {}", forge.host)
    };
    ensure!(
        account["verified"] == true,
        "{}",
        printable(
            account["error"]
                .as_str()
                .unwrap_or("Credentials not verified")
        )
    );
    let user = account["user"]
        .as_str()
        .filter(|user| !user.is_empty())
        .context("Missing account name")?;
    ensure!(
        selected.is_empty() || selected.eq_ignore_ascii_case(user),
        "gt did not return the account selected by GITEA_CLI_USER"
    );
    Ok(user.to_owned())
}

/// Every repository the account can access, as one JSON array per page.
pub fn repositories(forge: &Forge) -> Result<Vec<u8>> {
    let mut pages = Vec::new();
    for number in 1.. {
        let page = query(
            forge,
            &[
                "repo",
                "list",
                "--json",
                "full_name,archived,fork",
                "--limit",
                "200",
                "--page",
                &number.to_string(),
            ],
        )?;
        serde_json::to_writer(&mut pages, &page)?;
        // Gitea can hide entries, so a short page need not be the last one.
        if page
            .as_array()
            .context("Unexpected output of gt")?
            .is_empty()
        {
            break;
        }
    }
    Ok(pages)
}

/// Fork into the account's namespace. gt returns a fork that already exists.
pub fn fork(forge: &Forge, slug: &str) -> Result<Value> {
    check_slug(slug)?;
    let mut cmd = request(
        forge,
        &["repo", "fork", slug, "--json", "id,full_name,parent"],
    )?;
    // Gitea answers after it has copied the repository, and stops if the caller is gone.
    cmd.env("GITEA_CLI_HTTP_TIMEOUT", "0").stdin(Stdio::null());
    answer(cmd.output())?.map_err(|error| failure(&error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_supported_versions_of_giteas_cli_pass() {
        let gitea = |version| format!("gt version {version}\nbuilt with go1.27.4\n");
        for version in ["2.0.0 (2026-11-18)", "2.1.0+5-g9cf7d40"] {
            check_version(&gitea(version)).unwrap();
        }
        for version in ["1.2.0 (2026-11-01)", "3.0.0", "10.0.0", "development"] {
            let error = check_version(&gitea(version)).unwrap_err().to_string();
            assert!(error.contains("Install version 2 from"), "{error}");
        }
        for output in [
            "",
            "1.7.4\n",
            "gt version 2.1.0\n",
            "2.1.0\nbuilt with go1.27.4\n",
        ] {
            let error = check_version(output).unwrap_err().to_string();
            assert!(error.contains("not Gitea's CLI"), "{error}");
        }
    }

    #[test]
    fn only_an_owner_and_a_name_reach_gt() {
        for slug in ["me/app", "Me/.github", "me/-app", "a.b/c_d"] {
            check_slug(slug).unwrap();
        }
        for slug in [
            "",
            "app",
            "me/",
            "/app",
            "a/b/c",
            "-me/app",
            "me/..",
            "me/app.git",
            "me:app/x",
            "me/app?x",
            "https://else.example/me/app",
            "me/a b",
        ] {
            assert!(check_slug(slug).is_err(), "{slug}");
        }
    }
}
