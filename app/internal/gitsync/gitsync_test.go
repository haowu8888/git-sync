package gitsync

import (
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"testing"
)

// install 在 PATH 最前面放一个假的 gitsync，内容为 shell 脚本。
func install(t *testing.T, script string) string {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("用 shell 脚本代替 gitsync")
	}
	dir := t.TempDir()
	program := filepath.Join(dir, "gitsync")
	if err := os.WriteFile(program, []byte("#!/bin/sh\n"+script), 0o755); err != nil {
		t.Fatal(err)
	}
	useCommonDirs(t)
	t.Setenv("PATH", dir+":/usr/bin:/bin")
	return dir
}

func TestLoad(t *testing.T) {
	install(t, `[ "$*" = "list --json" ] || exit 9
cat <<'JSON'
{"version": "0.7.18", "machine": {"name": "mac", "ip": null}, "paired": [{"name": "pc", "ip": "100.1.2.3"}],
 "folders": [{"id": 2, "path": "/code", "enabled": true, "branch": "main", "tone": "good", "state": "运行中",
  "detail": "运行中", "machines": [{"name": "pc", "path": "D:/code", "tone": "busy", "state": "同步中", "detail": "同步中"}]}],
 "added_later": 1}
JSON`)
	got, err := Load(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	if got.Install != Ready || got.Machine.IP != "" {
		t.Fatalf("Load() = %+v", got)
	}
	folder := got.Folders[0]
	if folder.ID != 2 || !folder.Enabled || folder.State != "运行中" || folder.Machines[0].Path != "D:/code" {
		t.Fatalf("目录 = %+v", folder)
	}
}

func TestOldVersionIsOutdated(t *testing.T) {
	install(t, "echo '错误：不支持的参数 --json' >&2; exit 2")
	got, err := Load(t.Context())
	if err != nil || got.Install != Outdated {
		t.Fatalf("Load() = %+v, %v", got, err)
	}
}

func TestMissing(t *testing.T) {
	useCommonDirs(t)
	t.Setenv("PATH", t.TempDir())
	got, err := Load(t.Context())
	if err != nil || got.Install != Missing || got.Folders == nil {
		t.Fatalf("Load() = %+v, %v", got, err)
	}
}

// 从访达启动时 PATH 只有系统目录；gitsync 也要能找到装在常用目录中的 git。
func TestFoundInCommonDirs(t *testing.T) {
	dir := install(t, `case ":$PATH:" in *":$(dirname "$0"):"*) echo '{"version": "1"}' ;; *) exit 9 ;; esac`)
	useCommonDirs(t, dir)
	t.Setenv("PATH", "/usr/bin:/bin")
	got, err := Load(t.Context())
	if err != nil || got.Install != Ready {
		t.Fatalf("Load() = %+v, %v", got, err)
	}
}

// useCommonDirs 在测试期间替换常用目录，不受本机已安装的 gitsync 影响。
func useCommonDirs(t *testing.T, dirs ...string) {
	t.Helper()
	old := commonDirs
	commonDirs = func() []string { return slices.Clone(dirs) }
	t.Cleanup(func() { commonDirs = old })
}

func TestSearchPathKeepsOrder(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("Windows 不修改 PATH")
	}
	useCommonDirs(t, "/opt/homebrew/bin", "/usr/local/bin")
	for path, want := range map[string]string{
		"/usr/bin:/bin":                          "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin",
		"/mine:/opt/homebrew/bin:/usr/bin:/last": "/mine:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/last",
		"/mine":                                  "/mine:/opt/homebrew/bin:/usr/local/bin",
	} {
		t.Setenv("PATH", path)
		if got := searchPath(); got != want {
			t.Errorf("PATH=%s: %s, want %s", path, got, want)
		}
	}
}

func TestSetEnabledReportsWhatGitsyncSays(t *testing.T) {
	install(t, `case "$*" in
"start 2" | "start 1 2") ;;
"stop 2") printf '✗ pc：停止失败：连接超时\n错误：1 台机器未停止，等对方在线后请重试\n' >&2; exit 1 ;;
*) exit 9 ;;
esac`)
	for _, ids := range [][]int{{2}, {1, 2}, {}} {
		if err := SetEnabled(t.Context(), ids, true); err != nil {
			t.Fatal(ids, err)
		}
	}
	err := SetEnabled(t.Context(), []int{2}, false)
	want := "pc：停止失败：连接超时\n1 台机器未停止，等对方在线后请重试"
	if err == nil || err.Error() != want {
		t.Fatalf("SetEnabled() = %v, want %q", err, want)
	}
}

func TestRemoveReportsWhatGitsyncSays(t *testing.T) {
	install(t, `case "$*" in
"remove 2" | "remove 1 2") ;;
"remove 3") printf '✗ pc：停止失败：连接超时\n错误：1 台机器未通知到，请在对方目录中运行 gitsync remove\n' >&2; exit 1 ;;
*) exit 9 ;;
esac`)
	for _, ids := range [][]int{{2}, {1, 2}, {}} {
		if err := Remove(t.Context(), ids); err != nil {
			t.Fatal(ids, err)
		}
	}
	err := Remove(t.Context(), []int{3})
	want := "pc：停止失败：连接超时\n1 台机器未通知到，请在对方目录中运行 gitsync remove"
	if err == nil || err.Error() != want {
		t.Fatalf("Remove() = %v, want %q", err, want)
	}
}
