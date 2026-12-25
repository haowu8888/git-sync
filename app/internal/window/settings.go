package window

import (
	"runtime"
	"sync"

	"github.com/egoist/mygo"
)

var settings struct {
	sync.Mutex
	win *mygo.Window
}

// OpenSettings 打开设置窗口；已打开时把它带到最前。
func OpenSettings() {
	settings.Lock()
	defer settings.Unlock()

	if w := settings.win; w != nil && !w.IsDestroyed() {
		if w.IsMinimized() {
			w.Restore()
		}
		w.Show()
		w.Focus()
		return
	}
	settings.win = mygo.NewWindow(mygo.WindowOptions{
		Title:     "设置",
		Width:     860,
		Height:    600,
		MinWidth:  640,
		MinHeight: 420,
		// 隐藏标题栏，页面自绘标题栏（见 src/pages/settings）。macOS 保留左上角红绿灯；
		// Windows/Linux 隐藏系统按钮，由页面在右侧圆角卡片内绘制最小化、最大化与关闭。
		TitleBarStyle:     mygo.TitleBarHidden,
		HideWindowButtons: runtime.GOOS != "darwin",
		// 页面就绪后再显示，避免先看到空白窗口。
		Hidden: true,
		// 窗口底色为侧栏色（src/index.css 的 --sidebar），右侧内容是其上的圆角卡片。
		BackgroundColor: "light-dark(#fafafa, #111111)",
		StateKey:        "settings",
		URL:             "/settings",
	})
	trimContextMenu(settings.win)
	settings.win.OnReadyToShow(settings.win.Show)
}
