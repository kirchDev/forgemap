# forgemap

Rust CLI (Clap, pinned by `rust-toolchain.toml`) managing a local layout `<root>/<forge.dir>/<namespace…>/<repo>`.

## Layout rules

- **The namespace is variable-depth.** `src/layout.rs` alone bounds it (`MAX_DEPTH`, the `.git` marker, per-forge-type depth); scan, cache, evaluate and slug resolution share it — never re-encode a depth.
- **A directory holding a `.git` entry (file or directory) is a repo.** The scan stops at the first marker and never descends into a repo; a plain directory under a forge dir is not a repo — `validate` reports it as a hint.
- **`layout::parse` stays pure.** Depth is checked against the forge type in `Slug::resolve` — `github` still rejects `a/b/c`.

## Commands and forges

- `src/cli.rs` defines the clap derive tree dispatched by `zunder::App`. Keep the legacy reports stable and test the versioned JSON path in `src/output.rs`. `list` is listing and search in one — don't add a `search` command. `move --agents` carries Claude Code / Codex session state via `src/agents.rs`.
- `src/mcp.rs` serves some commands over MCP. A tool only starts this executable with fixed arguments: new behavior belongs in the command. Keep out whatever deletes checkouts, runs programs or skips a check, keep the annotations true, and write nothing but protocol messages to stdout. See [the decision](docs/99.adr/8.mcp-server.md).
- `src/install.rs` identifies the install owner. `src/release.rs` provides the updater's network client. Only explicit `self-update` and the detached refresh worker fetch update metadata. Ordinary commands can read the cache and schedule a worker. Standalone updates verify the signed assets before replacement. See [the network decision](docs/99.adr/3.update-check.md).
- A change that requires work from the user on update, such as every breaking change, adds a guide `skills/update-forgemap/upgrades/X.Y.Z.md` in the same PR, named after the release that will contain it. A release without such work gets none. The guide says when it applies, whether its steps come before or after the update, how to tell that they are done and how to check them.
- Forges dispatch by type in `src/git.rs`.
  - `github` → `gh`; `gitlab` → `glab`, **required, never a silent git fallback**, every call sets `GITLAB_HOST=<forge.host>`.
  - `git` → plain `git clone`, ssh unless `protocol: 'https'`; the fallback for GitLab-shaped remotes without `glab`.
  - `azure-devops` → plain `git clone`; its address rules live in `azure_parts` in `src/layout.rs`. No listing, no `create`.
  - `gitea` → Gitea's `gt`, version 2 only, through `src/gitea.rs`: **required, never a silent git fallback**. It checks that `gt` is Gitea's CLI before the first call, and every call passes `--host <forge.host>`. Only `gt`'s own commands, no `gt api`. Git clones over SSH only from the announced address that forgemap checked.
  - `codeberg` is typed but unimplemented — the adapter returns an error and points at `type: 'git'`, which also serves Forgejo and Gitea before 28.

## Platforms

- Use `zunder-platform` for child processes and access checks. The remaining platform differences live in `src/unix.rs` and `src/windows.rs`, which offer the same functions as `platform`. Use `platform::canonicalize`, never the one of `std`, or `\\?\` paths reach Git and the output.
- Where Unix checks owner and mode, Windows checks the access list. A check that cannot be made refuses.

## Config

TOML, YAML and JSON load through `src/config.rs` and `zunder-config`. Precedence is `--config`, `FORGEMAP_CONFIG`, walk-up from cwd, then `$XDG_CONFIG_HOME/forgemap`. Keep alternate formats readable and conversion explicit. After a schema change, run `cargo run --locked --example config-schema > forgemap.schema.json` and `pnpm exec oxfmt forgemap.schema.json`.

- **User `forges` replace the defaults wholesale — never deep-merge**, or the built-in `github` forge leaks in and `validate` demands `gh`.

## Gate

`pnpm check && pnpm typecheck && pnpm test && pnpm build` keeps the stable CI entry points. Check runs oxfmt, `cargo fmt --check`, Clippy on all targets with warnings denied, and Rust tests. Typecheck checks all Cargo targets and build produces the optimized executable. Use Python 3 for CLI fixtures, Node 24 and pnpm 12 for contributor tooling. CI requires at least 88% Rust line coverage through `pnpm test:coverage`. `src/self_update_tests.rs` runs the updater from a temporary home against a loopback release server; its signing key and release version exist only under `cfg(test)`, never in a shipped build. CI runs the local checks in parallel. `pnpm check:meta` runs the formatting, documentation and CI harness tests. The Rust jobs cover the remaining commands. Keep the four local entry points intact.

Windows runs every test. `scripts/ci/windows-plan.py` inventories the Python fixtures, deletion cases and Windows-specific cases. One Windows runner builds test binaries and the fixture launcher for the current run and packs them with `tests/` and the group runner into one archive. The matrix jobs have no checkout. Each checks the digest of that archive before unpacking it, then cross-checks its Rust selectors against the binaries. A fixture that reads a repository file outside `tests/` at run time needs it in `SOURCES` of `scripts/ci/windows-run.py`. `windows-rest.py` discovers other Cargo test targets and runs unit tests and doctests. Keep the sharded suites in sync with that exclusion. Linux uses independent fixture processes for collection and T3 on GitHub Actions. Explicit selectors still go to unittest. Run `pnpm test:ci` after changing the partitioning. `tests/shim` turns a fixture script into a program there. Run the synthetic fixtures with disposable Git, shell and agent state.

A Windows shard runs its Python cases in three processes at once, next to its Rust targets (`tests/collection.rs`). A case that waits for something needs a limit that also holds on a busy runner.

## House style

Tooling mirrors the kirchDev scaffold (`../scaffold/`) — diff against it before bumping configs.

- Use rustfmt and Clippy on Rust. Keep oxfmt pinned for contributor files.
- **oxfmt formats Markdown** — run `pnpm exec oxfmt <file>` after editing prose. `README.md` and `AGENTS.md` are free-form prose and excluded (`.oxfmtrc.json`, `lint-staged.config.mjs`); don't reformat them.
- **Conventional Commits** via commitlint, breaking changes with `!` or `BREAKING CHANGE:`; husky hooks are required — no `--no-verify` unless asked.
- **pnpm settings live in `pnpm-workspace.yaml`**, not `.npmrc`. Commit `pnpm-lock.yaml` changes.
- **`minimumReleaseAge: 4320`** blocks fresh versions — override locally if urgent, never change the default.
- Integration tests in `tests/` exercise the executable. Criterion in `benches/scan.rs` measures cold scans, warm cache hits and rebuilds on temporary layouts.

## Website

- `apps/www` builds forgemap.dev with Nuxt and `@kirchdev/duxt` from `docs/`: its own pnpm root and lockfile, so a root install never pulls in Nuxt. `pnpm generate` there must stay green; it fails on a broken link, so link repository files outside `docs/` by their GitHub URL.
- Every `:partly` comparison cell needs a short hover note explaining the limitation or condition, verified against the project's documentation or source. Use notes on `:yes` and `:no` only when the mark could otherwise mislead. See the [comparison guidelines](docs/6.contributing/3.website.md#write-comparison-tables).
- `apps/www/wrangler.jsonc` names the Worker `forgemap-www` and holds **no `routes`**: hostnames, routes, DNS and the `docs` environment live in `kirchDev/infrastructure`, which attaches the routes to that name.
- `.github/workflows/ci.yml` calls `site.yml` for PRs without deployment secrets. It verifies checkout and release sources in parallel. Site publication is restricted to `main` pushes, the release workflow and manual runs on `main`.

## Releases and CI

- **`dev` is the integration branch**; `promotion-pr.yml` keeps the `dev → main` PR open. Merge it with a **merge commit, never squash** — bumpthis needs the individual `feat:`/`fix:` commits.
- bumpthis runs on `main` only and prepares the release PR (`bumpthis.toml`). Merging it makes `release.yml` create a draft release, sign the archives, publish the draft and then npm, crates.io and the Homebrew formula in `kirchDev/homebrew-tap`. Keep `draft = true`: without it a release is public before its signed files exist. Leave the version in `Cargo.toml`, `Cargo.lock` and `package.json` and the changelog to the release PR.
- Workflows call pinned reusable workflows from `kirchDev/workflows` (`.github/workflows/`).
- Dependabot targets **`dev`**, with a 3-day cooldown matching the release-age gate (`.github/dependabot.yml`).
