use std::{fs, process::Command};

use forgemap::platform::native;

#[test]
fn nested_gitlab_web_url_and_first_git_marker() {
    let dir = tempfile::tempdir().unwrap();
    let repo = native(dir.path().join("lab/group/sub/tool"));
    fs::create_dir_all(repo.join("nested/.git")).unwrap();
    fs::write(repo.join(".git"), "gitdir: fixture").unwrap();
    let cfg = dir.path().join("forgemap.config.json");
    fs::write(
        &cfg,
        r#"{"forges":{"work":{"type":"gitlab","dir":"lab","host":"lab.test"}}}"#,
    )
    .unwrap();
    for args in [
        vec![
            "path",
            "https://user:token@lab.test/group/sub/tool/-/issues/42",
        ],
        vec!["path", "/work:group/sub/tool/"],
        vec!["path", "--cloned", "/work:group/sub/tool/"],
        vec!["list", "--format", "path"],
    ] {
        let r = Command::new(env!("CARGO_BIN_EXE_forgemap"))
            .env("HOME", dir.path())
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .args(args)
            .arg("--config")
            .arg(&cfg)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        assert_eq!(
            String::from_utf8(r.stdout).unwrap(),
            format!("{}\n", repo.display())
        );
    }
    let nested = Command::new(env!("CARGO_BIN_EXE_forgemap"))
        .args(["path", "--cloned", "work:group/sub/tool/nested", "--config"])
        .arg(&cfg)
        .env("HOME", dir.path())
        .output()
        .unwrap();
    assert_eq!(nested.status.code(), Some(1));
    assert!(nested.stdout.is_empty());
}

#[test]
fn discovery_interleaves_wide_owners_and_visits_nested_branches() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("forgemap.config.json");
    fs::write(&cfg, r#"{"forges":{"z":{"type":"git","dir":"one","host":"one.test"},"a":{"type":"gitlab","dir":"two","host":"two.test"}}}"#).unwrap();
    let mut expected = Vec::new();
    let mut add = |forge: &str, slug: String| {
        fs::create_dir_all(dir.path().join(forge).join(&slug).join(".git")).unwrap();
        expected.push(slug);
    };
    // A branch occupies the first of S0's 32 directory workers.
    for i in 0..31 {
        add("one", format!("First/sibling-{i:02}"));
    }
    // Windows keeps only one of two names that differ in case.
    for name in [
        #[cfg(unix)]
        "Case",
        "a-b",
        "a.b",
        "aB",
        "a_b",
        "case",
        "\u{10000}",
        "\u{e000}",
    ] {
        add("one", format!("second/{name}"));
    }
    add("one", "First/sibling-31".into());
    add("one", "First/A.branch/linked".into());
    add("two", "another/team/repository".into());
    let result = Command::new(env!("CARGO_BIN_EXE_forgemap"))
        .env("HOME", dir.path())
        .args(["list", "--format", "slug", "--config"])
        .arg(&cfg)
        .output()
        .unwrap();
    assert!(result.status.success());
    assert_eq!(
        String::from_utf8(result.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        expected
    );
}

// Windows keeps only one of two names that differ in case.
#[cfg(unix)]
#[test]
fn exact_and_qualified_slugs_win_over_case_insensitive_matches() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("forgemap.config.json");
    fs::write(&cfg, r#"{"forges":{"hub":{"type":"github","host":"github.com","dir":"forge"}},"defaultForge":"hub"}"#).unwrap();
    for repo in ["Example", "example", "example-extra"] {
        fs::create_dir_all(dir.path().join("forge/owner").join(repo).join(".git")).unwrap();
    }
    for query in ["owner/example", "hub:owner/example"] {
        let r = Command::new(env!("CARGO_BIN_EXE_forgemap"))
            .env("HOME", dir.path())
            .args([
                "list", query, "--limit", "1", "--format", "slug", "--config",
            ])
            .arg(&cfg)
            .output()
            .unwrap();
        assert!(r.status.success());
        assert_eq!(r.stdout, b"owner/example\n");
    }
    let r = Command::new(env!("CARGO_BIN_EXE_forgemap"))
        .env("HOME", dir.path())
        .args(["path", "owner/examp", "--config"])
        .arg(&cfg)
        .output()
        .unwrap();
    assert!(r.status.success());
    assert_eq!(
        String::from_utf8(r.stdout).unwrap().trim_end(),
        dir.path().join("forge/owner/examp").to_str().unwrap()
    );
}
