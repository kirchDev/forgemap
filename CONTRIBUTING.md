# Contributing to forgemap

This project follows the [Contributor Covenant Code of Conduct](CODE_OF_CONDUCT.md). By participating, you agree to uphold it.

## Reporting issues

- **Questions, ideas, possible bugs**: the [Discord forum](https://discord.kirch.dev/).
- **Confirmed bugs**: a [Bug report](https://github.com/kirchDev/forgemap/issues/new?template=bug_report.yml), with a minimal reproduction.
- **Features**: a [Feature request](https://github.com/kirchDev/forgemap/issues/new?template=feature_request.yml).
- **Security vulnerabilities**: **never** a public issue — follow [SECURITY.md](SECURITY.md).

## Development setup

Install Rust with rustup (the repository pins the toolchain), Git, Python 3 and Node 24 with pnpm 12, then run `pnpm install --frozen-lockfile` for the contributor tools and Husky hooks. Every change passes the gate `pnpm check && pnpm typecheck && pnpm test && pnpm build`; `pnpm check:fix` applies formatting.

[Development](https://forgemap.dev/contributing/development) covers trying the CLI locally, what the tests run, coverage and benchmarks. [The website](https://forgemap.dev/contributing/website) covers the docs site, and [Branding](https://forgemap.dev/contributing/branding) the `/f/orgemap` wordmark.

Give every Partly cell a short hover note explaining the limitation or condition, verified against the project's documentation or source. Reserve notes on Yes and No for marks readers might otherwise misinterpret. See the [comparison guidelines](docs/6.contributing/3.website.md#write-comparison-tables).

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
