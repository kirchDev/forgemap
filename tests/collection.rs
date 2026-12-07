use std::process::Command;

#[test]
fn collection_workflows() {
    let status = Command::new("python3")
        .args(["tests/collection.py", "-v"])
        .env("FORGEMAP_FIXTURE_BINARY", env!("CARGO_BIN_EXE_forgemap"))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .status()
        .unwrap();
    assert!(status.success(), "synthetic collection workflows failed");
}
