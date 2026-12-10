# Signed Rust distribution

## Installation

The last TypeScript release is v0.14.0. Before upgrading a TypeScript or JavaScript config, run `npx --yes --package=forgemap@0.14.0 -- forgemap config migrate`. The first Rust minor reads YAML or JSON. The npm launcher exposes neither the old package-root API nor the `forgemap/config` helper.

After the first native release, choose one of these channels.

- `brew install kirchdev/tap/forgemap` installs the release binary from [kirchDev/homebrew-tap](https://github.com/kirchDev/homebrew-tap) on macOS and Linux, x64 and arm64. The full name makes Homebrew trust this formula alone. Homebrew checks the archive against the SHA-256 in the formula. It does not check the minisign signature, so the release workflow verifies the signatures before it writes the checksums. Bash and fish completion come with the formula. Run `forgemap shell-init --install` for zsh completion and `forgemap cd`.
- `npm install -g forgemap` installs the JS launcher and the exact-version optional binary for your OS and CPU. Keep optional dependencies enabled. Linux and macOS support x64 and arm64, Windows supports x64. Linux binaries link statically against musl. No npm install script runs.
- `cargo binstall --only-signed --strategies crate-meta-data forgemap` uses the crate's release URL and embedded minisign public key. Add `--version '=X.Y.Z'` to select an exact version.
- `cargo install --locked forgemap` builds from the crate and its lockfile.
- For a standalone install on Linux or macOS, get the Git commit of the desired release from a trusted source, and install minisign and curl. Set `commit` to that full commit SHA and `version` to its numeric release version, then run the block below. Fetching the complete installer from the reviewed commit pins its embedded public key independently of mutable release assets. The installer verifies the signed checksums and archive before changing the destination. It defaults to `$HOME/.local/bin` and accepts `--dir /absolute/path`.

```sh
(
  set -eu
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  curl -q --proto '=https' --proto-redir '=https' -fsSL \
    "https://raw.githubusercontent.com/kirchDev/forgemap/${commit:?}/install.sh" \
    -o "$tmp/install.sh"
  sh "$tmp/install.sh" --version "${version:?}"
)
```

On Windows, use npm, `cargo binstall` or `cargo install`. `install.sh` does not run there. You can also unpack `forgemap-x86_64-pc-windows-msvc.tar.gz` from GitHub Releases yourself, after checking its signature with the key in `minisign.pub`. Put `forgemap.exe` in `%USERPROFILE%\.local\bin`, so that `self-update` recognises it as a standalone install, and add that folder to PATH.

GitHub Releases carries the five archives, the configuration schema, the installer, `SHA256SUMS`, and detached minisign signatures. Trusted comments bind each signature to its tag, filename and SHA-256. Before making a release public, the workflow also verifies each archive's GitHub build attestation against its name and digest, the tagged commit, `kirchDev/forgemap/.github/workflows/release.yml`, and a GitHub-hosted runner.

### Moving from npm or pnpm

You can leave the npm package behind and run forgemap without Node.js.

1. Migrate a TypeScript or JavaScript config first, as described under [Installation](#installation).
2. Install forgemap through Homebrew, Cargo or the standalone installer above.
3. Remove the old package with the manager that installed it, for example `pnpm remove -g forgemap` or `npm uninstall -g forgemap`. Otherwise the old version keeps running if its directory comes first on PATH.
4. Open a new shell and check the result with `forgemap --version`. If the command is not found, add the new install directory to PATH. The standalone installer uses `~/.local/bin`.

Your repositories and YAML or JSON config stay where they are. From v0.15.0 on, `forgemap self-update` also offers the move to the standalone binary.

A package manager can hold back a new release for a while, for example through pnpm's `minimumReleaseAge`, and install an older version instead. The `self-update` of v0.14.0 and earlier can then report the new version although the older one was installed. Check with `forgemap --version`. Standalone updates come straight from GitHub Releases and have no such delay.

### Updating a native installation

Run `forgemap self-update --check` to look up the version for this installation. Global npm, pnpm, yarn, bun and Volta use the npm registry. Standalone and Cargo installs use GitHub Releases. Homebrew installs use the formula in the tap, so a release is offered once `brew` can install it. `--json` reports the owner, blocker, command and version. `--check` and `--json` exit 1 when an update is available.

On a terminal the npm-family prompt offers a standalone install in `~/.local/bin`, an update with the current manager, and cancellation. The switch installs the exact registry version and verifies the signed manifest, archive and executable before removing the managed package. Put the destination on PATH first. With `--yes` the updater keeps the current install method. An unattended update requires `--yes`. A manager must install and report the requested version, including when a release-age policy applies.

`--print` is offline. With a cached target it prints the pinned manager command. With no cached target it prints `forgemap self-update --yes`, which resolves and pins the version when run. A Homebrew install always prints the `brew` command, which names no version. Use `--force` to allow a downgrade, except with Homebrew: `brew upgrade` cannot downgrade, so `self-update --force` stops with an error and exit code 1 when the tap holds an older version. A standalone update stages the checked binary beside its destination and renames it into place. A custom `install.sh --dir` includes a hidden hard link identifying the install to the updater.

A Homebrew install is recognised by its place in the Cellar, under any prefix. `self-update` proposes `brew update && brew upgrade kirchdev/tap/forgemap` and runs it after you confirm or with `--yes`. It first asks the `brew` on PATH whether it owns the running install. `self-update` never writes to the Cellar itself. forgemap v0.15.0 does not know Homebrew yet: its `self-update` changes nothing and reports that the install layout was not recognised. Run the `brew` command yourself to leave that version.

On Windows a running program cannot be replaced by its own package manager. For npm, pnpm, yarn, bun, Volta and Cargo installs, `self-update` prints the command to run and changes nothing. `--print` without a cached version prints `forgemap self-update --check`, which looks the version up. A standalone install is updated with the same signature checks as elsewhere. The running program is renamed to `forgemap.exe.old`, and the next update deletes that file. If an update is interrupted and only `forgemap.exe.old` is left, rename it to `forgemap.exe`.

### Differences from v0.14.0

- `forgemap help [command]` and `--help` both work. Runtime failures exit 1, argument errors exit 2, and successful commands exit 0.
- `ls` is the `list` alias. Use the documented kebab-case flags, such as `--dry-run` and `--no-remote-check`. The shell wrapper implements `cd`.
- The native CLI loads JSON and YAML. Editing a YAML config keeps its comments and quoting.
- The native scan cache has its own filename and version, so a TypeScript cache may coexist.
- A clean, pushed external worktree is described as an external worktree. A blocker appears once, and a prunable registration names `git worktree prune`. Deletion still requires the remote and local checks.

## Maintainer prerequisites

During the Rust port, `dev` keeps its release-owned npm version and manifest at `0.12.0`. The new crate and its lockfile start at `0.14.0`, the last TypeScript release. The root package keeps `"private": true` after `"type": "module"`, so the normal promotion merges cleanly and retains `main`'s `0.14.0` in both `package.json` and the release manifest. Release-please then advances them for the first native minor. Staging requires the tag and all three versions to agree before preparing any artifacts. The shim and its platform packages use that exact version.

1. Generate a dedicated unattended minisign keypair for **forgemap**. Store the complete private key file in the `KIRCHDEV_FORGEMAP_MINISIGN_KEY` item in the `kirchDev-ci` project in EU Bitwarden Secrets Manager. Restrict key access to the release workflow. The [release workflow][workflow] pins the public item ID used by preflight and the signing job. The public key belongs in `minisign.pub`, `install.sh` and Cargo's binstall metadata. Record its independently verified fingerprint. The placeholder and mismatched copies fail preflight.
2. Arrange protected `npm` and `crates-io` environments with infrastructure. Configure the npm trusted publisher for **each** of `forgemap`, `@kirchdev/forgemap-linux-x64`, `@kirchdev/forgemap-linux-arm64`, `@kirchdev/forgemap-darwin-x64`, `@kirchdev/forgemap-darwin-arm64`, and `@kirchdev/forgemap-win32-x64`. Bind each to GitHub owner `kirchDev`, repository `forgemap`, workflow `release.yml`, and environment `npm`. Bind the crate `forgemap` to the same owner, repository and workflow and the `crates-io` environment. Confirm name ownership and arrange the registries' first-package bootstrap where required. Keep long-lived registry tokens out of CI. If `@kirchdev/forgemap-win32-x64` cannot be published, the npm job prints a warning and publishes the launcher without it. The other platforms get their release, and on Windows the launcher then names Cargo and GitHub Releases as other ways to install. `self-update` does not offer that version to an npm install on Windows.
3. Preserve the breaking-change commit when promoting. Release-please uses the Rust strategy and bumps the npm manifest with Cargo. Its draft release keeps the previous public latest available while artifacts are prepared.
4. For a failed publication, rerun **failed jobs of the same workflow run** within the signed artifact's 30-day retention. The npm job packs the signed artifact of that run, and both registry jobs skip a version the registry already holds. The npm launcher goes last. A release that is already public stops the assets job for maintainer inspection.
5. The `homebrew` job commits the new version and checksums to `main` of [kirchDev/homebrew-tap](https://github.com/kirchDev/homebrew-tap) as the kirchDev Release App, with a token limited to that repository's contents. The app must be installed on the tap and allowed to push to its `main`. The job downloads the public archives and verifies them against `minisign.pub`. A failure marks the run red and leaves the npm and crates.io jobs alone. Rerun the failed job to repair it. A rerun changes nothing when the tap already carries this version or a newer one. CI in the tap then audits and installs the formula.

## Distribution review evidence

The maintainer designated the public remediation commits in gitignore-sync PR #52 as the reference for these 21 findings. Row numbers identify the entries below. Each row links the upstream fix to the corresponding forgemap behavior or explains why the affected interface is absent. [Maintainer decision](https://github.com/kirchDev/forgemap/issues/150#issuecomment-7416168418) · [Upstream PR](https://github.com/kirchDev/gitignore-sync/pull/52)

| Row | Upstream finding or failure                                                                                                         | forgemap evidence                                                                                                                                                                                                                                  |
| --- | ----------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | Mutable installer supplies its own trust anchor ([`6786ea62`][6786ea62])                                                            | The [installation command](#installation) fetches the complete installer at a trusted commit SHA, including its embedded key.                                                                                                                      |
| 2   | Interrupted download executes a partial script or overwrites a project file ([`5587850c`][5587850c])                                | The [installation command](#installation) downloads into a private directory before invocation. The [installer][installer] calls its entry point on the last line.                                                                                 |
| 3   | Unsigned or placeholder releases proceed ([`756d768a`][756d768a])                                                                   | Release-please creates a draft. [Preflight][workflow] refuses the zero secret ID, a placeholder key and any mismatch between the three public key copies.                                                                                          |
| 4   | Mutable latest or malformed version reaches paths ([`c4ace306`][c4ace306], [`00140321`][00140321])                                  | The [installer][installer] resolves latest once, checks the canonical redirect and validates a single version before constructing asset URLs.                                                                                                      |
| 5   | Older genuinely signed bytes replay under a different tag ([`5de10e72`][5de10e72])                                                  | The [installer][installer], the updater and the [npm job][workflow] check the signed tag, filename and digest in each trusted comment.                                                                                                             |
| 6   | Missing, duplicate or corrupted checksum entry passes ([`bf041131`][bf041131])                                                      | The [signing job][workflow] writes `SHA256SUMS` over the exact file set; the [npm job][workflow] requires each archive listed once with a matching digest. The [installer][installer] requires the matching archive digest in the signed manifest. |
| 7   | Failed verifier falls back to weaker verification ([`c4ace306`][c4ace306])                                                          | The [installer][installer] requires minisign and exits on verification failure before extracting the archive.                                                                                                                                      |
| 8   | Attestation accepts an unrelated builder or source revision ([`00140321`][00140321])                                                | The [release workflow][workflow] verifies each archive's attestation against the release workflow, the tagged commit and a GitHub-hosted runner.                                                                                                   |
| 9   | Another subject in a multi-platform attestation passes ([`b956cb48`][b956cb48])                                                     | The [release workflow][workflow] checks the archive name and SHA-256 together in a subject of the verified statement.                                                                                                                              |
| 10  | Predictable staging or partial replacement damages an install ([`c4ace306`][c4ace306])                                              | The [installer][installer] stages beside the destination, probes the version and renames the binary.                                                                                                                                               |
| 11  | Writable ancestors or symlink traversal bypass destination checks ([`5db4529d`][5db4529d], [`3d687cfa`][3d687cfa])                  | The [installer][installer] resolves the physical directory, checks owners and write bits through the root, and uses that checked path for staging and replacement.                                                                                 |
| 12  | Permission failure encourages an elevated install ([`572a4362`][572a4362])                                                          | The [installer][installer] defaults to a user-owned path and suggests a writable directory on creation failure. It never requests elevation.                                                                                                       |
| 13  | Short alias overwrites another command ([`c4ace306`][c4ace306])                                                                     | The [installer][installer] installs only `forgemap`. It creates no short alias that could collide with another command.                                                                                                                            |
| 14  | A cache hit bypasses verification ([`00140321`][00140321])                                                                          | Forgemap ships no consumer Action with an executable cache. The [npm job][workflow] downloads the signed artifact of the same run and revalidates it before packing.                                                                               |
| 15  | Action input injection or an unsupported action version selects another executable ([`00140321`][00140321], [`998ca3f6`][998ca3f6]) | Forgemap ships no consumer Action with version or directory inputs. The [installer][installer] validates its version and quotes destination paths.                                                                                                 |
| 16  | Flat npm dependency resolution runs a different release ([`5dd9db75`][5dd9db75])                                                    | The [npm job][workflow] pins all optional packages to the launcher's version. The [launcher][launcher] checks both name and version.                                                                                                               |
| 17  | npm rebuilds or downloads mutable public release bytes ([`bf041131`][bf041131])                                                     | The [npm job][workflow] builds all platform packages from this run's verified archives.                                                                                                                                                            |
| 18  | Signing key leaks into other steps or unnecessary token permissions ([`1a1b07f7`][1a1b07f7])                                        | The [signing job][workflow] reads the Bitwarden step output only in the signing step, uses a private key file and scopes OIDC and attestation permissions by job.                                                                                  |
| 19  | Latest or major alias advances before artifacts are signed ([`756d768a`][756d768a])                                                 | [Release-please][release-config] creates the tag and draft. The [workflow][workflow] disables the major alias and makes the draft public only after signing, attestation and attachment.                                                           |
| 20  | Install or build selects an unpinned version or third-party binary ([`bd06e53c`][bd06e53c], [`d17a80d8`][d17a80d8])                 | The [toolchain][toolchain] pins Rust 1.100.1, [builds][builds] use Cargo.lock, and [binstall metadata][crate] specifies the release URL and key. The install command requires signed binaries.                                                     |
| 21  | A noninteractive signer hangs or signs with the wrong key ([`af9cc144`][af9cc144])                                                  | The [signing job][workflow] rejects encrypted keys, signs with closed stdin and verifies every signature against the committed public key.                                                                                                         |

The release steps live in the [release workflow][workflow]; there are no separate distribution scripts.

[installer]: https://github.com/kirchDev/forgemap/blob/main/install.sh
[workflow]: https://github.com/kirchDev/forgemap/blob/main/.github/workflows/release.yml
[launcher]: https://github.com/kirchDev/forgemap/blob/main/npm/forgemap.mjs
[release-config]: https://github.com/kirchDev/forgemap/blob/main/release-please-config.json
[toolchain]: https://github.com/kirchDev/forgemap/blob/main/rust-toolchain.toml
[builds]: https://github.com/kirchDev/forgemap/blob/main/.github/workflows/binaries.yml
[crate]: https://github.com/kirchDev/forgemap/blob/main/Cargo.toml
[00140321]: https://github.com/kirchDev/gitignore-sync/commit/001403219951d6e13c15ffb61aeef96695f70b06
[1a1b07f7]: https://github.com/kirchDev/gitignore-sync/commit/1a1b07f74d20c53d7e1fb262427e2f94c09bcb45
[3d687cfa]: https://github.com/kirchDev/gitignore-sync/commit/3d687cfa8f3b8a2c5bd962356fe1891462cc8265
[5587850c]: https://github.com/kirchDev/gitignore-sync/commit/5587850cce4363453bde2314f62e7a8b40969743
[572a4362]: https://github.com/kirchDev/gitignore-sync/commit/572a436200a83fefb6781fa10815fdd5d7ba4842
[5db4529d]: https://github.com/kirchDev/gitignore-sync/commit/5db4529dce1baeac35bba55545ae8ac316a69347
[5dd9db75]: https://github.com/kirchDev/gitignore-sync/commit/5dd9db759b86c16bdfecc23e36b489cbe65b761f
[5de10e72]: https://github.com/kirchDev/gitignore-sync/commit/5de10e72a7b7cbb0710409504ca230c916040718
[6786ea62]: https://github.com/kirchDev/gitignore-sync/commit/6786ea620b147b3a7e1f6b9b25b30c7dc97e8e13
[756d768a]: https://github.com/kirchDev/gitignore-sync/commit/756d768a9b1b99b3dac2c620c59e544f2747ff97
[998ca3f6]: https://github.com/kirchDev/gitignore-sync/commit/998ca3f68fe7948b3ad2844d7c6e4322be02980d
[af9cc144]: https://github.com/kirchDev/gitignore-sync/commit/af9cc144dc6770cd29c2e296d4874419c8581f5a
[b956cb48]: https://github.com/kirchDev/gitignore-sync/commit/b956cb48ae51b0b34c6e2136c7ea84a92aa7ce15
[bd06e53c]: https://github.com/kirchDev/gitignore-sync/commit/bd06e53c3917b1e8e97e5ef4bd5a155e40169f5d
[bf041131]: https://github.com/kirchDev/gitignore-sync/commit/bf0411317128996013e4917680a0e206de1b0dcb
[c4ace306]: https://github.com/kirchDev/gitignore-sync/commit/c4ace306bab12c0795e69c47c263cf294bbe1444
[d17a80d8]: https://github.com/kirchDev/gitignore-sync/commit/d17a80d82f21f278b24dc900bef5f9c07d2e944b
