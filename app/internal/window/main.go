// Package window 创建应用的各个窗口。
package window

import "github.com/egoist/mygo"

// background 与 src/index.css 中 --background 的亮/暗色一致，避免页面加载前闪色。
const background = "light-dark(#ffffff, #161616)"

// NewMain 创建主窗口。标题默认为应用名（app.config.ts 的 name），
// 页面加载后由 index.html 的 <title> 接管。
func NewMain() *mygo.Window {
	win := mygo.NewWindow(mygo.WindowOptions{
		Width:           960,
		Height:          640,
		MinWidth:        640,
		MinHeight:       360,
		BackgroundColor: background,
		// 恢复用户上次关闭时的位置、尺寸、最大化与全屏状态。
		StateKey: "main",
		// 前端地址：`mygo dev` 时加载 devUrl，否则加载
		// `mygo build` 嵌入的 frontendDist（见 mygo.config.ts）。
		URL: "/",
	})
	trimContextMenu(win)
	return win
}
