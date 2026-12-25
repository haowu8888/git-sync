package settings

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/egoist/mygo"
)

// newStore 把 PathUserData 指向临时目录后加载设置。
func newStore(t *testing.T) *Store {
	t.Helper()
	mygo.App.SetPath(mygo.PathUserData, t.TempDir())
	s, err := Load()
	if err != nil {
		t.Fatal(err)
	}
	return s
}

func TestLoadWritesDefaultFile(t *testing.T) {
	s := newStore(t)
	if got := s.Get(); got != Default {
		t.Fatalf("Get() = %+v, want %+v", got, Default)
	}
	if _, err := os.Stat(s.Path()); err != nil {
		t.Fatalf("首次加载应生成配置文件: %v", err)
	}
}

func TestSetValidatesAndPersists(t *testing.T) {
	s := newStore(t)
	if err := s.Set(Settings{Theme: "dark", Accent: "pink"}); err == nil {
		t.Fatal("无效主题色应报错")
	}
	want := Settings{Theme: "dark", Accent: "blue", AutoCheckUpdate: false}
	if err := s.Set(want); err != nil {
		t.Fatal(err)
	}
	again, err := Load()
	if err != nil {
		t.Fatal(err)
	}
	if got := again.Get(); got != want {
		t.Fatalf("重新加载 = %+v, want %+v", got, want)
	}
}

func TestReload(t *testing.T) {
	s := newStore(t)
	write := func(content string) {
		t.Helper()
		if err := os.WriteFile(s.Path(), []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	// 手动编辑为有效内容：生效，缺失字段取默认值。
	write(`{"accent": "green"}`)
	got, changed := s.Reload()
	if want := (Settings{Theme: Default.Theme, Accent: "green", AutoCheckUpdate: Default.AutoCheckUpdate}); !changed || got != want {
		t.Fatalf("Reload() = %+v, %v, want %+v, true", got, changed, want)
	}

	// 内容未变：不重复通知。
	if _, changed := s.Reload(); changed {
		t.Fatal("内容未变时 Reload 应返回 false")
	}

	// 编辑到一半的无效 JSON 或非法取值：忽略，保持当前设置。
	for _, bad := range []string{`{"accent": `, `{"theme": "sepia"}`} {
		write(bad)
		if got, changed := s.Reload(); changed || got.Accent != "green" {
			t.Fatalf("无效内容 %q: Reload() = %+v, %v", bad, got, changed)
		}
	}
}

func TestLoadKeepsInvalidFile(t *testing.T) {
	dir := t.TempDir()
	mygo.App.SetPath(mygo.PathUserData, dir)
	path := filepath.Join(dir, "settings.json")
	if err := os.WriteFile(path, []byte("{oops"), 0o644); err != nil {
		t.Fatal(err)
	}
	s, err := Load()
	if err != nil {
		t.Fatal(err)
	}
	if s.Get() != Default {
		t.Fatalf("无效文件应回退默认值，got %+v", s.Get())
	}
	if data, _ := os.ReadFile(path); string(data) != "{oops" {
		t.Fatal("无效文件不应被覆盖")
	}
}
