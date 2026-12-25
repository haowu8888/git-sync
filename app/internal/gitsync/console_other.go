//go:build !windows

package gitsync

import "os/exec"

func hideConsole(*exec.Cmd) {}
