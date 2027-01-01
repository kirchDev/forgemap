#!/usr/bin/env bash
# Print a digest of all files in a folder, with their names. It ends the name of the
# artifact that holds the site, so a download that is not this site does not fit.
set -euo pipefail

cd "$1"
files=$(find . -type f -print0 | LC_ALL=C sort -z | xargs -0 -r sha256sum)
sha256sum <<< "$files" | cut -c1-40
