// Package event 定义 Go 发往前端的事件，`mygo generate` 会把它们
// 生成到 src/mygo.ts 的 events 中。
package event

import (
	"github.com/egoist/mygo"

	"my-app/internal/settings"
	"my-app/internal/transfer"
	"my-app/internal/updates"
)

// SettingsChanged 在设置保存后发送给所有窗口。
var SettingsChanged = mygo.NewEvent[settings.Settings]("settingsChanged")

// UpdatesChanged 在更新状态变化后发送给所有窗口：检查进度、发现新版本、下载进度或修改自动检查选项。
var UpdatesChanged = mygo.NewEvent[updates.UpdateState]("updatesChanged")

// TransfersChanged 在文件传输进度、状态或接收配置变化后发送给所有窗口。
var TransfersChanged = mygo.NewEvent[transfer.TransferState]("transfersChanged")
