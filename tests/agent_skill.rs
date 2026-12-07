use std::{collections::BTreeSet, process::Command};

/// The agent skill names only commands and options that the executable has.
#[test]
fn agent_skill_matches_the_cli() {
    let skill = include_str!("../skills/forgemap/SKILL.md");
    let mut commands = BTreeSet::new();
    for code in skill.split('`').skip(1).step_by(2) {
        // What follows ` -- ` belongs to another program.
        let code = code.split(" -- ").next().unwrap();
        let Some(args) = code.strip_prefix("forgemap ") else {
            continue;
        };
        let words = args.split_whitespace().collect::<Vec<_>>();
        let depth = if matches!(words[0], "tag" | "wt") {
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
            assert!(
                help.split(|c: char| c.is_whitespace() || c == ',')
                    .any(|word| word == *option),
                "unknown option {option} in `{code}`"
            );
        }
        commands.insert(words[0]);
    }
    for command in ["list", "path", "status", "clone", "wt"] {
        assert!(commands.contains(command), "the skill misses {command}");
    }
}
