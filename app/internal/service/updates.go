package service

import (
	"my-app/internal/updates"
)

// Updates 查看、检查与安装应用更新。
type Updates struct {
	mgr *updates.Manager
}

// State 返回当前已知的更新状态，不访问网络。
func (u Updates) State() updates.UpdateState {
	return u.mgr.State()
}

// Check 立即检查网盘是否有新版本。
func (u Updates) Check() (updates.UpdateState, error) {
	return u.mgr.Check()
}

// Install 下载并验证签名后安装新版本，随后退出应用等待脚本重启。
func (u Updates) Install() error {
	return u.mgr.Install()
}

// SetAutoCheck 开启或关闭后台自动检查更新。
func (u Updates) SetAutoCheck(on bool) error {
	return u.mgr.SetAutoCheck(on)
}
