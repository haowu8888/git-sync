package service

import "runtime"

// System 提供系统相关的方法。
type System struct{}

// SystemInfo 描述应用所在机器的信息。
type SystemInfo struct {
	OS        string `json:"os"`
	Arch      string `json:"arch"`
	GoVersion string `json:"goVersion"`
}

// Info 返回系统信息。
func (System) Info() SystemInfo {
	return SystemInfo{OS: runtime.GOOS, Arch: runtime.GOARCH, GoVersion: runtime.Version()}
}
