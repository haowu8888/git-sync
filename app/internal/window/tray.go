package window

import (
	_ "embed" // 嵌入图标
	"log"
	"runtime"

	"github.com/egoist/mygo"
)

// 由 assets/ 中的 SVG 生成：bun run icon。
var (
	//go:embed tray-template.png
	trayTemplate []byte
	//go:embed tray-color.png
	trayColor []byte
)

// CloseToTray 让关闭 win 只是隐藏它，应用留在托盘（macOS 为菜单栏）中；
// 从托盘菜单或 Cmd+Q 才真正退出。无法创建托盘图标时保持关闭即退出。
func CloseToTray(win *mygo.Window) {
	show := func() {
		if win.IsDestroyed() {
			return
		}
		if win.IsMinimized() {
			win.Restore()
		}
		win.Show()
		win.Focus()
	}
	mygo.App.OnSecondInstance(func([]string, string) { show() })
	mygo.App.OnActivate(func(hasVisibleWindows bool) {
		if !hasVisibleWindows {
			show()
		}
	})

	name := mygo.App.Name()
	options := mygo.TrayOptions{
		Icon:    trayColor,
		ToolTip: name,
		Menu: mygo.NewMenu([]*mygo.MenuItem{
			{Label: "打开 " + name, Click: func(*mygo.MenuItem, *mygo.Window) { show() }},
			mygo.Separator(),
			{Label: "退出 " + name, Click: func(*mygo.MenuItem, *mygo.Window) { mygo.App.Quit() }},
		}),
	}
	if runtime.GOOS == "darwin" {
		options.Icon, options.IconIsTemplate = trayTemplate, true
	}
	tray, err := mygo.NewTray(options)
	if err != nil {
		log.Printf("创建托盘图标失败: %v", err)
		return
	}
	if runtime.GOOS == "windows" {
		tray.OnClick(show) // Windows 上只有右键弹出菜单
	}

	quitting := false // 以下回调都在主线程运行
	mygo.App.OnBeforeQuit(func(*mygo.QuitEvent) { quitting = true })
	win.OnClose(func(e *mygo.CloseEvent) {
		if !quitting {
			e.PreventDefault()
			win.Hide()
		}
	})
}
