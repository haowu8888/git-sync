// Package settings 读写用户设置，保存在 PathUserData 下的 settings.json。
// 文件是唯一数据源：应用内修改会写回文件，手动编辑文件也会被监听并生效。
package settings

import (
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"sync"

	"github.com/egoist/mygo"
)

// Settings 是用户设置。
type Settings struct {
	// Theme 为外观模式：light 亮色、dark 暗色、system 跟随系统。
	Theme string `json:"theme"`
	// Accent 为主题色名称，取值见 Accents。
	Accent string `json:"accent"`
	// AutoCheckUpdate 控制是否在后台定期检查网盘更新。
	AutoCheckUpdate bool `json:"autoCheckUpdate"`
}

// Accents 是可选的主题色，与 src/index.css 中的 [data-accent] 一致。
var Accents = []string{"neutral", "blue", "violet", "green", "orange", "rose"}

var themes = []string{string(mygo.ThemeLight), string(mygo.ThemeDark), string(mygo.ThemeSystem)}

// Default 是没有保存过设置时的默认值。
var Default = Settings{
	Theme:           string(mygo.ThemeSystem),
	Accent:          "neutral",
	AutoCheckUpdate: true,
}

// Validate 检查各字段取值是否合法。
func (s Settings) Validate() error {
	if !slices.Contains(themes, s.Theme) {
		return fmt.Errorf("无效的外观模式 %q", s.Theme)
	}
	if !slices.Contains(Accents, s.Accent) {
		return fmt.Errorf("无效的主题色 %q", s.Accent)
	}
	return nil
}

// Store 在内存中持有当前设置，并在修改时写回磁盘，可并发使用。
type Store struct {
	mu   sync.Mutex
	path string
	cur  Settings
}

// Load 从 PathUserData/settings.json 读取设置；文件不存在时写入默认值，
// 内容无效时使用默认值（不覆盖文件，留给用户修正）。
func Load() (*Store, error) {
	dir, err := mygo.App.Path(mygo.PathUserData)
	if err != nil {
		return nil, err
	}
	s := &Store{path: filepath.Join(dir, "settings.json"), cur: Default}
	if next, err := s.read(); err == nil {
		s.cur = next
	} else if errors.Is(err, fs.ErrNotExist) {
		// 首次启动即生成文件，便于用户直接打开编辑，也让监听有文件可依。
		if err := s.write(Default); err != nil {
			return nil, err
		}
	}
	return s, nil
}

// Path 返回配置文件路径。
func (s *Store) Path() string { return s.path }

// Get 返回当前设置。
func (s *Store) Get() Settings {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.cur
}

// Set 校验并保存设置。
func (s *Store) Set(next Settings) error {
	if err := next.Validate(); err != nil {
		return err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.write(next); err != nil {
		return err
	}
	s.cur = next
	return nil
}

// Reload 重新读取文件，内容有效且与当前不同时更新并返回 true。
// 用户编辑到一半的无效内容会被忽略，保持当前设置。
func (s *Store) Reload() (Settings, bool) {
	next, err := s.read()
	s.mu.Lock()
	defer s.mu.Unlock()
	if err != nil || next == s.cur {
		return s.cur, false
	}
	s.cur = next
	return next, true
}

// read 读取并校验文件，缺失的字段取默认值。
func (s *Store) read() (Settings, error) {
	data, err := os.ReadFile(s.path)
	if err != nil {
		return Settings{}, err
	}
	next := Default
	if err := json.Unmarshal(data, &next); err != nil {
		return Settings{}, err
	}
	return next, next.Validate()
}

// write 先写临时文件再改名，避免写到一半崩溃留下损坏的文件。
func (s *Store) write(v Settings) error {
	data, err := json.MarshalIndent(v, "", "  ")
	if err != nil {
		return err
	}
	tmp := s.path + ".tmp"
	if err := os.WriteFile(tmp, append(data, '\n'), 0o644); err != nil {
		return err
	}
	return os.Rename(tmp, s.path)
}

// ApplyTheme 让原生窗口与页面的 prefers-color-scheme 跟随设置的外观模式。
func ApplyTheme(s Settings) {
	mygo.Theme.SetSource(mygo.ThemeSource(s.Theme))
}
