# Contributing to forgemap

This project follows the [Contributor Covenant Code of Conduct](CODE_OF_CONDUCT.md). By participating, you agree to uphold it.

## Reporting issues

- **Questions, ideas, possible bugs**: the [Discord forum](https://discord.kirch.dev/).
- **Confirmed bugs**: a [Bug report](https://github.com/kirchDev/forgemap/issues/new?template=bug_report.yml), with a minimal reproduction.
- **Features**: a [Feature request](https://github.com/kirchDev/forgemap/issues/new?template=feature_request.yml).
- **Security vulnerabilities**: **never** a public issue — follow [SECURITY.md](SECURITY.md).

## Development setup

Install Rust with rustup (the repository pins the toolchain), Git, Python 3 and Node 24 with pnpm 12. Run `pnpm install --frozen-lockfile` to install the contributor tools and Husky hooks. Configured GitHub and GitLab forges use `gh` and `glab`.

The transition gate is `pnpm check && pnpm typecheck && pnpm test && pnpm build`. It checks formatting, Clippy, Rust types and CLI behavior, then builds the optimized binary. Run `pnpm check:fix` to apply formatting.

For coverage install minisign, npm, the pinned Rust toolchain's `llvm-tools-preview` component and `cargo-llvm-cov` 0.9.3. From a checkout with the v0.14.0 tag, `pnpm test:coverage` builds the historical reference, downloads the digest-checked published S0 package and runs the Rust tests plus the upgrade fixture (`scripts/upgrade/update.py`) against local registries. It writes `coverage/lcov.info` and fails below 90 % line coverage. With existing inputs use `pnpm test:coverage /path/to/built-S0 /path/to/forgemap-0.14.0.tgz`.

### Trying the CLI locally

```bash
cargo build --locked
export PATH="$PWD/target/debug:$PATH"
eval "$(forgemap shell-init)"   # fish: forgemap shell-init fish | source
```

## Branching & PRs

1. Branch off `dev` and open the PR against `dev`. Never push to `main`.
2. Conventional Commits, enforced by commitlint. Mark a breaking change with `!` or a `BREAKING CHANGE:` footer.
3. One concern per PR.
4. Code changes need tests — a regression test for a fix, the happy path plus an edge case for a feature.
5. Changing a default? Update the README and the command's help text.

Husky lints and formats staged files on commit; if a hook fails, fix it and commit again — **no `--no-verify`** unless explicitly asked.

## AI agents

Agent guidance lives in [`AGENTS.md`](AGENTS.md). Claude Code (v2.1.277+) loads it only while no `CLAUDE.md` or `CLAUDE.local.md` sits in or above the working directory — don't add a `CLAUDE.md`.

## License

By contributing, you agree that your contributions will be licensed under the [MIT License](LICENSE).
