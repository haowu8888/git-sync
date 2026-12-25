package gitsync

import (
	"os/exec"
	"syscall"
)

const createNoWindow = 0x08000000

// hideConsole 避免运行命令行程序时闪出黑色窗口。
func hideConsole(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{CreationFlags: createNoWindow}
}
