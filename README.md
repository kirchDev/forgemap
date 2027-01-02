<div align="center">

<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/_assets/brand/wordmark-dark.svg">
    <img src="docs/_assets/brand/wordmark.svg" alt="forgemap" height="48">
  </picture>
</h1>

**One consistent local layout for every repo you clone — across every forge**

[![npm Version](https://img.shields.io/npm/v/forgemap.svg?style=flat-square&color=c2410c)](https://www.npmjs.com/package/forgemap)
[![Downloads](https://img.shields.io/npm/dm/forgemap.svg?style=flat-square&color=c2410c)](https://www.npmjs.com/package/forgemap)
[![Tests on dev](https://img.shields.io/github/actions/workflow/status/kirchDev/forgemap/ci.yml?branch=dev&style=flat-square&label=tests)](https://github.com/kirchDev/forgemap/actions/workflows/ci.yml?query=branch%3Adev)
[![License: MIT](https://img.shields.io/npm/l/forgemap.svg?style=flat-square&color=10b981)](LICENSE)

**[📚 Documentation](https://forgemap.dev)**

![forgemap demo](.github/assets/demo.gif)

</div>

---

```bash
$ forgemap clone kirchDev/laravel-pbac
✔ Cloned kirchDev/laravel-pbac → ~/projects/comGithub/kirchDev/laravel-pbac
```

That's it. Every repo lands at a predictable `<root>/<forge.dir>/<namespace…>/<repo>` path, on GitHub, GitLab, Gitea, Azure DevOps or any Git server, and `forgemap cd <slug>` jumps into any of them from anywhere.

## 📦 Install & run

```bash
brew install kirchdev/tap/forgemap   # macOS and Linux
npm install -g forgemap              # macOS, Linux and Windows x64
cargo binstall --only-signed --strategies crate-meta-data forgemap
```

Git is required on PATH, plus `gh`, `glab` or `gt` for GitHub, GitLab and Gitea forges. The signed standalone installer, Windows and the move from npm are in [Install forgemap](https://forgemap.dev/getting-started/installation).

```bash
cd ~/projects                   # the directory that should hold all your repos
forgemap config init            # write a starter forgemap.config.yaml
forgemap shell-init --install   # cd wrapper + completion → your rc file
forgemap clone kirchDev/laravel-pbac
forgemap cd laravel
```

With `t3` on PATH and [T3 Code](https://forgemap.dev/integrations/t3-code) running locally, forgemap can automatically add checkouts as projects. An unfiltered `forgemap sync` can register every main checkout, even with `--changed`. `delete` and `cleanup` can also remove projects that appear empty. The checks can miss changes or ongoing use. To keep projects and disable registration, set `integrations.t3code` to `false` in your config.

Configuration, forges, every command and the integrations for shells, coding agents and MCP are in the **[documentation](https://forgemap.dev)**.

## 🤝 Contributing

After [setting up the project](CONTRIBUTING.md#development-setup), run `pnpm check:meta` to check formatting, documentation tables and the CI test harness. The [contributing guide](CONTRIBUTING.md) lists the full checks for the CLI, and [Development](docs/6.contributing/1.development.md) explains what CI runs.

## 🎨 Assets & Branding

The [`/f/orgemap` wordmark](docs/_assets/brand/wordmark.svg) is set in Geist Bold. See the [Branding page](https://forgemap.dev/contributing/branding) for the assets, colors, and rebuild command.

## 🛣️ Versioning

[Semantic Versioning](https://semver.org/) via [bumpthis](https://github.com/kirchDev/bumpthis) — see [CHANGELOG.md](CHANGELOG.md).

## 📄 License

[MIT](LICENSE) © [Titus Kirch](https://github.com/TitusKirch/) / [IT-Dienstleistungen Titus Kirch](https://kirch.dev)

<!-- Measure the README checks without changing the product. -->
