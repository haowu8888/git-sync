package service

import "github.com/egoist/mygo"

// Startup 管理应用的启动方式。
type Startup struct{}

// OpenAtLogin 返回是否在登录系统时自动打开应用。状态由系统保存，用户也可在系统设置中修改。
func (Startup) OpenAtLogin() bool {
	return mygo.App.OpenAtLogin()
}

// SetOpenAtLogin 设置是否在登录系统时自动打开应用。
func (Startup) SetOpenAtLogin(open bool) error {
	return mygo.App.SetOpenAtLogin(open)
}
