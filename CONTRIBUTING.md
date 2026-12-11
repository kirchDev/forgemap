# Contributing to forgemap

This project follows the [Contributor Covenant Code of Conduct](CODE_OF_CONDUCT.md). By participating, you agree to uphold it.

## Reporting issues

- **Questions, ideas, possible bugs**: the [Discord forum](https://discord.kirch.dev/).
- **Confirmed bugs**: a [Bug report](https://github.com/kirchDev/forgemap/issues/new?template=bug_report.yml), with a minimal reproduction.
- **Features**: a [Feature request](https://github.com/kirchDev/forgemap/issues/new?template=feature_request.yml).
- **Security vulnerabilities**: **never** a public issue — follow [SECURITY.md](SECURITY.md).

## Development setup

Install Rust with rustup (the repository pins the toolchain), Git, Python 3 and Node 24 with pnpm 12. Run `pnpm install --frozen-lockfile` to install the contributor tools and Husky hooks. Configured GitHub, GitLab and Gitea forges use `gh`, `glab` and `gt`.

The transition gate is `pnpm check && pnpm typecheck && pnpm test && pnpm build`. It checks formatting, Clippy, Rust types and CLI behavior, then builds the optimized binary. Run `pnpm check:fix` to apply formatting.

For coverage install the pinned Rust toolchain's `llvm-tools-preview` component and `cargo-llvm-cov` 0.9.3. `pnpm test:coverage` runs the Rust tests under coverage, writes `coverage/lcov.info` and fails below 88 % line coverage.

`pnpm bench` runs Criterion on a cold scan, a warm cache hit and an expired-cache rebuild. Tune its layout with `FORGEMAP_BENCH_FORGES`, `FORGEMAP_BENCH_OWNERS`, `FORGEMAP_BENCH_REPOS` and `FORGEMAP_BENCH_RUNS`, with a minimum of 10 statistical samples.

### Trying the CLI locally

```bash
cargo build --locked
export PATH="$PWD/target/debug:$PATH"
eval "$(forgemap shell-init)"   # fish: forgemap shell-init fish | source
```

## Brand

Write `/f/orgemap` in plain text. The wordmark uses DejaVu Sans Mono Bold (700), outlined in the SVGs. Only the two slashes take the ember color.

`--version` and `-V` print the bold wordmark with truecolor ember slashes or ANSI color 209 on a color terminal, and plain `forgemap <version>` when stdout is redirected, `NO_COLOR` is nonempty, `TERM=dumb` or `--color never` is set.

| Theme | Slashes   | Letters   | Background | ANSI truecolor    | ANSI 256   |
| ----- | --------- | --------- | ---------- | ----------------- | ---------- |
| Light | `#c2410c` | `#15171e` | `#ffffff`  | `38;2;194;65;12`  | `38;5;166` |
| Dark  | `#fb923c` | `#e8ebf2` | `#0b0f17`  | `38;2;251;146;60` | `38;5;209` |

Use `wordmark.svg` for the full name and `mark.svg` for the compact `/f/`. Both have a `-dark.svg` variant. The favicon follows the color scheme, and `favicon-small.svg` is tuned for 16 px. The [brand directory](docs/_assets/brand/) contains the SVGs and the palette, font and terminal settings in [theme.json](docs/_assets/brand/theme.json).

## Branching & PRs

1. Branch off `dev` and open the PR against `dev`. Never push to `main`.
2. Conventional Commits, enforced by commitlint. Mark a breaking change with `!` or a `BREAKING CHANGE:` footer.
3. One concern per PR.
4. Code changes need tests — a regression test for a fix, the happy path plus an edge case for a feature.
5. Changing a default? Update the README and the command's help text.

Husky lints and formats staged files on commit; if a hook fails, fix it and commit again — **no `--no-verify`** unless explicitly asked.

## Releases

Once the `dev` → `main` promotion PR is merged, release-please opens a release PR on `main`, and merging it cuts the release, so you never bump a version or edit `CHANGELOG.md` yourself. How releases are signed and published is in [Release and distribution](https://forgemap.dev/contributing/release-and-distribution).

## Agent instructions

Agent guidance lives in [`AGENTS.md`](AGENTS.md); Claude Code (v2.1.277+) loads it only while no `CLAUDE.md` or `CLAUDE.local.md` sits in or above the working directory, so don't add one.

## License

By contributing, you agree that your contributions will be licensed under the [MIT License](LICENSE).
