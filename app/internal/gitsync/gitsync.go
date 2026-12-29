// Package gitsync 通过命令行程序 gitsync 查看和控制同步。
// 应用自身不保存同步状态，一切以 gitsync 为准，在终端中的操作同样会反映到界面。
package gitsync

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os/exec"
	"strconv"
	"strings"
	"sync"
	"time"
)

const (
	listTimeout = 30 * time.Second
	// 每个目录的时限。启动时 gitsync 最多等 60 秒，让用户在 macOS 弹窗中授权；之后还要通知其他机器。
	switchTimeout = 2 * time.Minute
	// 命令行参数有误时的退出码：旧版 gitsync 不认识 --json。
	exitUsage = 2
)

// Install 是 gitsync 的安装情况。
type Install string

// Install 的取值，与 src/stores/gitsync.ts 一致。
const (
	Missing  Install = "missing"
	Outdated Install = "outdated"
	Ready    Install = "ready"
)

// Overview 是首页显示的内容。
type Overview struct {
	Install Install `json:"install"`
	// 以下内容仅在 Install 为 Ready 时有值。
	Version string    `json:"version"`
	Machine Machine   `json:"machine"`
	Paired  []Machine `json:"paired"`
	Folders []Folder  `json:"folders"`
}

// Machine 是本机或已配对的机器。
type Machine struct {
	Name string `json:"name"`
	// IP 未知时为空。
	IP string `json:"ip"`
}

// Folder 是本机的一个同步目录。
type Folder struct {
	ID      int    `json:"id"`
	Path    string `json:"path"`
	Enabled bool   `json:"enabled"`
	// Branch 为当前分支，目录不存在或出错时为空。
	Branch string `json:"branch"`
	// Tone 为状态的类别：good、busy、warn、bad、off。
	Tone string `json:"tone"`
	// State 为状态的结论，Detail 为完整说明。
	State    string `json:"state"`
	Detail   string `json:"detail"`
	Machines []Link `json:"machines"`
}

// Link 是目录在另一台机器上的状态，State 等字段的含义同 Folder。
type Link struct {
	Name string `json:"name"`
	// Path 为对方的目录，未关联时为空。
	Path   string `json:"path"`
	Tone   string `json:"tone"`
	State  string `json:"state"`
	Detail string `json:"detail"`
}

// Load 检查 gitsync 是否可用，并读取全部同步目录。
func Load(ctx context.Context) (Overview, error) {
	overview := Overview{Install: Missing, Paired: []Machine{}, Folders: []Folder{}}
	program, err := find()
	if err != nil {
		return overview, nil //nolint:nilerr // 未安装是正常情况，由界面说明
	}

	out, err := run(ctx, listTimeout, program, "list", "--json")
	if exit, ok := errors.AsType[*exec.ExitError](err); ok && exit.ExitCode() == exitUsage {
		overview.Install = Outdated
		return overview, nil
	}
	if err != nil {
		return overview, err
	}
	if err := json.Unmarshal(out, &overview); err != nil {
		return overview, fmt.Errorf("无法识别 gitsync 的输出：%w", err)
	}
	overview.Install = Ready
	return overview, nil
}

var (
	// switching 让启动和停止逐个进行：后台服务没有运行时，同时执行的 gitsync start
	// 会同时安装它。
	switching sync.Mutex
	pending   sync.WaitGroup
)

// Wait 在退出前等待目录和后台服务的启停操作完成。
func Wait() { pending.Wait() }

// SetEnabled 启动或停止编号为 ids 的目录，与它们关联的机器一起。
// 个别目录失败时其余的照常进行，最后返回失败的原因。
func SetEnabled(ctx context.Context, ids []int, enabled bool) error {
	if len(ids) == 0 {
		return nil // 不带编号的 start 和 stop 会作用于全部目录
	}
	pending.Add(1)
	defer pending.Done()
	switching.Lock()
	defer switching.Unlock()
	program, err := find()
	if err != nil {
		return errors.New("没有找到 gitsync")
	}
	args := []string{"stop"}
	if enabled {
		args[0] = "start"
	}
	for _, id := range ids {
		args = append(args, strconv.Itoa(id))
	}
	// gitsync 逐个处理。
	_, err = run(ctx, switchTimeout*time.Duration(len(ids)), program, args...)
	return err
}

// Remove 停止并从同步列表中移除编号为 ids 的目录，同时通知关联的机器取消关联。
// 不删除任何本地或远程文件。
func Remove(ctx context.Context, ids []int) error {
	if len(ids) == 0 {
		return nil // 不带编号的 remove 会作用于当前目录
	}
	pending.Add(1)
	defer pending.Done()
	switching.Lock()
	defer switching.Unlock()
	program, err := find()
	if err != nil {
		return errors.New("没有找到 gitsync")
	}
	args := make([]string, 0, 1+len(ids))
	args = append(args, "remove")
	for _, id := range ids {
		args = append(args, strconv.Itoa(id))
	}
	_, err = run(ctx, switchTimeout*time.Duration(len(ids)), program, args...)
	return err
}

// Program 返回 gitsync 可执行文件的完整路径。
func Program() (string, error) { return find() }

// Command 构造一个带正确 PATH、隐藏控制台窗口的 gitsync 命令，供流式子进程使用。
func Command(ctx context.Context, program string, args ...string) *exec.Cmd {
	cmd := exec.CommandContext(ctx, program, args...)
	cmd.Env = environ()
	cmd.WaitDelay = time.Second
	hideConsole(cmd)
	return cmd
}

// Run 查找并执行一次 gitsync 命令，返回标准输出。
func Run(ctx context.Context, timeout time.Duration, args ...string) ([]byte, error) {
	program, err := find()
	if err != nil {
		return nil, errors.New("没有找到 gitsync")
	}
	return run(ctx, timeout, program, args...)
}

// FormatError 清理 gitsync 标准错误中的前缀符号。
func FormatError(stderr string) string { return errorText(stderr) }

// ExitUsage 是命令行参数不被旧版 gitsync 支持时的退出码。
const ExitUsage = exitUsage

// commandError 是 gitsync 执行失败的原因，显示它打印的说明。
type commandError struct {
	text string
	err  error
}

func (e *commandError) Error() string { return e.text }
func (e *commandError) Unwrap() error { return e.err }

// run 执行 gitsync，返回标准输出。
func run(ctx context.Context, timeout time.Duration, program string, args ...string) ([]byte, error) {
	ctx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	cmd := exec.CommandContext(ctx, program, args...)
	cmd.Env = environ()
	// gitsync 启动的后台程序可能仍占用输出管道，不无限等待。
	cmd.WaitDelay = time.Second
	hideConsole(cmd)
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	err := cmd.Run()
	if err == nil || errors.Is(err, exec.ErrWaitDelay) {
		return stdout.Bytes(), nil
	}
	if ctx.Err() == context.DeadlineExceeded {
		return nil, fmt.Errorf("gitsync %s 超过 %.0f 秒没有完成", args[0], timeout.Seconds())
	}
	text := errorText(stderr.String())
	if text == "" {
		text = fmt.Sprintf("gitsync %s 失败：%v", args[0], err)
	}
	return nil, &commandError{text: text, err: err}
}

// errorText 去掉 gitsync 错误输出中每行开头的标记。
func errorText(stderr string) string {
	var lines []string
	for line := range strings.Lines(stderr) {
		line = strings.TrimSpace(line)
		for _, mark := range []string{"✗ ", "× ", "错误："} {
			line = strings.TrimPrefix(line, mark)
		}
		if line != "" {
			lines = append(lines, line)
		}
	}
	return strings.Join(lines, "\n")
}
