#!/bin/sh
# 构建 release 版本，并把产物放到 dist/。
#
#   scripts/build.sh            构建全部平台
#   scripts/build.sh macos      只构建 dist/macos-arm64/gitsync
#   scripts/build.sh windows    只构建 dist/windows-x64/gitsync.exe
#
# 在 macOS 上交叉编译 Windows 版本需要 LLVM 和 cargo-xwin：
#   brew install llvm && cargo install cargo-xwin
set -eu
cd "$(dirname "$0")/.."

# 先复制再改名：旧程序可能正在运行，不能原地覆盖。
put() {
    mkdir -p "$(dirname "$2")"
    cp "$1" "$2.tmp"
    mv -f "$2.tmp" "$2"
    echo "$2"
}

macos() {
    target=aarch64-apple-darwin
    rustup target add "$target"
    cargo build --release --locked --target "$target"
    put "target/$target/release/gitsync" dist/macos-arm64/gitsync
}

windows() {
    target=x86_64-pc-windows-msvc
    command -v cargo-xwin >/dev/null || {
        echo "缺少 cargo-xwin：cargo install cargo-xwin" >&2
        exit 1
    }
    rustup target add "$target"
    # 静态链接 C 运行时，目标电脑无需安装 VC++ 运行库。
    # 微软的库不附带调试符号，链接器对此的警告无需理会。
    RUSTFLAGS="-C target-feature=+crt-static -A linker-messages" \
        cargo xwin build --release --locked --target "$target"
    put "target/$target/release/gitsync.exe" dist/windows-x64/gitsync.exe
}

case "${1:-all}" in
    all) macos && windows ;;
    macos) macos ;;
    windows) windows ;;
    *)
        echo "用法：$0 [macos|windows]" >&2
        exit 2
        ;;
esac
