package gitsync

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os/exec"
)

// BackgroundState 的两个开关分别来自 CLI 的进程锁和系统启动项。
type BackgroundState struct {
	Running   bool `json:"running"`
	Autostart bool `json:"autostart"`
}

func backgroundCommand(ctx context.Context, args ...string) ([]byte, error) {
	out, err := Run(ctx, listTimeout, append([]string{"service"}, args...)...)
	if exit, ok := errors.AsType[*exec.ExitError](err); ok && exit.ExitCode() == exitUsage {
		return nil, errors.New("请更新 gitsync 命令行程序后再管理后台服务")
	}
	return out, err
}

// Background 查询 CLI 当前的运行和自启状态。
func Background(ctx context.Context) (BackgroundState, error) {
	out, err := backgroundCommand(ctx, "status", "--json")
	if err != nil {
		return BackgroundState{}, err
	}
	return parseBackground(out)
}

func parseBackground(out []byte) (BackgroundState, error) {
	var state struct {
		Running   *bool `json:"running"`
		Autostart *bool `json:"autostart"`
	}
	if err := json.Unmarshal(out, &state); err != nil {
		return BackgroundState{}, fmt.Errorf("无法读取 gitsync 后台服务状态：%w", err)
	}
	if state.Running == nil || state.Autostart == nil {
		return BackgroundState{}, errors.New("gitsync 后台服务状态不完整")
	}
	return BackgroundState{Running: *state.Running, Autostart: *state.Autostart}, nil
}

// SetRunning 控制本机后台进程，不修改目录配置。
func SetRunning(ctx context.Context, running bool) error {
	if running {
		return changeBackground(ctx, "start")
	}
	return changeBackground(ctx, "stop")
}

// SetAutostart 设置 CLI 在下次登录时是否启动。
func SetAutostart(ctx context.Context, enabled bool) error {
	if enabled {
		return changeBackground(ctx, "autostart", "on")
	}
	return changeBackground(ctx, "autostart", "off")
}

// 与目录启停串行执行。关窗也要让正在进行的系统服务操作完成。
func changeBackground(ctx context.Context, args ...string) error {
	pending.Add(1)
	defer pending.Done()
	switching.Lock()
	defer switching.Unlock()
	_, err := backgroundCommand(context.WithoutCancel(ctx), args...)
	return err
}
