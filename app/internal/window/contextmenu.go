package window

import (
	"slices"

	"github.com/egoist/mygo"
)

// editItems 是正式构建中右键菜单保留的编辑项。
var editItems = []string{
	mygo.ContextMenuUndo,
	mygo.ContextMenuRedo,
	mygo.ContextMenuCut,
	mygo.ContextMenuCopy,
	mygo.ContextMenuPaste,
	mygo.ContextMenuPasteAndMatchStyle,
	mygo.ContextMenuDelete,
	mygo.ContextMenuSelectAll,
	mygo.ContextMenuSpellingGuess,
	mygo.ContextMenuLookUp,
	mygo.ContextMenuEmoji,
}

// trimContextMenu 在正式构建中精简页面的右键菜单：只在输入框内或选中文字时
// 显示编辑项，去掉后退、刷新、另存为、打印等浏览器项；其余位置不弹菜单。
// 开发环境（mygo.IsDev）保留 web view 的默认菜单，便于使用“检查元素”。
func trimContextMenu(w *mygo.Window) {
	if mygo.IsDev() {
		return
	}
	w.Page().OnContextMenu(func(e *mygo.ContextMenuEvent) {
		if !e.Editable && e.SelectionText == "" {
			e.PreventDefault()
			return
		}
		visible := false
		for _, item := range e.Menu.Items() {
			if item.Type == mygo.MenuItemSeparator {
				continue // 多余的分隔线由 mygo 自动整理
			}
			if slices.Contains(editItems, item.ID) {
				visible = visible || !item.Hidden
			} else {
				item.Hidden = true
			}
		}
		if !visible {
			e.PreventDefault()
		}
	})
}
