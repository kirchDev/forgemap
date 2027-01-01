#!/bin/sh
# Download this entire file from a trusted source revision before running it.
set -eu
PUBKEY='RWRMjvTj3cu1Frih5D4u4rY328gfVMxtlmRGNa+4onyKK2RpDAekUNp3'
repo=https://github.com/kirchDev/forgemap
die() { printf '%s\n' "$*" >&2; exit 1; }
fetch() {
    curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 --max-time 120 -fsSL "$1" -o "$2"
}
digest() {
    if command -v sha256sum >/dev/null; then sha256sum < "$1"; else shasum -a 256 < "$1"; fi
}
verify() {
    name=$1
    fetch "$base/$name" "$tmp/$name"
    fetch "$base/$name.sig" "$tmp/$name.sig"
    minisign -Vq -P "$PUBKEY" -m "$tmp/$name" -x "$tmp/$name.sig"
    hash=$(digest "$tmp/$name") || exit 1
    hash=${hash%% *}
    comment=$(sed -n 's/^trusted comment: //p' "$tmp/$name.sig")
    [ "$comment" = "forgemap tag=$tag file=$name sha256=$hash" ] || die "Signature does not match $tag and $name"
}
# Operate only on a physical path under user- or root-owned directories.
# A sticky ancestor such as /tmp protects its privately owned children.
private_dir() {
    path=$1
    while :; do
        case $(uname -s) in
            Darwin) meta=$(stat -f '%u %Lp' "$path");;
            *) meta=$(stat -c '%u %a' "$path");;
        esac
        owner=${meta% *}
        mode=$((0${meta#* }))
        [ "$owner" = 0 ] || [ "$owner" = "$(id -u)" ] || die "Foreign directory: $path"
        if [ $((mode & 022)) -ne 0 ]; then
            [ "$path" != "$1" ] && [ $((mode & 01000)) -ne 0 ] || die "Shared writable directory: $path"
        fi
        [ "$path" != / ] || break
        path=$(dirname "$path")
    done
}
main() {
    dir=${HOME}/.local/bin
    version=latest
    while [ "$#" -gt 0 ]; do
        case $1 in
            --dir) dir=${2:?--dir needs an absolute directory}; shift 2;;
            --version) version=${2:?--version needs X.Y.Z}; shift 2;;
            -h|--help) echo 'sh install.sh [--dir /absolute/path] [--version X.Y.Z]'; return;;
            *) die "Unknown option: $1";;
        esac
    done
    case $PUBKEY in *PLACEHOLDER*) die 'Set the forgemap release public key before distributing this installer';; esac
    command -v minisign >/dev/null || die 'Install minisign to verify the release'
    case $dir in /*) ;; *) die 'Choose an absolute install directory';; esac
    umask 077
    tmp=$(mktemp -d)
    stage=
    trap 'rm -rf "$tmp"; if [ -n "$stage" ]; then rm -rf "$stage"; fi' EXIT
    trap 'exit 1' HUP INT TERM
    if [ "$version" = latest ]; then
        # Resolve the canonical redirect once. All downloads below use that tag.
        location=$(curl -q --proto '=https' --proto-redir '=https' --max-time 30 -fsSL -o /dev/null -w '%{url_effective}' "$repo/releases/latest")
        case $location in "$repo/releases/tag/v"*) version=${location#"$repo/releases/tag/v"};; *) die 'Unexpected latest release URL';; esac
    fi
    case $version in *[!0-9A-Za-z.-]*|'') die 'Invalid version';; esac
    printf '%s\n' "$version" | grep -Eq '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$' || die 'Invalid version'
    case $(uname -s) in Linux) os=unknown-linux-musl;; Darwin) os=apple-darwin;; *) die 'Unsupported OS; use cargo install --locked forgemap';; esac
    case $(uname -m) in x86_64|amd64) arch=x86_64;; aarch64|arm64) arch=aarch64;; *) die 'Unsupported architecture';; esac
    tag=v$version
    base=$repo/releases/download/$tag
    archive=forgemap-$arch-$os.tar.gz
    verify SHA256SUMS
    verify "$archive"
    expected=$(awk -v file="$archive" '$2 == file { print $1 }' "$tmp/SHA256SUMS")
    [ "$expected" = "$hash" ] || die "Invalid checksum entry for $archive"
    mkdir -p "$dir" || die "Choose a directory you can write, such as $HOME/.local/bin"
    dir=$(CDPATH= cd -P "$dir" && pwd -P)
    private_dir "$dir"
    [ ! -d "$dir/forgemap" ] || die 'The target is a directory'
    stage=$(mktemp -d "$dir/.forgemap.XXXXXX")
    tar -xzOf "$tmp/$archive" forgemap > "$stage/forgemap"
    chmod 755 "$stage/forgemap"
    [ "$("$stage/forgemap" --version)" = "forgemap $version" ] || die 'Binary reported the wrong version'
    receipt=$dir/.forgemap.receipt
    legacy=$dir/.forgemap-standalone
    for path in "$receipt" "$legacy" "$dir/forgemap"; do
        [ ! -L "$path" ] && { [ ! -e "$path" ] || [ -f "$path" ]; } || die "Unsafe installation path: $path"
    done
    # The last releases before the Zunder migration only read the inode-bound
    # receipt. Newer clients reverify the selected files before issuing theirs.
    case $version in
        0.[0-9].*|0.1[0-9].*|0.2[0-8].*)
            ln "$stage/forgemap" "$stage/next"
            next=$legacy;;
        *)
            "$stage/forgemap" __install-receipt "$tmp" "$dir" > "$stage/next" || die 'Cannot verify this installation'
            [ -s "$stage/next" ] || die 'Missing installation receipt'
            next=$receipt;;
    esac
    if [ -f "$receipt" ]; then mv "$receipt" "$stage/old"; fi
    if { [ ! -f "$legacy" ] || mv "$legacy" "$stage/original"; } &&
        mv "$stage/next" "$next" && mv -f "$stage/forgemap" "$dir/forgemap"; then
        :
    else
        if [ ! -e "$stage/next" ]; then rm -f "$next"; fi
        if [ -f "$stage/old" ]; then mv "$stage/old" "$receipt"; fi
        if [ -f "$stage/original" ]; then mv "$stage/original" "$legacy"; fi
        die 'Installation failed. Restored the previous receipts.'
    fi
    printf 'Installed %s at %s/forgemap\n' "$version" "$dir"
}
main "$@"
