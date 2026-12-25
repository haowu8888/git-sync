package app

import (
	"context"
	"log"

	"github.com/egoist/mygo"

	"my-app/internal/service"
	"my-app/internal/settings"
)

// watchSettings 监听配置文件，用户在编辑器中保存后立即应用到所有窗口。
// 应用内修改也会触发一次，但内容与当前一致，Reload 返回 false 不重复广播。
func watchSettings(store *settings.Store) {
	ctx := context.Background()
	w, err := mygo.WatchFiles(ctx, store.Path(), mygo.FileWatchOptions{})
	if err != nil {
		log.Printf("监听配置文件失败: %v", err)
		return
	}
	for {
		if _, err := w.Next(ctx); err != nil {
			return // 应用退出或文件所在目录被移除
		}
		if next, changed := store.Reload(); changed {
			if err := service.Publish(next); err != nil {
				log.Printf("广播设置失败: %v", err)
			}
		}
	}
}
