use criterion::{Criterion, criterion_group, criterion_main};
use forgemap::config::{Config, Forge, Loaded};
use forgemap::layout::{cached_in, scan};
use std::{env, fs, hint::black_box};

fn setting(name: &str, default: usize) -> usize {
    match env::var(format!("FORGEMAP_BENCH_{name}")) {
        Ok(value) => value
            .parse()
            .ok()
            .filter(|n| *n > 0)
            .unwrap_or_else(|| panic!("FORGEMAP_BENCH_{name} must be a positive integer")),
        Err(_) => default,
    }
}

fn benchmark(c: &mut Criterion) {
    let (forges, owners, repos) = (
        setting("FORGES", 1),
        setting("OWNERS", 20),
        setting("REPOS", 10),
    );
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.forges.clear();
    for f in 0..forges {
        let dir = format!("forge{f}");
        for o in 0..owners {
            for r in 0..repos {
                fs::create_dir_all(
                    root.path()
                        .join(&dir)
                        .join(format!("owner{o}/repo{r}/.git")),
                )
                .unwrap();
            }
        }
        cfg.forges.insert(
            dir.clone(),
            Forge {
                kind: "git".into(),
                host: format!("f{f}.example"),
                dir,
                ..Forge::default()
            },
        );
    }
    let ctx = Loaded {
        cfg,
        file: None,
        dir: root.path().into(),
        source: "benchmark",
    };
    let mut group = c.benchmark_group(format!("layout/{forges}x{owners}x{repos}"));
    // Criterion needs at least ten samples for statistical analysis.
    group.sample_size(setting("RUNS", 10).max(10));
    assert_eq!(scan(&ctx).unwrap().repos.len(), forges * owners * repos);
    group.bench_function("cold-scan", |b| b.iter(|| black_box(scan(&ctx).unwrap())));
    assert_eq!(
        cached_in(&ctx, cache.path(), u64::MAX).unwrap().len(),
        forges * owners * repos
    );
    group.bench_function("warm-cache", |b| {
        b.iter(|| black_box(cached_in(&ctx, cache.path(), u64::MAX).unwrap()))
    });
    group.bench_function("rebuild", |b| {
        b.iter(|| black_box(cached_in(&ctx, cache.path(), 0).unwrap()))
    });
}
criterion_group!(benches, benchmark);
criterion_main!(benches);
