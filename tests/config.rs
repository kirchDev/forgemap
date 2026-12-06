use std::{fs, process::Command};

#[test]
fn edit_host_preserves_yaml_comments_and_unrelated_quotes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("forgemap.config.yaml");
    fs::write(&file, "# team layout\nroot: './repos'\ndefaultForge: lab\nforges:\n  lab:\n    type: gitlab\n    host: old.example # internal\n    dir: git\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_forgemap"))
        .args(["forge", "edit", "lab", "--host", "new.example", "--config"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        "# team layout\nroot: './repos'\ndefaultForge: lab\nforges:\n  lab:\n    type: gitlab\n    host: new.example # internal\n    dir: git\n"
    );
}

#[test]
fn adding_a_forge_to_an_existing_yaml_mapping_keeps_sibling_comments() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("forgemap.config.yaml");
    let existing =
        "forges:\n  lab:\n    type: gitlab\n    host: lab.example # internal\n    dir: git\n";
    fs::write(&file, existing).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_forgemap"))
        .args([
            "forge", "add", "hub", "--type", "github", "--dir", "src", "--config",
        ])
        .arg(&file)
        .env("HOME", dir.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let text = fs::read_to_string(file).unwrap();
    assert!(text.contains("host: lab.example # internal"));
    let cfg: serde_json::Value = serde_saphyr::from_str(&text).unwrap();
    assert_eq!(cfg["forges"]["hub"]["host"], "github.com");
    assert_eq!(cfg["forges"]["lab"]["dir"], "git");
}
