#!/usr/bin/env bash
# Two jobs share the coverage run of a PR. `rest` hands over its profile, and
# `collection` reports on both like one run of `test:coverage`.
#   coverage.sh all | collection | rest   run these tests
#   coverage.sh wait                      wait until the job `$JOB` has passed and
#                                         print the attempt that ran it
#   coverage.sh report                    write the report and apply the floor
set -euo pipefail

# The only definition: cargo llvm-cov <options> --lcov <report> <floor>
script=$(jq -er '.scripts["test:coverage"]' package.json)
profiles=${CARGO_LLVM_COV_TARGET_DIR:-target/llvm-cov-target}

profdata() {
  "$(rustc --print target-libdir)/../bin/llvm-profdata" "$@"
}

# Runs the tests that match and merges the profiles of all programs into one.
measure() {
  # Without a report, cargo-llvm-cov keeps what an earlier run left behind.
  cargo llvm-cov clean --workspace
  bash -euc "${script/--lcov*/--no-report} -- ${*:2}"
  profdata merge -f <(printf '%s\n' "$profiles"/*.profraw) -o "$1"
}

# The functions of a profile, each with the hash of its structure.
functions() {
  profdata show --all-functions "$1" | awk '$1 == "Hash:" { print name, $2 } { name = $1 }' | sort | grep .
}

case "${1:-}" in
  all) exec node --run test:coverage ;;
  # The filters complement each other: A new or renamed test runs in one of them.
  collection)
    measure "$profiles/collection" collection_workflows
    rm "$profiles"/*.profraw
    mv "$profiles/collection" "$profiles/collection.profraw"
    ;;
  rest) measure coverage/rest.profraw --skip collection_workflows ;;
  wait)
    # Prints a field of the job in one attempt of this run. A partial rerun also
    # lists the jobs that it did not repeat, with their old start and result.
    job() {
      gh api --paginate --jq ".jobs[] | select(.name == env.JOB) | $2" \
        "repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/attempts/$1/jobs?per_page=100"
    }
    attempt=$GITHUB_RUN_ATTEMPT
    for ((i = 0; ; i++)); do
      if state=$(job "$attempt" '.conclusion // ""'); then
        case "$state" in
          success) break ;;
          '') ;;
          *)
            echo "::error::The job '$JOB' ended with '$state', so there is no complete coverage."
            exit 1
            ;;
        esac
      fi
      # All jobs of the repository share 1,000 requests per hour.
      sleep $((i < 30 ? 1 : 10))
    done
    # The profile has the number of the attempt that ran the job.
    if ((attempt > 1)); then
      start=$(job "$attempt" .started_at)
      while ((attempt > 1)) && [[ "$(job $((attempt - 1)) .started_at)" == "$start" ]]; do
        attempt=$((attempt - 1))
      done
    fi
    echo "attempt=$attempt" >> "$GITHUB_OUTPUT"
    ;;
  report)
    # LLVM leaves out what it cannot match, and cargo-llvm-cov hides the warning.
    # Both jobs start every program, so their functions have to be the same.
    # Build IDs would also differ after an update of the linker on the runners.
    own=$(functions "$profiles/collection.profraw")
    rest=$(functions "$profiles/rest.profraw")
    if [[ "$own" != "$rest" ]]; then
      echo "::error::The two jobs did not measure the same functions."
      exit 1
    fi
    bash -euc "${script/cargo llvm-cov/cargo llvm-cov report}"
    ;;
  *)
    echo "::error::Unknown part '${1:-}'."
    exit 1
    ;;
esac
