package service

import (
	"context"
	"os"
	"path/filepath"

	"github.com/egoist/mygo"

	"my-app/internal/gitsync"
)

// GitSync 查看和控制 gitsync 的同步目录。
type GitSync struct{}

// Background 返回本机 CLI 后台服务的运行和自启状态。
func (GitSync) Background(ctx context.Context) (gitsync.BackgroundState, error) {
	return gitsync.Background(ctx)
}

// SetRunning 启动或关闭本机 CLI，不修改目录和配对电脑的设置。
func (GitSync) SetRunning(ctx context.Context, running bool) error {
	return gitsync.SetRunning(ctx, running)
}

// SetAutostart 设置本机 CLI 是否随系统启动。
func (GitSync) SetAutostart(ctx context.Context, enabled bool) error {
	return gitsync.SetAutostart(ctx, enabled)
}

// Overview 检查 gitsync 是否可用，并返回全部同步目录。
func (GitSync) Overview(ctx context.Context) (gitsync.Overview, error) {
	return gitsync.Load(ctx)
}

// SetEnabled 启动或停止这些目录的同步，与它们关联的机器一起。
// 窗口中途关闭时也执行完，避免只改了一边。
func (GitSync) SetEnabled(ctx context.Context, ids []int, enabled bool) error {
	return gitsync.SetEnabled(context.WithoutCancel(ctx), ids, enabled)
}

// Remove 停止并从同步列表中移除这些目录，同时通知关联的机器取消关联（不删除本地文件）。
// 窗口中途关闭时也执行完，避免只改了一边。
func (GitSync) Remove(ctx context.Context, ids []int) error {
	return gitsync.Remove(context.WithoutCancel(ctx), ids)
}

// OpenFolder 在访达或资源管理器中打开目录。
func (GitSync) OpenFolder(path string) error {
	return mygo.Shell.OpenPath(filepath.FromSlash(path)) // git 在 Windows 上也用 /
}

// ReadLog 读取指定同步目录的日志尾部；folderPath 为空时读取后台服务主日志。
func (GitSync) ReadLog(folderPath string, lines int) (gitsync.LogContent, error) {
	return gitsync.ReadLog(folderPath, lines)
}

// OpenLog 用系统默认程序打开日志文件；文件不存在时打开日志所在目录。
func (GitSync) OpenLog(folderPath string) error {
	path, err := gitsync.LogPath(folderPath)
	if err != nil {
		return err
	}
	if _, err := os.Stat(path); err == nil {
		return mygo.Shell.OpenPath(path)
	}
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	return mygo.Shell.OpenPath(dir)
}

// OpenLogsDir 在访达或资源管理器中打开日志目录。
func (GitSync) OpenLogsDir() error {
	dir, err := gitsync.LogsDir()
	if err != nil {
		return err
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	return mygo.Shell.OpenPath(dir)
}
