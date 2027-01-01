use crate::{cli, config::Loaded, layout};
use clap::{Command, ValueHint};
use clap_complete::engine::{ArgValueCandidates, CompletionCandidate};
use std::{collections::BTreeSet, env, ffi::OsString, path::Path};

pub const SHELLS: [&str; 4] = ["bash", "zsh", "fish", "powershell"];

// The shell passes its tokenized command after `--`. Only value completion
// needs the user's config. Flags and subcommands also work in a broken layout.
fn option_value(flag: &str) -> Option<OsString> {
    let mut args = env::args_os().skip_while(|word| word != "--").skip(2);
    let prefix = format!("{flag}=");
    let mut result = None;
    while let Some(word) = args.next() {
        if word == "--" {
            break;
        }
        if word == flag {
            result = args.next();
        } else if let Some(value) = word.to_str().and_then(|word| word.strip_prefix(&prefix)) {
            result = Some(value.into());
        }
    }
    result
}

fn candidates(kind: &str) -> anyhow::Result<Vec<CompletionCandidate>> {
    let explicit = option_value("--config");
    let ctx = Loaded::load_path_from(explicit.as_deref().map(Path::new), &env::current_dir()?)?;
    let mut values = BTreeSet::new();
    match kind {
        "forge" => values.extend(ctx.cfg.forges.into_keys()),
        "profile" => values.extend(ctx.cfg.profiles.into_keys()),
        _ => {
            let selected = option_value("--forge");
            for repo in layout::scan_quietly(&ctx)?.repos {
                if selected.as_ref().is_some_and(|f| f != repo.forge.as_str()) {
                    continue;
                }
                if kind == "namespace" {
                    values.insert(repo.owner.clone());
                    for (i, _) in repo.owner.match_indices('/') {
                        values.insert(repo.owner[..i].to_owned());
                    }
                } else {
                    values.insert(repo.slug());
                    values.insert(repo.qualified());
                }
            }
        }
    }
    Ok(values.into_iter().map(CompletionCandidate::new).collect())
}

pub fn command() -> Command {
    decorate(cli::command(), "")
}

fn decorate(cmd: Command, parent: &str) -> Command {
    let name = cmd.get_name().to_owned();
    cmd.mut_args(|arg| {
        let id = arg.get_id().as_str();
        let kind = match (parent, name.as_str(), id) {
            (_, _, "forge" | "namespace" | "profile") => Some(id),
            ("forge", "edit" | "remove", "key") | ("forge", "remove", "default") => Some("forge"),
            (_, _, "slug" | "repo") | (_, "list" | "pick", "query") => Some("slug"),
            _ => None,
        };
        if let Some(kind) = kind {
            let kind = kind.to_owned();
            return arg.add(ArgValueCandidates::new(move || {
                candidates(&kind).unwrap_or_default()
            }));
        }
        let fixed: &[&'static str] = match (parent, name.as_str(), id) {
            (_, _, "shell") => &SHELLS,
            ("forge", _, "protocol") => &["ssh", "https"],
            ("forge", _, "type") => &[
                "github",
                "gitlab",
                "git",
                "azure-devops",
                "gitea",
                "codeberg",
            ],
            (_, "import", "type") => &["forgemap"],
            (_, "list", "zunder.format") => &["auto", "pretty", "path", "slug", "json", "yaml"],
            ("config", "migrate", "zunder.format") => &["yaml", "json"],
            (_, "status" | "import", "zunder.format") => &["pretty", "json", "yaml"],
            (_, _, "zunder.format") => &["json", "yaml"],
            (_, _, "zunder.schema") => &["v1", "legacy"],
            _ => &[],
        };
        if !fixed.is_empty() {
            return arg.value_parser(clap::builder::PossibleValuesParser::new(
                fixed.iter().copied(),
            ));
        }
        match id {
            "out" | "path" | "dir" => arg.value_hint(ValueHint::DirPath),
            "config" | "file" => arg.value_hint(ValueHint::FilePath),
            _ => arg,
        }
    })
    .mut_subcommands(|sub| decorate(sub, &name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_covers_the_public_command_tree() {
        let mut cli = cli::command();
        cli.build();
        check_command(&cli, vec!["forgemap".into()]);
    }

    fn check_command(cli: &Command, path: Vec<OsString>) {
        let candidates = |word: &str| {
            let mut args = path.clone();
            args.push(word.into());
            clap_complete::engine::complete(&mut command(), args, path.len(), None)
                .unwrap()
                .into_iter()
                .map(|c| c.get_value().to_owned())
                .collect::<BTreeSet<_>>()
        };
        let longs = candidates("--");
        let shorts = candidates("-");
        for arg in cli.get_arguments().filter(|a| !a.is_hide_set()) {
            for long in arg.get_long_and_visible_aliases().unwrap_or_default() {
                let key = format!("--{long}");
                assert!(longs.contains(&OsString::from(&key)), "{path:?} {key}");
            }
            if let Some(short) = arg.get_short() {
                let key = format!("-{short}");
                assert!(shorts.contains(&OsString::from(&key)), "{path:?} {key}");
            }
        }

        for sub in cli.get_subcommands().filter(|c| !c.is_hide_set()) {
            for name in std::iter::once(sub.get_name()).chain(sub.get_visible_aliases()) {
                assert!(
                    candidates(name).contains(&OsString::from(name)),
                    "{path:?} {name}"
                );
            }
            let mut nested = path.clone();
            nested.push(sub.get_name().into());
            check_command(sub, nested);
        }
    }
}
