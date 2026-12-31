#!/usr/bin/env bash
# rust-cache runs its commands through this on Linux and macOS. It puts every toolchain
# of the runner into its key, so a newer Rust in the runner image would start all jobs
# cold. If the pinned Rust is the active one, only that one is listed.
if [[ $# == 4 && "$*" == 'rustup toolchain list --quiet' ]]; then
  pin=$(sed -n 's/^channel = "\([0-9]*\.[0-9]*\.[0-9]*\)"$/\1/p' rust-toolchain.toml)
  read -r active _ < <(rustup show active-toolchain)
  if [[ -n "$pin" && "$active" == "$pin-"* ]]; then
    echo "$active"
    exit
  fi
fi
exec "$@"
