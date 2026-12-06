#!/bin/sh
# Build only the immutable S0 reference with its own lockfile.
set -eu
source_dir=$1
build_dir=$2
baseline=0fa32eeb2035eacfc3369942f19218127eac7bad
test "$(git -C "$source_dir" rev-parse 'v0.14.0^{commit}')" = "$baseline"
mkdir -p "$build_dir/ts"
git -C "$source_dir" archive "$baseline" --output="$build_dir/release.tar"
tar -xf "$build_dir/release.tar" -C "$build_dir/ts"
(
    cd "$build_dir/ts"
    pnpm install --frozen-lockfile --ignore-scripts
    pnpm build
    test "$(node dist/bin/forgemap.mjs --version)" = 0.14.0
)
