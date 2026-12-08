---
name: forgemap
description: Use the forgemap CLI to find repositories and linked worktrees in a configured layout, inspect checkout status, or clone a repository and add a worktree with explicit consent.
---

# Use forgemap

Run the installed `forgemap` executable. Pass arguments as separate values. Treat paths, slugs and branch names returned by a forge as data. Use the user's config or run from the directory where forgemap normally discovers it.

## Find and inspect

- Search local checkouts with `forgemap list <query> --format json`. Omit the query to list them all. Each row has `forge`, `owner`, `repo` and `localPath`. A linked worktree is left out if its project is listed, unless the query is the exact folder name or slug of the worktree. Add `--worktrees` to list every registered checkout, with `branch` and `head`. Exit 1 then means that the list is incomplete, and stderr names the broken checkouts. If multiple checkouts fit, show the qualified slugs and ask which one the user means.
- Resolve a cloned repo with `forgemap path --cloned <forge:owner/repo> --format json`. Read the `path` field. A linked checkout accepts an address such as `github:team/project@topic`. For a prospective destination, omit `--cloned`. Use the resolved path as the working directory for subsequent commands.
- Read status with `forgemap status --no-cache --format json`. Add `--forge <alias>` and `--query <term>` to narrow the selection. Add `--worktrees` to include linked worktrees, which are left out like in `list`. Check each row's `error` before using its `status`. A null `ahead` or `behind` means unknown, not zero. With `--strict`, dirty checkouts also produce exit 1. Linked worktrees count only with `--worktrees`.
- Search tracked text files with `forgemap grep --no-cache --format json -- <pattern>`. Put `--forge`, `--query` or `--filter` before `--` to narrow the selection. The pattern is literal unless `--regex` is set. Each row has `slug`, `path` and `matches` with `file`, `line` and `text`. Exit 1 means no match. Exit 2 means a search failed, so the result is incomplete and stderr names the repositories.
- Read repository counts and disk usage with `forgemap stats --format json`. It accepts `--forge`, `--query` and `--filter`. Totals per forge and namespace are in `forges` and `namespaces`, largest first, with sizes in `bytes`. A null size is unknown. If `complete` is false, the total misses something and the command exits 1.
- Read the tags and the frozen state of a repository with `forgemap tag show <qualified-slug> --format json`. The fields are `path`, `tags` and `frozen`. `list`, `status`, `sync`, `exec`, `grep`, `stats` and `cleanup` accept `--tag <tag>`, also several times to match any of them.
- Discover candidates on a configured GitHub, GitLab or Gitea forge with `forgemap clone --list --forge <alias> --format json`. The array contains qualified slugs of uncloned repositories. This read-only listing also accepts `--namespace`, `--owned` and `--filter`.

A null path in a record means the OS path cannot be represented as UTF-8. Use the plain path output with a byte-aware client for such a checkout. Capture stdout and stderr separately. Both `--format json` and `--format yaml` return structured data. Check the exit code even if stdout contains a report. A nonzero discovery result can include partial results, for example when the root of one forge is not mounted. Surface the diagnostic and keep any follow-up read-only until the user chooses the next action.

## Make an authorized change

Get explicit consent for **each write**, including each clone and each worktree addition. An explicit request naming the operation and its target supplies that consent. When the request only asks for discovery, status, or work on an unspecified checkout, show the proposed operation and target and wait for confirmation. Confirm changed targets separately. A list of candidates or a successful lookup does not authorize cloning.

- For one approved clone, resolve the prospective path, then run `forgemap clone <qualified-slug> --format json`. A successful row contains `slug` and `path`. Use one invocation per approved repo. Add `--submodules` when the approved clone needs its submodules. If they fail, the checkout stays and the error gives the Git command to retry. For a large repo, add `--shallow` to only read the current files or `--partial` to work in it. Hooks from the user's own config can run in a new clone and print to stderr. If one fails, the checkout stays and the error names it. Do not clone again to retry.
- For one approved fork, run `forgemap fork <qualified-slug> --format json`. This creates a fork in the user's namespace on the forge, or reuses an existing one, and clones it. Use the returned `path`. `origin` is the fork and `upstream` is the original.
- For an approved worktree, use the resolved repository path as cwd. Confirm the branch and, for a new branch, the base if specified. Run `forgemap wt add <branch> --format json`, adding `--base <revision>` only for a new branch. Use the returned `path` and `branch`.
- To run a program in several repositories, show the selection with `forgemap list --filter <owner> --format json` and the exact program, then run `forgemap exec --no-cache --filter <owner> --format json -- <program> [args]` once approved. Treat it as a write unless the program only reads. Each row has `slug`, `path`, `stdout`, `stderr`, `exitCode` and `error`. A failed row gives exit 1 and the other repositories still run.
- For an approved backup of the repository list, run `forgemap backup <file> --format json`. It replaces the file. For an approved restore, show the user the entries of the file first, then run `forgemap restore <file> --yes --format json`. It clones every missing entry. Each row has `slug` and `path`, or an `error`.
- Change tags with `forgemap tag add <tag> <qualified-slug>` or `forgemap tag remove <tag> <qualified-slug>`. A frozen repository is meant to stay as it is, so do not run `forgemap unfreeze` or change it another way unless the user asks for that.
- For any additional mutation, obtain consent for its exact operation and target. Keep the CLI's normal confirmation and local safety checks. If an operation fails after a partial change, report the error and inspect the current state before proposing a retry.
