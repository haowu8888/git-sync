package service

import (
	"context"
	"errors"
	"path/filepath"

	"github.com/egoist/mygo"

	"my-app/internal/transfer"
)

// Transfer 管理文件传输、断点续传、接收配置以及原生文件/目录选择。
type Transfer struct {
	mgr *transfer.Manager
}

// State 返回当前缓存的传输状态与配置。
func (t Transfer) State() transfer.TransferState {
	return t.mgr.State()
}

// Refresh 从 gitsync 刷新传输记录与配置。
func (t Transfer) Refresh(ctx context.Context) (transfer.TransferState, error) {
	return t.mgr.Refresh(ctx)
}

// Send 发送一个或多个文件/文件夹到目标机器；resumeID 非空时继续之前的断点。
func (t Transfer) Send(ctx context.Context, peer string, paths []string, resumeID string) (string, error) {
	return t.mgr.Send(ctx, transfer.SendRequest{Peer: peer, Paths: paths, ResumeID: resumeID})
}

// Pause 暂停一个正在进行的发送任务，保留已传输部分以便续传。
func (t Transfer) Pause(id string) error {
	return t.mgr.Pause(id)
}

// Resume 继续一个暂停或失败的发送任务。
func (t Transfer) Resume(ctx context.Context, id string) (string, error) {
	return t.mgr.Resume(ctx, id)
}

// Remove 移除一条传输记录。
func (t Transfer) Remove(ctx context.Context, id string) error {
	return t.mgr.Remove(ctx, id)
}

// ClearCompleted 清除所有已完成的传输记录。
func (t Transfer) ClearCompleted(ctx context.Context) error {
	return t.mgr.ClearCompleted(ctx)
}

// SetConfig 修改接收保存目录与自动接收开关。
func (t Transfer) SetConfig(ctx context.Context, receiveDir string, enabled bool) (transfer.TransferConfig, error) {
	return t.mgr.SetConfig(ctx, receiveDir, enabled)
}

// PickFiles 打开原生多文件选择框，取消时返回空数组。
func (Transfer) PickFiles(ctx context.Context) ([]string, error) {
	paths, err := mygo.Dialog.Open(mygo.OpenDialogOptions{
		Parent:   mygo.CallerWindow(ctx),
		Title:    "选择要发送的文件",
		Multiple: true,
	})
	if errors.Is(err, mygo.ErrCanceled) {
		return []string{}, nil
	}
	return paths, err
}

// PickFolders 打开原生文件夹选择框（支持多选），取消时返回空数组。
func (Transfer) PickFolders(ctx context.Context) ([]string, error) {
	paths, err := mygo.Dialog.Open(mygo.OpenDialogOptions{
		Parent:    mygo.CallerWindow(ctx),
		Title:     "选择要发送的文件夹",
		Directory: true,
		Multiple:  true,
	})
	if errors.Is(err, mygo.ErrCanceled) {
		return []string{}, nil
	}
	return paths, err
}

// PickReceiveDir 选择接收文件的自动保存目录，取消时返回空字符串。
func (Transfer) PickReceiveDir(ctx context.Context, currentDir string) (string, error) {
	paths, err := mygo.Dialog.Open(mygo.OpenDialogOptions{
		Parent:            mygo.CallerWindow(ctx),
		Title:             "选择接收文件保存目录",
		DefaultPath:       filepath.FromSlash(currentDir),
		Directory:         true,
		CreateDirectories: true,
	})
	if errors.Is(err, mygo.ErrCanceled) || len(paths) == 0 {
		return "", nil
	}
	return paths[0], err
}

// OpenPath 在系统默认程序中打开目录或文件。
func (Transfer) OpenPath(path string) error {
	return mygo.Shell.OpenPath(filepath.FromSlash(path))
}

// RevealPath 在访达或资源管理器中定位并选中该文件/目录。
func (Transfer) RevealPath(path string) {
	mygo.Shell.ShowItemInFolder(filepath.FromSlash(path))
}
