#!/usr/bin/env bash
# A PR divides the tests among four runners. The final job gives all their
# counts to the same LLVM command and the same floor as a local run.
set -euo pipefail

script=$(jq -er '.scripts["test:coverage"]' package.json)
profiles=target/llvm-cov-target
tools="$(rustc --print target-libdir)/../bin"
part=$1

# LLVM records absolute paths. Reporting from another root could include
# integration tests in the denominator even for the same source revision.
context() {
  printf '%s\n' "$GITHUB_SHA" "$GITHUB_RUN_ID"
  pwd -P
  rustc -vV
  sha256sum Cargo.lock package.json rust-toolchain.toml
}

inventory() {
  awk '/^SF:/ { file = $0 } /^(DA|LF):/ { sub(/,.*/, ""); print file, $0 }' "$1" | LC_ALL=C sort
}

# LLVM ignores counts from functions it can't match. Compare their names and
# structure hashes. A linker update may change the build IDs alone.
functions() {
  "$tools/llvm-profdata" show --all-functions "$1" |
    awk '$1 == "Hash:" { print name, $2 } { name = $1 }' | LC_ALL=C sort | grep .
}

measure() {
  cargo llvm-cov clean --workspace
  bash -euc "${script/--lcov*/--no-report} -- $*"
  "$tools/llvm-profdata" merge -f <(printf '%s\n' "$profiles"/*.profraw) -o "$part.profraw"
  context > "$part.context"
  files=("$part.profraw" "$part.context")
  if [[ $part == first ]]; then
    # The report needs the mapping from counters to source lines, never the
    # code. Keep the executable names and layout for cargo-llvm-cov.
    while IFS= read -r -d '' binary; do
      if readelf -SW "$binary" | grep -w __llvm_covmap >/dev/null; then
        path="maps/${binary#"$profiles"/}"
        mkdir -p "$(dirname "$path")"
        "$tools/llvm-objcopy" --strip-all --only-section=__llvm_covmap \
          --only-section=__llvm_covfun --only-section=__llvm_prf_names "$binary" "$path"
      fi
    done < <(find "$profiles/debug" -type f -executable -print0)
    test -s maps/debug/forgemap
    cargo llvm-cov report --locked --lcov --output-path coverage/first.info
    inventory coverage/first.info > maps/lines
    test -s maps/lines
    files+=(maps)
  fi
  tar --zstd -cf "coverage/$part.tar.zst" "${files[@]}"
  echo "digest=$(sha256sum "coverage/$part.tar.zst" | cut -d' ' -f1)" >> "$GITHUB_OUTPUT"
}

# Split the CLI fixtures from the remaining targets. Exact names make a new
# test with a similar name part of the remainder.
fixtures=(agent_workflows mcp_workflows t3_workflows)
case "$part" in
  all) exec node --run test:coverage ;;
  first | second)
    export FORGEMAP_COVERAGE_HALF=$part
    measure --exact collection_workflows
    ;;
  fixtures) measure --exact "${fixtures[@]}" ;;
  rest)
    skip=(--skip collection_workflows)
    for test in "${fixtures[@]}"; do skip+=(--skip "$test"); done
    measure --exact "${skip[@]}"
    ;;
  report)
    mkdir -p "$profiles"
    context > coverage/context
    for name in first second fixtures rest; do
      digest=${name^^}
      sha256sum --check --strict <<< "${!digest} *coverage/$name.tar.zst"
      tar -C "$profiles" -xf "coverage/$name.tar.zst"
      cmp coverage/context "$profiles/$name.context"
      test -s "$profiles/$name.profraw"
      functions "$profiles/$name.profraw" > "coverage/$name.functions"
      cmp coverage/first.functions "coverage/$name.functions"
    done
    mv "$profiles/maps/debug" "$profiles/"
    bash -euc "${script/cargo llvm-cov/cargo llvm-cov report}"
    inventory coverage/lcov.info > coverage/lines
    cmp "$profiles/maps/lines" coverage/lines
    ;;
  *) echo "::error::Unknown part '$part'"; exit 1 ;;
esac
