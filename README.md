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

![forgemap demo](.github/assets/demo.gif)

</div>

---

```bash
$ forgemap clone kirchDev/laravel-pbac
✔ Cloned kirchDev/laravel-pbac → ~/projects/comGithub/kirchDev/laravel-pbac
```

That's it. Every repo lands at a predictable `<root>/<forge.dir>/<namespace…>/<repo>` path — one namespace level on GitHub, as many as you like on GitLab — and `forgemap cd <slug>` jumps into any of them from anywhere: exact slug, fuzzy match, or interactive picker.

## ✨ Features

- **🗂️ Predictable layout** — every clone goes to `<root>/<forge.dir>/<namespace…>/<repo>`, configured once. GitLab and Git forges support nested namespaces within the scan depth limit.
- **🚪 Flexible slug syntax** — `owner/repo`, `forge:group/sub/repo`, full HTTPS URLs (a pasted GitLab `…/repo/-/merge_requests/1` still resolves to the repo), or SSH (`git@…:…`, `ssh://…`).
- **🔍 List & fuzzy search** — `forgemap list` shows every local repo, `forgemap list <term>` filters by owner or repo name; `cd`, `path` and `open` take the same fuzzy terms.
- **🤖 Forge-aware** — `type: 'github'` shells out to `gh`, `type: 'gitlab'` to `glab` (subgroups included), `type: 'gitea'` to Gitea's `gt`; `type: 'git'` and `type: 'azure-devops'` use plain `git clone` with no extra dependencies.
- **🔁 Mass sync + status** — `forgemap sync` fetches every clone in parallel, `forgemap status` shows branch / dirty / ahead / behind per repo — narrow either to given owners or forges with a repeatable `--filter`.
- **📥 Import existing trees** — `forgemap import <path>` adopts a folder already laid out as `<server>/<owner>/<repo>`, reconciles each repo against its git remote (spotting moved or deleted remotes), and derives a config.
- **🧹 Safe cleanup** — `forgemap cleanup` deletes long-idle clones, `forgemap delete <slug>` drops a single one — both only when it is clean, fully pushed, free of stashed work, and still on its remote, so nothing unbacked-up is ever lost.
- **🛡️ Preflight validate** — `forgemap validate` checks the config schema and required CLIs before you discover a problem mid-clone.
- **🧰 YAML and JSON config** — editor support through JSON Schema, parent walk-up discovery, and a global fallback.
- **🚀 Shell-friendly** — `forgemap shell-init --install` wires up real `forgemap cd <slug>` **and** tab-completion in one step.

## 📦 Install & run

On macOS and Linux, install with Homebrew.

```bash
brew install kirchdev/tap/forgemap
```

On Windows x64, use npm or Cargo, as shown below. WSL is not needed. See [forgemap on Windows](docs/1.getting-started/2.use-forgemap-on-windows.md).

On macOS and Linux you can also install a signed standalone binary with curl and minisign, or use Cargo or npm. The [distribution guide](docs/distribution.md#installation) documents supported platforms and release verification.

With curl and minisign on PATH, set `commit` to the trusted full release commit SHA and `version` to the matching numeric version.

```sh
(
  set -eu
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  curl -q --proto '=https' --proto-redir '=https' -fsSL \
    "https://raw.githubusercontent.com/kirchDev/forgemap/${commit:?}/install.sh" -o "$tmp/install.sh"
  sh "$tmp/install.sh" --version "${version:?}"
)
```

Cargo and npm installations use the same command name.

```bash
cargo binstall --only-signed --strategies crate-meta-data forgemap
# Or build from the published source crate
cargo install --locked forgemap
# Or use the npm launcher with the matching native platform package
npm install -g forgemap
```

Already installed through npm or pnpm? See [moving from npm or pnpm](docs/distribution.md#moving-from-npm-or-pnpm) to run forgemap without Node.js.

Git is required on PATH. GitHub and GitLab adapters also require `gh` and `glab` respectively, and the Gitea adapter version 2 of [`gt`](https://gitea.com/gitea/cli). Run `forgemap validate` to check your configuration.

```bash
cd ~/projects                            # the directory that should hold all your repos
forgemap config init                     # write a starter forgemap.config.yaml
forgemap shell-init --install            # cd wrapper + completion → your rc file (idempotent)
source ~/.zshrc                          # re-source once, then it's automatic

forgemap clone kirchDev/laravel-pbac     # any slug form works: owner/repo, forge:owner/repo, URL, SSH
forgemap cd laravel                      # fuzzy match → jump in; bare `forgemap cd` opens a picker
```

Already installed? `forgemap self-update` checks for a new version, tells you which package manager owns the install, and asks before running its update command.

`forgemap cd` resolves the slug, walks/picks across your cloned repos, and actually changes directory because the shell wrapper from `shell-init` intercepts it before the binary runs. The wrapper also changes directory for `forgemap wt [branch]`. Use `forgemap cd owner/repo@branch` to jump directly to a linked checkout. Hacking on forgemap itself? See [CONTRIBUTING.md → Trying the CLI locally](CONTRIBUTING.md#trying-the-cli-locally).

With the shell wrapper, cloning one slug changes into its checkout, including an existing clone whose origin matches. The binary prints the checkout path on stdout. Batch clones leave the shell in its starting directory.

<details>
<summary><strong>All commands</strong> — create, fork, clone, cd, path, list, pick, open, sync/status, exec, grep, stats, import, backup/restore, cleanup, delete, move, validate, shell-init, config, forge, info, mcp, self-update</summary>

### Create a repository

```sh
forgemap create github:team/tool --readme
forgemap create lab:team/sub/tool --template builtin:rails --internal
```

Create defaults to private and clones into the configured layout. See the [collection guide](docs/2.guides/2.manage-a-repository-collection.md#create-a-repository) for templates and remote-only creation.

### Fork a repository

```sh
forgemap fork github:team/tool           # clones your fork, adds the original as `upstream`
```

An existing fork is reused. See the [collection guide](docs/2.guides/2.manage-a-repository-collection.md#fork-a-repository).

### Clone & jump

```bash
forgemap clone                          # pick accessible, uncloned repos
forgemap clone --forge github --owned --all --yes
forgemap clone --namespace my-org --namespace my-user   # pick from several owners at once
forgemap clone kirchDev/laravel-pbac     # default forge
forgemap clone github:kirchDev/forgemap
forgemap clone https://github.com/foo/bar
forgemap clone https://github.com/foo/bar --ssh   # SSH remote, whatever form the input takes
forgemap clone owner/a https://github.com/owner/b git@gitlab.com:group/c.git   # several at once, 4 in parallel
forgemap clone owner/a owner/b --sequential   # one at a time, prompts allowed
forgemap clone owner/a --branch next   # check out another branch, one repo only
forgemap clone owner/a --submodules     # also fetch submodules, recursively
forgemap clone owner/a --shallow        # only the latest commit, to read the current files
forgemap clone owner/a --partial        # full history, file contents on demand, to work in a large repo
forgemap clone owner/a --no-hooks       # skip the hooks of your user-level config

forgemap cd kirchDev/laravel-pbac        # exact slug → direct cd
forgemap cd laravel                      # fuzzy single match → direct cd
forgemap cd kirch                        # multiple matches → interactive picker
forgemap cd                              # no arg → picker over every clone
```

When nothing matches, the error names every searched root and the config file. Without a config, forgemap searches only the current directory, and the error gives the path of the global config file in which to set `root`.

### Print a path — `path`

```bash
forgemap path kirchDev/laravel-pbac      # → ~/projects/comGithub/kirchDev/laravel-pbac
forgemap path laravel                    # fuzzy single match → same path
cd "$(forgemap path laravel)"            # the manual form of `forgemap cd`
code "$(forgemap path forgemap)"         # feed any tool that takes a directory
```

Prints where a repo lives — or *would* live, if it isn't cloned yet, which makes it useful for scripting a clone target. An exact `owner/repo` never touches the disk, so a strict slug always wins over a fuzzy match; ambiguous fuzzy terms error with the candidate list rather than guessing.

`cd`, `path`, `open`, `pick` and `profile show` prefer an exact repository name: `forgemap cd skills` goes to the only repo called `skills`, whatever else matches fuzzily. If several repos have that name, only those are offered. Upper and lower case are ignored on GitHub, GitLab and Gitea, but not on plain Git forges.

### List, search and pick on demand

```bash
forgemap list                       # every repo as a pretty tree
forgemap list forgemap              # pretty tree (one line per match)
forgemap list forgemap | fzf        # pipe-friendly path output
forgemap ls                         # `ls` is an alias for `list`
forgemap list --worktrees           # with every linked worktree below its project
forgemap pick                       # interactive picker
forgemap pick kirch                 # picker pre-filtered by fuzzy query
```

`list` and `status` show a project once, and the tree says how many linked worktrees it has, for example `+3 worktrees`. A query shows a worktree only if its project does not match, or if you type the exact folder name: `list duxt` prints the project, `list duxt-docs` the worktree. A worktree is also listed if its main checkout is outside the layout or Git cannot use it. `cd`, `path`, `open` and `pick` still find a worktree in the layout by its folder name. See the [collection guide](docs/2.guides/2.manage-a-repository-collection.md#use-linked-worktrees).

### Coding agents

Put `forgemap` on PATH and install the agent skill with the [skills.sh CLI](https://skills.sh/):

```bash
pnpm dlx skills add kirchDev/forgemap
```

The skill resolves local checkouts, lists remote clone candidates and reads status. Each clone or worktree addition requires explicit consent for that operation. [Agent skill](skills/forgemap/SKILL.md) · [Design decision](docs/99.adr/5.agent-integration.md)

Every command accepts `--format json` and `--format yaml`. For example, `forgemap list --worktrees --format json` reports registered checkouts, and `forgemap clone --list --forge github --format yaml` lists uncloned repositories. Existing scripts can keep using `forgemap path --cloned <slug>` for plain path output. Use stderr for diagnostics and check the exit code even when stdout contains a structured report.

### Programs without a shell — `mcp`

`forgemap mcp` serves a fixed set of these commands over the Model Context Protocol, for programs such as Claude Desktop. The program starts it itself:

```json
{ "mcpServers": { "forgemap": { "command": "/path/to/forgemap", "args": ["mcp", "--config", "/path/to/forgemap.config.yaml"] } } }
```

It can list, search, clone, create, fork, fetch and tag repositories and add worktrees. It cannot delete or move anything or run other programs, and no hooks run. Agents with a shell should use the skill above. [Setup and limits](docs/2.guides/3.connect-a-program-without-a-shell.md)

### Open a repository folder, web page or editor

```bash
forgemap open kirchDev/laravel-pbac      # exact slug
forgemap open laravel                    # fuzzy single match → same folder
forgemap open                            # current checkout, including a linked worktree
forgemap open --editor laravel           # open the checkout in $VISUAL or $EDITOR
forgemap open --web                      # open the current repository’s forge page
forgemap open --print gitlab:org/app      # print the URL, even before cloning
```

- **WSL** → launches `explorer.exe` against `\\wsl$\<distro>\…`, Explorer opens the folder
- **Windows** → `explorer.exe <path>`, and the default browser for `--web`
- **macOS** → `open <path>` (Finder)
- **Linux** → `xdg-open <path>`
- **`--editor`** → runs `$VISUAL`, then `$EDITOR`, with the checkout path and waits for it

### Mass operations across every clone

```bash
forgemap sync                        # git fetch --all --prune, 4 in parallel
forgemap sync --no-prune             # keep remote-tracking branches that the remote deleted
forgemap sync --skip-mirrors         # skip repositories where a fetch can change local branches
forgemap sync --dry-run              # list the repositories that would be fetched
forgemap sync --pull --dry-run       # preview pulls and dirty skips locally
forgemap sync --pull                 # git pull --ff-only (skips dirty trees)
forgemap sync --forge work --query api  # restrict scope

forgemap status                      # tree: branch / dirty / ahead↑ / behind↓ / last commit
forgemap status --worktrees          # with the status of every linked worktree
forgemap status --strict             # exit 1 if any selected checkout is dirty
forgemap status --strict --worktrees # check the linked worktrees as well
forgemap status --format json        # structured for jq + scripts

# --filter keeps only matching owners/forges. Repeatable, OR-combined.
forgemap status --format json --filter kirchDev --filter TitusKirch

forgemap status --no-cache           # rescan the disk instead of using the cached tree

forgemap exec -- git log -1 --oneline   # run a program in every repo, one after the other
forgemap exec --filter kirchDev --concurrency 4 -- pnpm test   # exit 1 if any repo fails

forgemap grep 'old-api.example.com'  # find text in the tracked files of every repo
forgemap grep --regex --ignore-case 'todo|fixme' --filter kirchDev
```

`--filter` works on `status`, `sync`, `exec`, `grep`, `stats` and `list`. It matches an **owner** or a **forge name** exactly (case-insensitive) — unlike `--query`, which is fuzzy.

`status`, `sync`, `exec`, `grep` and `cleanup` read a cached repo tree so repeated runs stay fast. Pass `--no-cache` to skip it and walk the disk again — the cache refreshes on its own, so you only need this right after cloning or moving repos by hand.

All tree output (`status`, `stats`, `list`, `import`) groups as `forge → owner → repo`. On a terminal it is colored. `--color auto|always|never` works on every command and wins over `NO_COLOR`, `CLICOLOR_FORCE` and `TERM=dumb`. Network operations (`sync`, `import`, `cleanup`) run with a hard timeout and non-interactive SSH, so an unreachable host can never wedge a run.

### Tag and freeze repos

```bash
forgemap tag add work kirchDev/forgemap   # without a slug: the current repo
forgemap tag remove work kirchDev/forgemap
forgemap tag show kirchDev/forgemap       # tags and frozen state
forgemap status --tag work --tag oss      # repos with any of these tags

forgemap freeze kirchDev/forgemap         # leave this repo as it is
forgemap unfreeze kirchDev/forgemap
```

`--tag` works on `list`, `status`, `sync`, `exec`, `grep`, `stats` and `cleanup`. Tags are exact and case-sensitive. `sync --pull`, `cleanup`, `move --all` and `validate --fix` skip a frozen repo and say so. Both are stored in the local Git config of the clone, so they are not shared between machines. See the [collection guide](docs/2.guides/2.manage-a-repository-collection.md#tag-and-freeze-repositories).

### See what uses the disk — `stats`

```bash
forgemap stats                       # repos and disk usage per forge and owner, largest first
forgemap stats --filter kirchDev     # one owner; --forge and --query work too
forgemap stats --format json         # sizes as whole bytes
```

The size is the disk space used below the main checkout, with `.git`, ignored files and worktrees inside it. If a folder cannot be read, its size is unknown, the totals are marked incomplete and the command exits 1. See the [collection guide](docs/2.guides/2.manage-a-repository-collection.md#see-what-uses-the-disk).

### Back up and restore the list — `backup`, `restore`

```bash
forgemap backup ~/dotfiles/repos.json    # record host, namespace and name of every clone
forgemap restore ~/dotfiles/repos.json   # clone what is missing, after one confirmation
forgemap restore repos.json --yes        # unattended
```

The file holds no URLs, credentials or local paths, so it works on a machine with another root. See the [collection guide](docs/2.guides/2.manage-a-repository-collection.md#move-the-collection-to-another-machine).

### Adopt an existing layout — `import`

Already have a folder full of repos laid out as `<server>/<owner>/<repo>`? Adopt it without re-cloning:

```bash
forgemap import ~/projects                  # reconcile + derive/write forgemap.config.yaml
forgemap import ~/projects --no-remote-check # offline: folder-vs-origin only (instant)
forgemap import ~/projects --fix             # move folders / fix origin URLs to match the remote
forgemap import ~/projects --no-write-config # only report, don't touch the config
forgemap import ~/projects --format json
```

`import` compares the folder to its origin, checks remote identity with the configured adapter and derives one forge per server directory. By default it writes or augments the config. Use `--no-write-config` for a report and `--fix` to apply folder moves and origin repairs.

### Reclaim disk — `cleanup`

```bash
forgemap cleanup                     # list deletable clones, then type "yes" to confirm
forgemap cleanup --dry-run           # show candidates + why every other idle repo is kept
forgemap cleanup --days 540          # idle threshold in days (default 365)
forgemap cleanup --include-dirty --include-unpushed --include-stashed   # also delete repos with local-only work (lost!)
```

A repo is only deleted when it is idle for `--days`+ days (by last **local** commit), has a clean working tree, has nothing unpushed, has no stashed work, **and** its remote still exists — so everything removed is provably backed up. Repos without a remote (or with a gone/unreachable one) are never touched; empty owner directories left behind are pruned automatically. Both deletion commands inspect linked worktrees for uncommitted changes and detached HEADs for unpushed commits. External worktrees require `--include-worktrees`, which removes them through Git. Dirty or unpushed work still requires its own override. An unreadable worktree blocks deletion. So does submodule data or another checkout or bare repository inside the repo, which no flag overrides. Deletion needs an explicit typed `yes` (or `--yes`).

### Drop one repo — `delete`

```bash
forgemap delete kirchDev/laravel-pbac    # gates, then type "yes" to confirm
forgemap delete github:foo/bar           # forge-qualified slug or full URL
forgemap delete foo/bar --dry-run        # report the gates; never prompt or delete
forgemap delete foo/bar --yes            # non-interactive (scripts)
forgemap delete foo/bar --include-dirty --include-unpushed --include-stashed   # delete local-only work too (lost!)
```

The targeted counterpart to `cleanup`: same safety gates, no staleness requirement — for the repo you are done with *today*. It runs the identical checks (clean tree, nothing unpushed, no stashed work, remote still exists) and prints the local-only work at stake, naming the branches that carry unpushed commits and the stash count rather than just saying "unpushed". A gone or unreachable remote is a **hard stop that no flag overrides** — that local copy may be the only one left. After deleting, the repo is evicted from the scan cache and emptied owner directories are pruned.

### Follow a renamed repo — `move`

```bash
forgemap move                         # the repo you are in → where its origin points
forgemap move TitusKirch/mc-network   # a named repo (slug or fuzzy query)
forgemap move ../existing-clone       # adopt a checkout into the configured layout
forgemap move --all --dry-run         # every repo whose folder disagrees with its origin
forgemap move --all --yes             # …and move them, without the prompt
forgemap move foo/bar --agents        # carry Claude Code and Codex sessions along
forgemap move foo/bar --no-remote-check   # follow the local origin only, ask no forge
```

For a repo that changed name or owner. If you already repointed `origin` by hand, `move` puts the folder where that origin says. If you didn't, it asks the forge (`gh` / `glab` / `gt`) whether the remote moved, then repoints `origin` and moves the folder in one go. An ssh remote stays ssh. Linked worktrees are repaired with `git worktree repair`, the scan cache follows along, and emptied owner directories are pruned. A target that already exists is never overwritten.

Coding agents key their sessions by absolute path, so after a move `/resume` loses them. `--agents` carries that state along:

- **Claude Code:** renames the session folders under `~/.claude/projects/` (worktrees below the repo included, sibling repos sharing a name prefix excluded) and moves the project entry in `~/.claude.json`. `CLAUDE_CONFIG_DIR` is honoured.
- **Codex:** rewrites the `cwd` that `codex resume` filters by in the session transcripts and the `state_*.sqlite` thread index, and moves the trust entry in `config.toml`. `CODEX_HOME` is honoured.

The message history inside transcripts is left as written. These are the tools' own undocumented formats, so close running sessions in that repo first and check with `--dry-run`.

### Preflight your config

```bash
forgemap validate                    # pretty checklist with ✓ / ! / ✗ per check
forgemap validate --json | jq        # machine-readable for pre-commit hooks
forgemap validate --fix              # confirm local origin-to-layout moves
forgemap validate --fix --agents --yes  # carry sessions and skip the prompt
```

Validates the schema, required CLI tools (`git` always, `gh` when a `type: 'github'` forge is configured, `glab` when a `type: 'gitlab'` one is, `gt` when a `type: 'gitea'` one is), each CLI's auth status, that every configured root exists, and that no directory under a forge dir is sitting there without a git repo in it.

### Shell integration & completion

```bash
forgemap shell-init --install        # cd wrapper + completion → your rc file (idempotent)
forgemap completion --install        # completion only, if you don't want the cd wrapper
forgemap shell-init                  # print the wrapper (manual: eval "$(…)")
forgemap shell-init fish | source    # fish: source the wrapper directly
forgemap completion bash             # print completion for bash, zsh, fish or PowerShell
forgemap shell-init powershell --install --name fm  # install the fm wrapper into $PROFILE
```

`--install` appends a marker-guarded block to the right rc file (`~/.zshrc`, `~/.bashrc`, or `~/.config/fish/config.fish`) — re-source it once and you're done. PowerShell installs into its current-user console profile. Completion follows the CLI command tree, including nested commands and flags, and suggests forge keys, local repository slugs, namespaces, supported option values and paths. A wrapper created with `--name` gets the same completion.

### Inspect and edit the config

```bash
forgemap config init                 # write a starter forgemap.config.yaml
forgemap config show                 # print the resolved config + which file it came from
forgemap forge add work --type gitlab --host gitlab.acme.com --dir comGitlabAcme
forgemap forge edit work --host gitlab.example.com   # change one field
forgemap forge remove work           # drop a forge from the config
forgemap info                        # version, binary path and resolved config (--json)
```

`forge add` prompts for anything you don't pass. With more than one config file on the walk-up path, `forge` asks which one to change (or take `--config <path>`).

### Update forgemap itself — `self-update`

```bash
forgemap self-update                 # version check, then confirm an install method
forgemap self-update --check         # only report (exit 1 when outdated) — for a cron or a status line
forgemap self-update --print         # print just the command for this install; makes no network call
forgemap self-update --json          # machine-readable: current, latest, install kind, command, blockers
forgemap self-update --yes           # non-interactive (scripts)
```

Standalone installations verify the release signatures and replace the executable atomically. A Cargo install uses Cargo. A Homebrew install uses `brew`, and its files are never replaced directly. An npm-family install can keep its package manager or switch interactively to a verified standalone binary. `--yes` keeps the current install method. Development builds, project-local packages, ephemeral caches, unknown layouts and unwritable installations report a blocker.

The npm family (including Volta) checks the npm registry. Standalone and Cargo installs check GitHub Releases. Homebrew installs check the formula in the [tap](https://github.com/kirchDev/homebrew-tap). See [updating a native installation](docs/distribution.md#updating-a-native-installation) for version selection and switching channels.

Interactive commands can show a cached update notice on stderr once per day. A detached process refreshes the cache under `$XDG_CACHE_HOME/forgemap` (default `~/.cache/forgemap`). Set `FORGEMAP_NO_UPDATE_CHECK=1` or `NO_UPDATE_NOTIFIER=1` to disable both the notice and background refresh.

</details>

## ⚙️ Configuration

`forgemap config init` writes `forgemap.config.yaml`. Add entries under `forges` for additional servers.

```yaml
# yaml-language-server: $schema=https://github.com/kirchDev/forgemap/releases/latest/download/forgemap.schema.json
root: .
defaultForge: github
forges:
  github:
    type: github
    host: github.com
    dir: comGithub
  work:
    type: gitlab
    host: gitlab.acme.com
    dir: comGitlabAcme
  other:
    type: git
    host: git.example.com
    dir: comGitExample
    protocol: ssh
```

Discovery accepts `.yaml`, `.yml`, and `.json`. Keep one config file per directory. For an existing TS or JS config, migrate it with the published S0 CLI before upgrading. Run `npx --yes --package=forgemap@0.14.0 -- forgemap config migrate` on your trusted config. S0 preserves a sibling backup. The Rust CLI accepts declarative data and the npm package supplies a launcher. The former `.` and `./config` JavaScript exports have been removed.

The config is discovered by walking **up** from your current directory (so `forgemap cd` works from inside any clone, not just the root), then falling back to a global `$XDG_CONFIG_HOME/forgemap/forgemap.config.*` (i.e. `~/.config/forgemap/`, on Windows `%USERPROFILE%\.config\forgemap\`) so commands work from anywhere. Override with `--config <path>` or the `FORGEMAP_CONFIG` env var.

> [!TIP]
> Already have a directory full of repos? Skip writing this by hand — `forgemap import <path>` derives `root` + `forges` from the existing layout.

<details>
<summary><strong>All configuration options</strong></summary>

| Key                  | What it controls                                                                                          |
| :------------------- | :-------------------------------------------------------------------------------------------------------- |
| `root`               | Base directory for all clones of forges without a `root` of their own. Relative paths resolve against the config file's directory. |
| `defaultForge`       | Forge alias used when a slug is just `owner/repo` (no host or forge prefix).                              |
| `protocol`           | Optional. `'ssh'` or `'https'` — the clone protocol for every forge without a `protocol` of its own. Unset, `git` and `azure-devops` forges clone over SSH and `github` / `gitlab` / `gitea` leave it to `gh` / `glab` / `gt`. |
| `forges.<name>.type` | `'github'` (shells out to `gh`), `'gitlab'` (shells out to `glab`, namespaces may nest), `'gitea'` (shells out to `gt`, Gitea 28 or newer), `'git'` (plain `git clone`) or `'azure-devops'` (plain `git clone`, layout `organization/project/repository`). `codeberg` is reserved: use `'git'` for Codeberg, Forgejo and older Gitea servers. |
| `forges.<name>.host` | Hostname, optionally with the web/HTTPS port (`git.example.test:8443`), used to map full URLs and build the clone URL. The port goes into HTTPS URLs and `GITLAB_HOST`, never into an SSH target. Set a non-standard SSH port in Git, which also makes existing checkouts work: `git config --global --add url."ssh://git@git.example.test:2222/".insteadOf "git@git.example.test:"`. New Gitea clones use the port that the server announces. |
| `forges.<name>.root` | Optional. Base directory for this forge, for example on a second disk. Overrides the top-level `root`. See [several roots](docs/2.guides/1.configure-a-forge.md#keep-a-forge-in-another-root). |
| `forges.<name>.dir`  | Subdirectory under the root where this forge's clones live. The directories of two forges should not be the same or nested. This is an error as soon as a forge sets its own `root`, and a warning of `validate` otherwise. |
| `forges.<name>.protocol` | Optional. `'ssh'` or `'https'` for this forge (`git`, `azure-devops`, `github`, `gitlab`, `gitea`), overriding the top-level `protocol`. Whatever form the slug takes — `owner/repo`, HTTPS or SSH URL — the clone uses it. Override per call with `--ssh` / `--https`; precedence is flag → forge → top-level. |
| `hooks`              | Optional. Programs to run in new checkouts, by host and namespace. Only read from your user-level config. See [the guide](docs/2.guides/1.configure-a-forge.md#run-hooks-after-cloning). |

</details>

<details>
<summary><strong>Repo layout &amp; slug syntax</strong></summary>

```
<root>/
└── <forge.dir>/
    └── <namespace…>/   # one level on GitHub and Gitea, two on Azure DevOps, nested GitLab subgroups
        └── <repo>/
```

Example with the default config rooted at `~/projects`:

```
~/projects/
├── forgemap.config.yaml
└── comGithub/
    ├── kirchDev/
    │   └── laravel-pbac/
    └── TitusKirch/
        └── forgemap/
```

| Form                                | Resolves to                                            |
| :---------------------------------- | :----------------------------------------------------- |
| `kirchDev/laravel-pbac`             | Default forge, `kirchDev/laravel-pbac`.                |
| `work:team/api`                     | Named forge `work`, `team/api`.                        |
| `https://github.com/foo/bar`        | Host matched against `forges[].host`.                  |
| `https://github.com/foo/bar.git`    | Same, `.git` suffix stripped.                          |
| `git@github.com:foo/bar.git`        | SSH form, hostname matched against `forges[].host`.    |
| `ssh://git@github.com:2222/foo/bar` | SSH URI; the SSH port is ignored and the hostname alone matches `forges[].host`. |

</details>

## 🤝 Contributing

PRs welcome. Conventional Commits required (enforced via commitlint); Husky runs lint-staged on every commit. Run `pnpm check:fix` before pushing — CI will catch what husky missed.

<details>
<summary><strong>Dev scripts</strong></summary>

```bash
pnpm install
pnpm check && pnpm typecheck && pnpm test && pnpm build   # the full CI gate
```

Every script is in [`package.json`](package.json); setup and local builds in [CONTRIBUTING.md](CONTRIBUTING.md). `pnpm bench` runs Criterion on a cold scan, warm cache hit and expired-cache rebuild — tune its layout via env vars (`FORGEMAP_BENCH_FORGES`, `FORGEMAP_BENCH_OWNERS`, `FORGEMAP_BENCH_REPOS`, `FORGEMAP_BENCH_RUNS`, with a minimum of 10 statistical samples).

</details>

## 🛣️ Versioning

[Semantic Versioning](https://semver.org/) via [release-please](https://github.com/googleapis/release-please) — see [CHANGELOG.md](CHANGELOG.md).

## 📄 License

[MIT](LICENSE) © [Titus Kirch](https://github.com/TitusKirch/) / [IT-Dienstleistungen Titus Kirch](https://kirch.dev)
