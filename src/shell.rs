use crate::{
    color::Mark,
    config::{flag, home, strarg},
    output::printable,
    platform,
};
use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use std::{env, fs, io::Write, path::Path};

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
    let shells = clap_complete::env::Shells::builtins();
    let adapter = shells.completer(shell).context("Unsupported shell")?;
    if shell == "zsh" {
        writeln!(
            out,
            "if [[ -o interactive ]] && (( ! $+functions[compdef] )); then autoload -Uz compinit && compinit; fi"
        )?;
        writeln!(out, "if (( $+functions[compdef] )); then")?;
    }
    adapter.write_registration(COMPLETE_ENV, "forgemap", name, "forgemap", out)?;
    if shell == "zsh" {
        writeln!(out, "fi")?;
    }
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
    let default = env::var("SHELL").unwrap_or_default();
    let exe = Path::new(&default).file_name().and_then(|v| v.to_str());
    let exe = exe.map(|name| name.strip_suffix(".exe").unwrap_or(name));
    let powershell = exe
        .filter(|exe| {
            ["pwsh", "pwsh.exe", "powershell", "powershell.exe"]
                .iter()
                .any(|name| exe.eq_ignore_ascii_case(name))
        })
        .map(|_| default.as_str());
    let shell = strarg(a, "shell").unwrap_or_else(|| match exe {
        Some("bash") => "bash",
        Some("fish") => "fish",
        _ if powershell.is_some() => "powershell",
        None if cfg!(windows) || env::var_os("PSModulePath").is_some() => "powershell",
        _ => "zsh",
    });
    let name = strarg(a, "name").unwrap_or("forgemap");
    ensure!(
        !name.is_empty()
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)),
        "Invalid shell function name"
    );
    let short = flag(a, "aliases");
    ensure!(
        !short || !same_name(shell, name, "fcd"),
        "--aliases already uses fcd for `forgemap cd`. Choose another --name."
    );
    let rc = match shell {
        "bash" => ".bashrc",
        "zsh" => ".zshrc",
        "fish" => ".config/fish/config.fish",
        "powershell" => "",
        _ => bail!("Unsupported shell"),
    };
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
    let file = if shell == "powershell" {
        powershell_profile(powershell)?
    } else {
        home()?.join(rc)
    };
    let bytes = match fs::read(&file) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err.into()),
    };
    let (existing, bom) = decode_profile(&bytes, shell == "powershell")?;
    let label = if action == "completion" {
        "completion"
    } else {
        "shell"
    };
    let loader = |cmd: String| {
        if shell == "fish" {
            format!("forgemap {cmd} | source")
        } else if shell == "powershell" {
            format!("forgemap {cmd} | Out-String | Invoke-Expression")
        } else {
            format!(r#"eval "$(forgemap {cmd})""#)
        }
    };
    let mut lines = vec![];
    if label == "shell" {
        let mut opt = String::new();
        if name != "forgemap" {
            opt = format!(" --name {name}");
        }
        if short {
            opt.push_str(" --aliases");
        }
        lines.push(loader(format!("shell-init {shell}{opt}")));
    }
    lines.push(loader(format!("completion {shell}")));
    let next = install_block(&existing, label, &lines)?;
    if next != existing {
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(&file, encode_profile(&next, bom))?;
    }
    let path = printable(&file.to_string_lossy());
    Mark::Success.say(format!("Shell integration in {path}"));
    crate::output::result(a, serde_json::json!({"shell":shell,"path":file.to_str()}))
}

const UTF16_LE: &[u8] = &[0xff, 0xfe];
const UTF16_BE: &[u8] = &[0xfe, 0xff];
const UTF8_BOM: &[u8] = &[0xef, 0xbb, 0xbf];

fn decode_profile(bytes: &[u8], powershell: bool) -> Result<(String, &[u8])> {
    if powershell {
        for bom in [UTF16_LE, UTF16_BE] {
            if let Some(text) = bytes.strip_prefix(bom) {
                let (pairs, remainder) = text.as_chunks::<2>();
                ensure!(remainder.is_empty(), "Incomplete UTF-16 profile");
                let decode = if bom == UTF16_LE {
                    u16::from_le_bytes
                } else {
                    u16::from_be_bytes
                };
                let units: Vec<_> = pairs.iter().copied().map(decode).collect();
                return Ok((String::from_utf16(&units)?, bom));
            }
        }
    }
    let bom = if bytes.starts_with(UTF8_BOM) {
        UTF8_BOM
    } else {
        &[]
    };
    Ok((std::str::from_utf8(&bytes[bom.len()..])?.to_owned(), bom))
}

fn encode_profile(text: &str, bom: &[u8]) -> Vec<u8> {
    let mut bytes = bom.to_vec();
    match bom {
        UTF16_LE => bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes)),
        UTF16_BE => bytes.extend(text.encode_utf16().flat_map(u16::to_be_bytes)),
        _ => bytes.extend_from_slice(text.as_bytes()),
    }
    bytes
}

fn install_block(existing: &str, label: &str, lines: &[String]) -> Result<String> {
    let nl = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let start = format!("# >>> forgemap {label} >>>");
    let end = format!("# <<< forgemap {label} <<<");
    let block = format!("{start}{nl}{}{nl}{end}{nl}", lines.join(nl));
    let mut next = String::new();
    let mut inserted = false;
    let mut closing = None;
    for raw in existing.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        if let Some(marker) = closing {
            if line == marker {
                closing = None;
            }
        } else if line == start || (label == "shell" && line == "# >>> forgemap shell-init >>>") {
            closing = Some(if line == start {
                end.as_str()
            } else {
                "# <<< forgemap shell-init <<<"
            });
            if !inserted {
                next.push_str(&block);
                inserted = true;
            }
        } else {
            next.push_str(raw);
        }
    }
    ensure!(closing.is_none(), "Incomplete shell integration block");
    if !inserted {
        if !next.is_empty() {
            if !next.ends_with('\n') {
                next.push_str(nl);
            }
            next.push_str(nl);
        }
        next.push_str(&block);
    }
    Ok(next)
}

fn powershell_profile(selected: Option<&str>) -> Result<std::path::PathBuf> {
    let query =
        "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); [Console]::Write($PROFILE)";
    // SHELL is commonly unset on Windows. Locate the edition that launched this
    // process rather than using the first installed edition's profile.
    let mut probe = query.to_owned();
    if cfg!(windows) && selected.is_none() {
        probe = format!(
            r#"
$caller = Get-CimInstance Win32_Process -Filter 'ProcessId = {pid}' -ErrorAction SilentlyContinue
if ($caller) {{
    $shell = Get-Process -Id $caller.ParentProcessId -ErrorAction SilentlyContinue
    if ($shell.ProcessName -in 'pwsh','powershell' -and $shell.Path -ne (Get-Process -Id $PID).Path) {{
        [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
        $profilePath = & $shell.Path -NoLogo -NoProfile -NonInteractive -Command '{query}'
        [Console]::Write($profilePath)
        exit $LASTEXITCODE
    }}
}}
{query}"#,
            pid = std::process::id()
        );
    }
    let candidates: &[&str] = match selected.as_ref() {
        Some(exe) => std::slice::from_ref(exe),
        None => &["pwsh", "powershell"],
    };
    for exe in candidates {
        let search = env::var_os("PATH").unwrap_or_default();
        let program = platform::program(exe.as_ref(), &env::current_dir()?, &search);
        let out = match std::process::Command::new(program)
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &probe,
            ])
            .output()
        {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            result => result?,
        };
        ensure!(
            out.status.success(),
            "Cannot determine PowerShell profile with {exe}"
        );
        let file = std::path::PathBuf::from(String::from_utf8(out.stdout)?);
        ensure!(
            file.is_absolute(),
            "PowerShell returned an invalid profile path"
        );
        return Ok(file);
    }
    bail!("PowerShell is required to locate $PROFILE");
}
