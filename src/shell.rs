use crate::{
    color::Mark,
    config::{flag, home, strarg},
    output::printable,
    platform,
};
use anyhow::{Result, ensure};
use clap::ArgMatches;
use std::io::Write;
use zunder::shell::{Integration, Shell, valid_name};

pub const COMPLETE_ENV: &str = "FORGEMAP_COMPLETE";

fn completion(shell: &str, name: &str, out: &mut Vec<u8>) -> Result<()> {
    let script = match shell {
        "bash" => Some(include_str!("shell/completion.bash")),
        "powershell" => Some(include_str!("shell/completion.ps1")),
        _ => None,
    };
    if let Some(script) = script {
        write!(out, "{}", script.replace("FORGEMAP_WRAPPER", name))?;
        return Ok(());
    }
    Shell::detect(Some(shell))?.register(COMPLETE_ENV, "forgemap", name, out)?;
    Ok(())
}

/// PowerShell ignores the case of a function name.
fn same_name(shell: &str, a: &str, b: &str) -> bool {
    a == b || shell == "powershell" && a.eq_ignore_ascii_case(b)
}

/// `fm` and `fcd`, which call the wrapper under its chosen name.
fn aliases(shell: &str, name: &str, out: &mut Vec<u8>) -> Result<()> {
    if !same_name(shell, name, "fm") {
        let function = match shell {
            "fish" => "function fm --description forgemap\n  FORGEMAP_WRAPPER $argv\nend",
            "powershell" => "function fm { FORGEMAP_WRAPPER @args }",
            _ => "function fm {\n  \\FORGEMAP_WRAPPER \"$@\"\n}",
        };
        writeln!(out, "{}", function.replace("FORGEMAP_WRAPPER", name))?;
        completion(shell, "fm", out)?;
    }
    let fcd = match shell {
        "bash" => include_str!("shell/fcd.bash"),
        "fish" => include_str!("shell/fcd.fish"),
        "powershell" => include_str!("shell/fcd.ps1"),
        _ => include_str!("shell/fcd.zsh"),
    };
    write!(out, "{}", fcd.replace("FORGEMAP_WRAPPER", name))?;
    Ok(())
}

pub fn run(action: &str, a: &ArgMatches) -> Result<()> {
    let selected = Shell::detect(strarg(a, "shell"))?;
    let shell = selected.name();
    let name = strarg(a, "name").unwrap_or("forgemap");
    ensure!(valid_name(name), "Invalid shell function name");
    let short = flag(a, "aliases");
    ensure!(
        !short || !same_name(shell, name, "fcd"),
        "--aliases already uses fcd for `forgemap cd`. Choose another --name."
    );
    if !flag(a, "install") {
        let mut script = Vec::new();
        if action == "shell-init" {
            let wrapper = if shell == "fish" {
                include_str!("shell/wrapper.fish")
            } else if shell == "powershell" {
                include_str!("shell/wrapper.ps1")
            } else {
                include_str!("shell/wrapper.bash")
            };
            let mut wrapper = wrapper.replace("FORGEMAP_WRAPPER", name);
            if short {
                match shell {
                    "fish" => {}
                    "powershell" => writeln!(
                        script,
                        "Remove-Item Alias:fm, Alias:fcd -Force -ErrorAction SilentlyContinue"
                    )?,
                    _ => {
                        writeln!(script, "builtin unalias fm fcd 2>/dev/null || :")?;
                        // The shell expands an alias in `fm() {` while it reads the script,
                        // in zsh even before it runs the line above.
                        wrapper = wrapper
                            .replace(&format!("\n{name}() {{"), &format!("\nfunction {name} {{"));
                    }
                }
            }
            write!(script, "{wrapper}")?;
        }
        completion(shell, name, &mut script)?;
        if short {
            aliases(shell, name, &mut script)?;
        }
        if crate::output::structured(a) {
            return crate::output::report(
                a,
                serde_json::json!({"shell":shell,"script":String::from_utf8(script)?}),
            );
        }
        std::io::stdout().write_all(&script)?;
        return Ok(());
    }
    let file = selected.profile(&home()?, platform::program)?;
    let completion = ["completion", shell];
    if action == "completion" {
        selected.install(&file, "forgemap", Integration::Completion, &[&completion])?;
    } else {
        let mut init = vec!["shell-init", shell];
        if name != "forgemap" {
            init.extend(["--name", name]);
        }
        if short {
            init.push("--aliases");
        }
        selected.install(&file, "forgemap", Integration::Shell, &[&init, &completion])?;
    }
    let path = printable(&file.to_string_lossy());
    Mark::Success.say(format!("Shell integration in {path}"));
    crate::output::result(a, serde_json::json!({"shell":shell,"path":file.to_str()}))
}
