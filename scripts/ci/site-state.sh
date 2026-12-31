#!/usr/bin/env bash
# Print a digest of main and every tag in a repository. They decide which
# versions the site shows and what is on their pages.
set -euo pipefail

refs=$(git ls-remote --exit-code "$1" refs/heads/main 'refs/tags/*')
sha256sum <<< "$refs" | cut -c1-40
