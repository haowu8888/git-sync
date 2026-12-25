# 在 macOS 上运行。产物位于 dist/。
BINDIR ?= /usr/local/bin
SUDO ?= sudo

.DEFAULT_GOAL := build
.PHONY: build macos windows install

# 构建 macOS arm64 和 Windows x64
build:
	./scripts/build.sh all

macos:
	./scripts/build.sh macos

windows:
	./scripts/build.sh windows

# 构建 macOS 版并安装到 $(BINDIR)，已安装的后台服务随之换用新版。
# 不要用 sudo make：只有复制这一步需要管理员权限。
install: macos
	$(SUDO) install -d "$(BINDIR)"
	$(SUDO) install -m 755 dist/macos-arm64/gitsync "$(BINDIR)/gitsync"
	@"$(BINDIR)/gitsync" --version
	@if [ "$$(id -u)" != 0 ] && [ -e "$$HOME/Library/LaunchAgents/gitsync.plist" ]; then \
		"$(BINDIR)/gitsync" service install; \
	fi
