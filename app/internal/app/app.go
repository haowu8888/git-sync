// Package app 负责应用生命周期：加载设置、注册服务、创建窗口、启动后台任务。
package app

import (
	"context"

	"github.com/egoist/mygo"

	"my-app/internal/event"
	"my-app/internal/gitsync"
	"my-app/internal/service"
	"my-app/internal/settings"
	"my-app/internal/transfer"
	"my-app/internal/updates"
	"my-app/internal/window"
)

// Run 注册前端可调用的服务并启动应用，阻塞直到应用退出。
func Run() error {
	// 关闭窗口后应用仍在托盘中：再次打开时显示原来的窗口，而不是再运行一个。
	if !mygo.App.RequestSingleInstanceLock() {
		return nil
	}
	store, err := settings.Load()
	if err != nil {
		return err
	}
	// 在 Run 之前应用外观，应用启动即为用户选择的亮色/暗色。
	settings.ApplyTheme(store.Get())

	updater := updates.New(store, func(state updates.UpdateState) {
		_ = event.UpdatesChanged.Broadcast(state)
	})
	transfers := transfer.New(func(state transfer.TransferState) {
		_ = event.TransfersChanged.Broadcast(state)
	})
	service.Bind(store, updater, transfers)

	watchCtx, stopWatch := context.WithCancel(context.Background())
	mygo.App.WhenReady(func() {
		window.CloseToTray(window.NewMain())
		go watchSettings(store)
		go updater.Watch()
		go transfers.Watch(watchCtx)
	})
	err = mygo.App.Run()
	stopWatch()
	transfers.Shutdown()
	gitsync.Wait()
	return err
}
