//go:build !windows

package updates

import "errors"

func runUpdater(tmp, file, src, exe string) error { return errors.New("当前仅支持 Windows 自动更新") }
