use std::{collections::BTreeSet, fs, path::Path, process::Command};

/// Checks that the executable has the commands and options in a text, and returns the commands.
fn commands(text: &str) -> BTreeSet<&str> {
    let mut commands = BTreeSet::new();
    for code in text.split('`').skip(1).step_by(2) {
        // What follows ` -- ` belongs to another program.
        let code = code.split(" -- ").next().unwrap();
        let Some(args) = code.strip_prefix("forgemap ") else {
            continue;
        };
        let words = args.split_whitespace().collect::<Vec<_>>();
        let depth = if matches!(words[0], "config" | "tag" | "wt") {
            2
        } else {
            1
        };
        let out = Command::new(env!("CARGO_BIN_EXE_forgemap"))
            .args(&words[..depth])
            .arg("--help")
            .output()
            .unwrap();
        assert!(out.status.success(), "unknown command in `{code}`");
        let help = String::from_utf8(out.stdout).unwrap();
        for option in words.iter().filter(|word| word.starts_with("--")) {
            // Clap appends an ellipsis to repeatable switches such as --json.
            assert!(
                help.split(|c: char| c.is_whitespace() || c == ',')
                    .any(|word| word.strip_suffix("...").unwrap_or(word) == *option),
                "unknown option {option} in `{code}`"
            );
        }
        commands.insert(words[0]);
    }
    commands
}

#[test]
fn agent_skill_matches_the_cli() {
    let commands = commands(include_str!("../skills/forgemap/SKILL.md"));
    for command in ["list", "path", "status", "clone", "wt"] {
        assert!(commands.contains(command), "the skill misses {command}");
    }
    assert!(!commands.contains("self-update"));
}

#[test]
fn update_skill_matches_the_cli() {
    let skill = include_str!("../skills/update-forgemap/SKILL.md");
    assert!(commands(skill).contains("self-update"));
    for request in [
        "Klone das Repo",
        "find my checkout",
        "update Forgemap",
        "sync my repositories",
    ] {
        assert!(skill.contains(request), "no route for \"{request}\"");
    }
}

#[test]
fn upgrade_guides_match_the_cli_and_are_named_after_a_version() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/update-forgemap/upgrades");
    let mut versions = BTreeSet::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        let version = name.strip_suffix(".md").unwrap_or_default();
        let parts = version.split('.').collect::<Vec<_>>();
        assert!(
            parts.len() == 3
                && parts
                    .iter()
                    .all(|part| part.parse::<u64>().is_ok_and(|n| n.to_string() == *part)),
            "{name} is not named after a version"
        );
        let guide = fs::read_to_string(&path).unwrap();
        assert!(guide.starts_with(&format!("# Forgemap {version}\n")));
        commands(&guide);
        versions.insert(version.to_owned());
    }
    for version in ["0.15.0", "0.19.0"] {
        assert!(versions.contains(version), "no guide for {version}");
    }
}
