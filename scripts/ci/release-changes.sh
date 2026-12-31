#!/usr/bin/env bash
# Usage: release-changes.sh FROM TO
# Succeeds if TO only adds what the merge of a release PR brings: new lines in the
# changelog and one changed line, the version, in each manifest.
set -euo pipefail

changes=$(git diff --numstat "$1" "$2")
[[ "$changes" =~ ^[1-9][0-9]*$'\t0\tCHANGELOG.md\n1\t1\tCargo.lock\n1\t1\tCargo.toml\n1\t1\tpackage.json'$ ]]
