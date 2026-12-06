#!/bin/sh
# Run from the checkout. The Rust tests and the v0.14.0 upgrade fixture make up
# the measured suites; the updater is only reached through that fixture until
# the first native release. Keep production paths from the fixture build.
set -eu
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
case $# in
    0)
        sh scripts/upgrade/reference.sh "$PWD" "$work/reference"
        baseline="$work/reference/ts"
        tarball="$work/forgemap-0.14.0.tgz"
        curl -q --proto '=https' --proto-redir '=https' -fsSL https://registry.npmjs.org/forgemap/-/forgemap-0.14.0.tgz -o "$tarball"
        ;;
    2) baseline=$1; tarball=$2 ;;
    *) echo "usage: $0 [built-S0-directory published-S0-tarball]" >&2; exit 2 ;;
esac
# Keep coverage builds and profile data separate from normal Cargo artifacts.
target=$(cargo metadata --locked --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
export CARGO_LLVM_COV_TARGET_DIR="$target/coverage"
export CARGO_TARGET_DIR="$CARGO_LLVM_COV_TARGET_DIR"
# The updater tests the real archive size limit, including its instrumented
# executable. Coverage mapping does not require full debug symbols.
export CARGO_PROFILE_DEV_DEBUG=0
cargo llvm-cov clean --workspace
cargo llvm-cov show-env --sh > "$work/env"
. "$work/env"
# Merge profiles into a bounded pool across the fixture's many short CLI runs.
export LLVM_PROFILE_FILE="$CARGO_TARGET_DIR/forgemap-%4m.profraw"
cargo test --locked
python3 scripts/upgrade/update.py --s0 "$tarball" --s0-deps "$baseline/node_modules" --coverage-binary "$work/updater"
cargo llvm-cov report --include-build-script --object "$work/updater" --show-missing-lines --fail-under-lines 90
mkdir -p coverage
cargo llvm-cov report --include-build-script --object "$work/updater" --lcov --output-path coverage/lcov.info
