#!/usr/bin/env bash
# Put the upstream minisign for x86-64 Linux on PATH. The digest pins the archive
# whose upstream signature was checked when this version was chosen.
set -euo pipefail

version=0.12
digest=9a599b48ba6eb7b1e80f12f36b94ceca7c00b7a5173c95c3efc88d9822957e73
url="https://github.com/jedisct1/minisign/releases/download/$version/minisign-$version-linux.tar.gz"
dir=$(mktemp -d "$RUNNER_TEMP/minisign.XXXXXX")

if ! curl --fail --silent --show-error --location --retry 3 --max-time 60 "$url" --output "$dir/archive"; then
  # A rerun cannot change this script, so an unreachable download must not
  # block a release. An archive with other bytes still stops the job below.
  echo '::warning::Could not download minisign. Using the package of the distribution.'
  sudo apt-get update
  sudo apt-get install -y minisign
  exit
fi
echo "$digest  $dir/archive" | sha256sum --check --quiet
mkdir "$dir/bin"
tar -xzf "$dir/archive" -C "$dir/bin" --strip-components=2 --warning=no-unknown-keyword minisign-linux/x86_64/minisign
"$dir/bin/minisign" -v
echo "$dir/bin" >> "$GITHUB_PATH"
