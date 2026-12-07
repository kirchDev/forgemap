use std::process::Command;

#[test]
fn dev_build_reports_a_blocker_without_a_lookup() {
    let binary = env!("CARGO_BIN_EXE_forgemap");
    if !env!("FORGEMAP_VERSION").contains("-dev.") {
        return;
    }
    let report = Command::new(binary)
        .args(["self-update", "--json"])
        .output()
        .unwrap();
    assert_eq!(report.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    assert!(json["blocked"].as_str().unwrap().contains("git"));
    assert!(json["latest"].is_null());
    assert!(json["command"].is_null());
}

#[test]
fn the_shipped_program_has_no_test_key_override() {
    let program = std::fs::read(env!("CARGO_BIN_EXE_forgemap")).unwrap();
    let contains = |text: &[u8]| program.windows(text.len()).any(|w| w == text);
    assert!(contains(b"FORGEMAP_DOWNLOAD_URL"));
    assert!(!contains(b"FORGEMAP_TEST_RELEASE_KEY"));
}
