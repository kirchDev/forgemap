# Sandbox

A throwaway playground for trying `forgemap` without touching your real
`~/projects` layout. Everything below `examples/sandbox/` is git-ignored
except this file, the config, and the seed script.

## Setup

```bash
bash examples/sandbox/seed.sh
```

That creates a handful of local Git repositories so `list` and `path` have
something to find:

```
examples/sandbox/
├── forgemap.config.yaml
├── comGithub/
│   ├── TitusKirch/{forgemap, envprism}
│   ├── kirchDev/{laravel-pbac, forgemap-php}
│   └── vercel/next.js
└── comGitlabExample/
    ├── team-platform/{api, web}
    └── team-data/etl
```

## Make the CLI runnable

From the project root, build the binary and put it on the current shell's path.

```bash
cargo build --locked
export PATH="$PWD/target/debug:$PATH"
eval "$(forgemap shell-init)"
```

## Try it

From inside `examples/sandbox/` (so the walk-up config discovery picks
the local `forgemap.config.yaml`):

```bash
cd examples/sandbox

forgemap config show
forgemap config validate
forgemap config migrate            # preview TOML without writing it
forgemap validate                  # preflight: schema, git/gh on PATH, root exists

forgemap path kirchDev/laravel-pbac
forgemap path vanilla:team-platform/api
forgemap path https://github.com/vercel/next.js

forgemap list forgemap           # matches both forgemap repos
forgemap list kirch              # matches kirchDev/*
forgemap list etl                # matches team-data/etl
forgemap list team --format slug

forgemap status                    # branch / dirty / ahead / behind / last commit
forgemap status --format json      # machine-readable
forgemap status --json --output-schema v1 --no-input
forgemap sync                      # fetch the configured remotes

# With shell-init sourced:
forgemap cd laravel                # single match → cd straight in
forgemap cd kirch                  # multiple → picker
forgemap cd                        # no arg → picker over all repos
forgemap open kirchDev/forgemap-php   # opens in OS file manager

# git-type forge (vanilla) — cloning contacts the configured host:
forgemap clone vanilla:foo/bar               # default SSH per forge config
forgemap clone --https vanilla:foo/bar       # override to HTTPS for this call
```

## Try the switch to TOML

From `examples/sandbox/`, use a temporary copy to leave the checked-in YAML
alone. Both path commands should print the same location. The backup must
match the original byte for byte.

```bash
scratch=$(mktemp -d)
cp forgemap.config.yaml "$scratch/"
(
  cd "$scratch" || exit 1
  forgemap path vanilla:team-platform/api
  forgemap config migrate --apply
  forgemap config validate
  forgemap path vanilla:team-platform/api
)
cmp forgemap.config.yaml "$scratch/forgemap.config.yaml.bak"
```

## Reset

```bash
rm -rf examples/sandbox/comGithub examples/sandbox/comGitlabExample
```
