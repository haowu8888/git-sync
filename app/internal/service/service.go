// Package service 存放绑定给前端调用的服务，`mygo generate` 会把它们的
// 方法生成为 src/mygo.ts 中带类型的 TypeScript 函数。
package service

import (
	"github.com/egoist/mygo"

	"my-app/internal/settings"
	"my-app/internal/transfer"
	"my-app/internal/updates"
)

// Bind 注册所有服务，新增服务时在此追加。
func Bind(store *settings.Store, mgr *updates.Manager, transfers *transfer.Manager) {
	mygo.Bind(
		GitSync{},
		Transfer{mgr: transfers},
		System{},
		Windows{},
		Settings{store: store},
		Startup{},
		Updates{mgr: mgr},
	)
}
