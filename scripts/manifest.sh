#!/bin/sh
# 生成并签名更新清单 <目录>/latest.toml（格式见 src/update.rs）。
#
#   scripts/manifest.sh <目录> <版本> <私钥.pem>
#
# <目录>/v<版本>/ 中要有 gitsync-macos-arm64 和 / 或 gitsync-windows-x64.exe。
# 需要 OpenSSL 3 或更新版本。
set -eu
dir=$1 version=$2 key=$3
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

{
    echo "version = \"$version\""
    for file in "$dir/v$version"/gitsync-*; do
        name=$(basename "$file")
        platform=${name#gitsync-}
        sha=$(openssl dgst -sha256 -r "$file" | cut -d' ' -f1)
        printf '\n[files.%s]\npath = "v%s/%s"\nsha256 = "%s"\n' "${platform%.exe}" "$version" "$name" "$sha"
    done
} >"$tmp/payload"
openssl pkeyutl -sign -rawin -inkey "$key" -in "$tmp/payload" -out "$tmp/sig"
{
    od -An -v -tx1 "$tmp/sig" | tr -d ' \r\n'
    echo
    cat "$tmp/payload"
} >"$dir/latest.toml"
