#!/bin/bash
# 实测自动更新：安装真正的后台服务，更新程序，确认服务换成了新版，然后全部移除。
#
#   scripts/test-update.sh <旧版程序> <新版程序>
#
# 使用临时密钥和临时目录。本机已安装 gitsync 后台服务时拒绝运行，以免影响它。
set -euo pipefail
old=$1 new=$2
root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(cd "$(mktemp -d)" && pwd -P)
case "$(uname -s)" in
    Darwin)
        platform=macos-arm64 ext=
        launchctl print "gui/$(id -u)/gitsync" >/dev/null 2>&1 && { echo "本机已安装 gitsync 后台服务，不运行此测试" >&2; exit 1; }
        export HOME=$tmp/home
        mkdir -p "$HOME/Library/LaunchAgents"
        native() { echo "$1"; }
        ;;
    MINGW* | MSYS*)
        platform=windows-x64 ext=.exe
        MSYS_NO_PATHCONV=1 schtasks /Query /TN gitsync >/dev/null 2>&1 && { echo "本机已安装 gitsync 后台服务，不运行此测试" >&2; exit 1; }
        native() { cygpath -m "$1"; }
        ;;
    *) echo "不支持的系统" >&2; exit 2 ;;
esac

bin=$tmp/bin/gitsync$ext
export GITSYNC_CONFIG_DIR
GITSYNC_CONFIG_DIR=$(native "$tmp/data")
finish() {
    code=$?
    [ $code = 0 ] || cat "$tmp"/data/logs/*.log 2>/dev/null || true
    "$bin" service uninstall || true
    cd "$root"
    sleep 1
    rm -rf "$tmp" || true
    exit $code
}
trap finish EXIT

version() { "$1" --version | tr -d '\r' | cut -d' ' -f2; }
from=$(version "$old") to=$(version "$new")
mkdir -p "$tmp/bin" "$tmp/site/v$to"
cp "$old" "$bin"
cp "$new" "$tmp/site/v$to/gitsync-$platform$ext"
openssl genpkey -algorithm ed25519 -out "$tmp/key.pem"
"$root/scripts/manifest.sh" "$tmp/site" "$to" "$tmp/key.pem"
GITSYNC_UPDATE_PUBLIC_KEY=$(openssl pkey -in "$tmp/key.pem" -pubout -outform DER | tail -c 32 | od -An -v -tx1 | tr -d ' \r\n')
case "$(uname -s)" in Darwin) site=file://$tmp/site ;; *) site=file:///$(native "$tmp/site") ;; esac
export GITSYNC_UPDATE_PUBLIC_KEY GITSYNC_UPDATE_URL=$site

git init -q -b main "$tmp/repo"
cd "$tmp/repo"
git -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m init

# 不直接用管道：grep -q 提前退出会让 pipefail 把成功当成失败
has() { grep -q "$2" <<<"$1"; }
running() { cat "$tmp/data/gitsync-daemon.version" 2>/dev/null || true; }
wait_for() { # <版本>：后台服务以该版本运行，并且目录正在同步
    for _ in $(seq 60); do
        [ "$(running)" = "$1" ] && has "$("$bin" info)" '^服务 *● 运行中' &&
            has "$("$bin" status)" '^同步  ● 运行中' && return
        sleep 0.5
    done
    echo "[ERROR] 后台服务没有以 $1 运行（$(running)）" >&2
    "$bin" info; "$bin" status
    return 1
}
"$bin" start .
wait_for "$from"

"$bin" update --check
has "$("$bin" status)" "有新版本 ${to}"
[ "$(version "$bin")" = "$from" ]
# 被篡改的文件不能安装
cp "$tmp/site/v$to/gitsync-$platform$ext" "$tmp/good"
echo x >>"$tmp/site/v$to/gitsync-$platform$ext"
if "$bin" update; then echo "[ERROR] 安装了被篡改的文件" >&2; exit 1; fi
[ "$(version "$bin")" = "$from" ]
cp "$tmp/good" "$tmp/site/v$to/gitsync-$platform$ext"

"$bin" update
[ "$(version "$bin")" = "$to" ]
wait_for "$to"
has "$("$bin" update)" '已是最新'
echo "[OK] ${from} → ${to}，后台服务已换成新版"
