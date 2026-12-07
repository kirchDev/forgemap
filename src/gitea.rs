//! Gitea through its official CLI `gt`. Other programs share that name, and version 2
//! changed the flags, so no call happens before the program has been checked.

use crate::{
    config::{Forge, Loaded},
    git,
    layout::{self, Repo},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::Value;
use std::{process::Command, sync::OnceLock};

pub const CLI_URL: &str = "https://gitea.com/gitea/cli";

/// `gt --version` prints `gt version 2.1.0 (<date>)` and ends with `built with go<version>`.
fn check_version(output: &str) -> Result<()> {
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
    let major = version
        .split('.')
        .next()
        .and_then(|v| v.parse::<u32>().ok());
    ensure!(
        major.is_some_and(|major| major >= 2),
        "gt {version} is not supported. Install version 2 or newer from {CLI_URL}"
    );
    Ok(())
}

/// Whether the `gt` on PATH is a supported version of Gitea's CLI. Asks it once.
pub fn check_cli() -> Result<()> {
    static CHECKED: OnceLock<Result<(), String>> = OnceLock::new();
    let check = || {
        ensure!(
            git::installed("gt"),
            "gt is not installed. Install Gitea's CLI from {CLI_URL}"
        );
        let out = git::network(git::tool("gt").arg("--version")).context("Cannot run gt")?;
        check_version(&String::from_utf8_lossy(&out.stdout))
    };
    CHECKED
        .get_or_init(|| check().map_err(|e| format!("{e:#}")))
        .clone()
        .map_err(|e| anyhow!(e))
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

/// The JSON that a command prints, or the error object of one that failed.
fn call(forge: &Forge, args: &[&str]) -> Result<Result<Value, Value>> {
    let mut cmd = git::adapter(forge)?;
    cmd.arg("--no-input")
        .args(args)
        .env("GITEA_CLI_ERROR_FORMAT", "json");
    let out = git::network(&mut cmd).context("Cannot run gt")?;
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
        error["message"].as_str().unwrap_or_default()
    )
}

fn query(forge: &Forge, args: &[&str]) -> Result<Value> {
    call(forge, args)?.map_err(|error| failure(&error))
}

fn check_operand(slug: &str) -> Result<()> {
    ensure!(!slug.starts_with('-'), "gt would read {slug} as an option");
    Ok(())
}

/// `None` only if the instance says that this repository does not exist.
pub fn view(forge: &Forge, slug: &str) -> Result<Option<Value>> {
    check_operand(slug)?;
    match call(
        forge,
        &["repo", "view", slug, "--json", "id,full_name,ssh_url"],
    )? {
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

/// The SSH address that the instance announces. Its host and port can differ from those of
/// the web address, and gt clones from no other.
pub fn ssh_address(ctx: &Loaded, repo: &Repo) -> Result<String> {
    let forge = &ctx.cfg.forges[&repo.forge];
    let found = view(forge, &repo.slug())?
        .with_context(|| format!("{} does not exist on {}", repo.slug(), forge.host))?;
    let url = found["ssh_url"].as_str().context("Missing SSH address")?;
    ensure!(
        layout::resolve_remote(ctx, url, Some(&repo.forge))
            .is_ok_and(|remote| remote.identity(ctx) == repo.identity(ctx)),
        "{} has the SSH address {url}, which does not belong to {}. \
         If its SSH host is missing in the config, add it to the aliases of the forge",
        forge.host,
        repo.qualified()
    );
    Ok(url.to_owned())
}

/// The account that gt uses on this host, after the instance accepted its credentials.
pub fn login(forge: &Forge) -> Result<String> {
    let accounts = query(
        forge,
        &[
            "auth",
            "status",
            "--verify",
            "--json",
            "user,active,verified,error",
        ],
    )?;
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
        account["error"]
            .as_str()
            .unwrap_or("Credentials not verified")
    );
    let user = account["user"].as_str().filter(|user| !user.is_empty());
    Ok(user.context("Missing account name")?.to_owned())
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
    check_operand(slug)?;
    query(
        forge,
        &["repo", "fork", slug, "--json", "id,full_name,parent"],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_supported_versions_of_giteas_cli_pass() {
        let gitea = |version| format!("gt version {version}\nbuilt with go1.27.4\n");
        for version in ["2.0.0 (2026-11-18)", "2.1.0+5-g9cf7d40", "10.0.0"] {
            check_version(&gitea(version)).unwrap();
        }
        for version in ["1.2.0 (2026-11-01)", "development"] {
            let error = check_version(&gitea(version)).unwrap_err().to_string();
            assert!(error.contains("version 2 or newer"), "{error}");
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
}
