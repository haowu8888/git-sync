package service

import "my-app/internal/window"

// Windows 提供打开应用窗口的方法。
type Windows struct{}

// OpenSettings 打开设置窗口，已打开时将其带到最前。
func (Windows) OpenSettings() {
	window.OpenSettings()
}
