package service

import (
	"github.com/egoist/mygo"

	"my-app/internal/event"
	"my-app/internal/settings"
)

// Settings 读写用户设置。
type Settings struct {
	store *settings.Store
}

// Get 返回当前设置。
func (s Settings) Get() settings.Settings {
	return s.store.Get()
}

// Update 保存设置、应用外观，并通知所有窗口。
func (s Settings) Update(next settings.Settings) error {
	if err := s.store.Set(next); err != nil {
		return err
	}
	return Publish(next)
}

// OpenFile 用系统默认程序打开配置文件 settings.json。
func (s Settings) OpenFile() error {
	return mygo.Shell.OpenPath(s.store.Path())
}

// Publish 应用外观并把设置广播给所有窗口。
func Publish(next settings.Settings) error {
	settings.ApplyTheme(next)
	return event.SettingsChanged.Broadcast(next)
}
