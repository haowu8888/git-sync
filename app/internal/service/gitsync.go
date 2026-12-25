package service

import (
	"context"
	"path/filepath"

	"github.com/egoist/mygo"

	"my-app/internal/gitsync"
)

// GitSync 查看和控制 gitsync 的同步目录。
type GitSync struct{}

// Overview 检查 gitsync 是否可用，并返回全部同步目录。
func (GitSync) Overview(ctx context.Context) (gitsync.Overview, error) {
	return gitsync.Load(ctx)
}

// SetEnabled 启动或停止这些目录的同步，与它们关联的机器一起。
// 窗口中途关闭时也执行完，避免只改了一边。
func (GitSync) SetEnabled(ctx context.Context, ids []int, enabled bool) error {
	return gitsync.SetEnabled(context.WithoutCancel(ctx), ids, enabled)
}

// OpenFolder 在访达或资源管理器中打开目录。
func (GitSync) OpenFolder(path string) error {
	return mygo.Shell.OpenPath(filepath.FromSlash(path)) // git 在 Windows 上也用 /
}
