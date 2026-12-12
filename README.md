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
[![Tests](https://img.shields.io/github/actions/workflow/status/kirchDev/forgemap/ci.yml?branch=main&style=flat-square&label=tests)](https://github.com/kirchDev/forgemap/actions/workflows/ci.yml)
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

Configuration, forges, every command and the integrations for shells, coding agents and MCP are in the **[documentation](https://forgemap.dev)**.

## 🎨 Assets & branding

The `/f/orgemap` wordmark sets the name in DejaVu Sans Mono Bold, with the two path separators in ember.

> [!NOTE]
> The wordmark is **AI-assisted placeholder artwork** — a stand-in to be replaced at some point, with no fixed timeline. No image generator was involved: it is typeset, not drawn.

The files, colors and font license are in [Branding](https://forgemap.dev/contributing/branding).

## 🤝 Contributing

PRs welcome — see [CONTRIBUTING.md](CONTRIBUTING.md).

## 🛣️ Versioning

[Semantic Versioning](https://semver.org/) via [release-please](https://github.com/googleapis/release-please) — see [CHANGELOG.md](CHANGELOG.md).

## 📄 License

[MIT](LICENSE) © [Titus Kirch](https://github.com/TitusKirch/) / [IT-Dienstleistungen Titus Kirch](https://kirch.dev)
