#!/usr/bin/env bash
set -euo pipefail
cd "$(mktemp -d)"
root="$(cygpath -u "$GITHUB_WORKSPACE")"
package=node_modules/@kirchdev/forgemap-win32-x64
mkdir -p node_modules/forgemap/bin "$package/bin"
echo '{"name":"forgemap","version":"1.0.0","type":"module"}' > node_modules/forgemap/package.json
echo '{"name":"@kirchdev/forgemap-win32-x64","version":"1.0.0"}' > "$package/package.json"
cp "$root/npm/forgemap.mjs" node_modules/forgemap/bin/
cp "$root/target/debug/forgemap.exe" "$package/bin/"
node node_modules/forgemap/bin/forgemap.mjs --version | grep '^forgemap '
code=0
node node_modules/forgemap/bin/forgemap.mjs no-such-command || code=$?
test "$code" = 2
# A release without the Windows package names another way to install.
rm -r "$package"
echo '{"name":"forgemap","version":"1.0.0","type":"module","optionalDependencies":{"@kirchdev/forgemap-linux-x64":"1.0.0"}}' > node_modules/forgemap/package.json
{ node node_modules/forgemap/bin/forgemap.mjs --version 2>&1 || true; } | grep 'cargo install'
