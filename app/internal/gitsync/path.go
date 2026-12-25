package gitsync

import (
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
)

// commonDirs 是 macOS 与 Linux 上常见的程序目录；测试时替换。
var commonDirs = func() []string {
	dirs := []string{"/opt/homebrew/bin", "/usr/local/bin"}
	if home, err := os.UserHomeDir(); err == nil {
		dirs = append(dirs, filepath.Join(home, ".local", "bin"), filepath.Join(home, ".cargo", "bin"))
	}
	return dirs
}

// searchPath 返回查找程序的目录。从访达或 Dock 打开的应用只有系统默认的 PATH，
// 不含 Homebrew 等目录；gitsync 也要靠它找到 git，安装后台服务时还会把它记下来。
func searchPath() string {
	path := os.Getenv("PATH")
	if runtime.GOOS == "windows" {
		return path // 应用与终端的 PATH 相同
	}
	dirs := filepath.SplitList(path)
	missing := slices.DeleteFunc(commonDirs(), func(dir string) bool { return slices.Contains(dirs, dir) })
	// 放在系统目录之前（/usr/bin/git 往往较旧），但不改变用户自己的顺序。
	at := slices.IndexFunc(dirs, func(dir string) bool {
		return slices.Contains([]string{"/usr/bin", "/bin", "/usr/sbin", "/sbin"}, dir)
	})
	if at < 0 {
		at = len(dirs)
	}
	return strings.Join(slices.Insert(dirs, at, missing...), string(filepath.ListSeparator))
}

// environ 是运行 gitsync 时的环境变量。
func environ() []string {
	// 错误信息显示在界面中，不要颜色。
	env := append(os.Environ(), "NO_COLOR=1", "CLICOLOR_FORCE=0")
	if runtime.GOOS != "windows" {
		env = append(env, "PATH="+searchPath())
	}
	return env
}

// find 返回 gitsync 的完整路径。
func find() (string, error) {
	for _, dir := range filepath.SplitList(searchPath()) {
		if !filepath.IsAbs(dir) {
			continue
		}
		// 含路径分隔符时 LookPath 只检查这一个文件，在 Windows 上会补上 .exe。
		if program, err := exec.LookPath(filepath.Join(dir, "gitsync")); err == nil {
			return program, nil
		}
	}
	return "", exec.ErrNotFound
}
