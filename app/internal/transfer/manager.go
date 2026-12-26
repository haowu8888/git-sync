// Package transfer 管理基于 gitsync CLI 的文件传输：实时进度、暂停/断点续传、
// 历史记录与接收配置，并在收到新文件时弹出桌面通知。
package transfer

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os/exec"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/egoist/mygo"

	"my-app/internal/gitsync"
)

const (
	listTimeout      = 15 * time.Second
	configTimeout    = 15 * time.Second
	idlePollInterval = 5 * time.Second
	busyPollInterval = 1500 * time.Millisecond
)

// TransferConfig 是文件接收的配置。
type TransferConfig struct {
	ReceiveDir string `json:"receiveDir"`
	Enabled    bool   `json:"enabled"`
}

// TransferItem 是顶层发送/接收项的摘要。
type TransferItem struct {
	Name  string `json:"name"`
	IsDir bool   `json:"isDir"`
	Size  uint64 `json:"size"`
}

// TransferRecord 是一条传输记录（发送或接收）。
type TransferRecord struct {
	ID               string         `json:"id"`
	Direction        string         `json:"direction"`
	Peer             string         `json:"peer"`
	Status           string         `json:"status"`
	Title            string         `json:"title"`
	Items            []TransferItem `json:"items"`
	SourcePaths      []string       `json:"sourcePaths"`
	SaveDir          string         `json:"saveDir,omitempty"`
	SavedPaths       []string       `json:"savedPaths"`
	TotalFiles       uint64         `json:"totalFiles"`
	CompletedFiles   uint64         `json:"completedFiles"`
	TotalBytes       uint64         `json:"totalBytes"`
	TransferredBytes uint64         `json:"transferredBytes"`
	CurrentFile      string         `json:"currentFile,omitempty"`
	SpeedBps         uint64         `json:"speedBps,omitempty"`
	CreatedAt        uint64         `json:"createdAt"`
	UpdatedAt        uint64         `json:"updatedAt"`
	Error            string         `json:"error,omitempty"`
}

// TransferState 是前端展示所需的完整传输状态。
type TransferState struct {
	// Supported 为 false 表示未安装 gitsync 或版本不支持 transfer 子命令。
	Supported bool             `json:"supported"`
	Config    TransferConfig   `json:"config"`
	Transfers []TransferRecord `json:"transfers"`
	Error     string           `json:"error,omitempty"`
}

type activeSend struct {
	stdin  io.WriteCloser
	cancel context.CancelFunc
	record TransferRecord
}

// Manager 持有实时传输状态、活跃发送进程与历史记录，可并发使用。
type Manager struct {
	mu           sync.Mutex
	supported    bool
	config       TransferConfig
	records      []TransferRecord
	lastErr      string
	active       map[string]*activeSend
	seenReceived map[string]bool
	initialized  bool
	onChange     func(TransferState)
	wg           sync.WaitGroup
}

// New 创建传输管理器；onChange 在状态变化时调用。
func New(onChange func(TransferState)) *Manager {
	return &Manager{
		supported:    true,
		records:      []TransferRecord{},
		active:       map[string]*activeSend{},
		seenReceived: map[string]bool{},
		onChange:     onChange,
	}
}

// State 返回内存中的当前快照。
func (m *Manager) State() TransferState {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.snapshotLocked()
}

// Watch 在后台轮询接收端记录，便于自动发现对端发来的文件并弹出通知。
func (m *Manager) Watch(ctx context.Context) {
	_, _ = m.Refresh(ctx)
	for {
		delay := idlePollInterval
		if m.hasRunning() {
			delay = busyPollInterval
		}
		select {
		case <-ctx.Done():
			return
		case <-time.After(delay):
			_, _ = m.Refresh(ctx)
		}
	}
}

func (m *Manager) hasRunning() bool {
	m.mu.Lock()
	defer m.mu.Unlock()
	if len(m.active) > 0 {
		return true
	}
	for _, r := range m.records {
		if r.Status == "running" {
			return true
		}
	}
	return false
}

// Refresh 从 `gitsync transfer list --json` 刷新记录与配置。
func (m *Manager) Refresh(ctx context.Context) (TransferState, error) {
	out, err := gitsync.Run(ctx, listTimeout, "transfer", "list", "--json")
	if err != nil {
		var exitErr *exec.ExitError
		if errors.As(err, &exitErr) && exitErr.ExitCode() == gitsync.ExitUsage {
			m.mu.Lock()
			m.supported = false
			m.lastErr = ""
			snap := m.snapshotLocked()
			m.mu.Unlock()
			m.emit(snap)
			return snap, nil
		}
		m.mu.Lock()
		m.lastErr = err.Error()
		snap := m.snapshotLocked()
		m.mu.Unlock()
		m.emit(snap)
		return snap, err
	}

	var raw cliTransferList
	if err := json.Unmarshal(out, &raw); err != nil {
		return m.State(), fmt.Errorf("无法解析传输记录：%w", err)
	}

	records := make([]TransferRecord, 0, len(raw.Transfers))
	for _, r := range raw.Transfers {
		records = append(records, r.toRecord())
	}

	var newlyReceived []TransferRecord
	m.mu.Lock()
	m.supported = true
	m.lastErr = ""
	m.config = TransferConfig{
		ReceiveDir: raw.Config.ReceiveDir,
		Enabled:    raw.Config.Enabled,
	}
	for _, rec := range records {
		if rec.Direction == "receive" && rec.Status == "completed" {
			if m.initialized && !m.seenReceived[rec.ID] {
				newlyReceived = append(newlyReceived, rec)
			}
			m.seenReceived[rec.ID] = true
		}
	}
	m.initialized = true
	m.records = records
	snap := m.snapshotLocked()
	m.mu.Unlock()

	for _, rec := range newlyReceived {
		notifyReceived(rec)
	}
	m.emit(snap)
	return snap, nil
}

// Send 启动一个发送任务（支持多文件、文件夹及指定 resumeID 断点续传）。
func (m *Manager) Send(ctx context.Context, peer string, paths []string, resumeID string) (string, error) {
	if strings.TrimSpace(peer) == "" {
		return "", errors.New("请先选择目标电脑")
	}
	if len(paths) == 0 {
		return "", errors.New("请至少选择一个文件或文件夹")
	}
	program, err := gitsync.Program()
	if err != nil {
		return "", errors.New("没有找到 gitsync")
	}

	args := []string{"transfer", "send", peer, "--json", "--until-stdin-closes"}
	if resumeID != "" {
		args = append(args, "--resume", resumeID)
	}
	args = append(args, paths...)

	// 使用独立生命周期，窗口切换或短请求返回不会中断正在发送的大文件。
	sendCtx, cancel := context.WithCancel(context.Background())
	cmd := gitsync.Command(sendCtx, program, args...)
	stdin, err := cmd.StdinPipe()
	if err != nil {
		cancel()
		return "", err
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		cancel()
		return "", err
	}
	var stderr bytes.Buffer
	cmd.Stderr = &stderr

	if err := cmd.Start(); err != nil {
		cancel()
		return "", fmt.Errorf("启动文件传输失败：%w", err)
	}

	started := make(chan startResult, 1)
	m.wg.Add(1)
	go func() {
		defer m.wg.Done()
		defer cancel()
		m.watchSend(cmd, stdin, stdout, &stderr, cancel, started)
	}()

	select {
	case res := <-started:
		return res.id, res.err
	case <-ctx.Done():
		return "", ctx.Err()
	}
}

type startResult struct {
	id  string
	err error
}

func (m *Manager) watchSend(
	cmd *exec.Cmd,
	stdin io.WriteCloser,
	stdout io.Reader,
	stderr *bytes.Buffer,
	cancel context.CancelFunc,
	started chan<- startResult,
) {
	scanner := bufio.NewScanner(stdout)
	scanner.Buffer(make([]byte, 64*1024), 4*1024*1024)

	var (
		transferID string
		notified   bool
		lastErr    string
	)
	notifyStart := func(id string, err error) {
		if notified {
			return
		}
		notified = true
		started <- startResult{id: id, err: err}
	}

	for scanner.Scan() {
		line := strings.TrimSpace(scanner.Text())
		if line == "" {
			continue
		}
		var ev cliEvent
		if err := json.Unmarshal([]byte(line), &ev); err != nil {
			continue
		}
		switch ev.Event {
		case "start":
			if ev.Transfer != nil {
				rec := ev.Transfer.toRecord()
				transferID = rec.ID
				m.mu.Lock()
				m.active[transferID] = &activeSend{
					stdin:  stdin,
					cancel: cancel,
					record: rec,
				}
				snap := m.snapshotLocked()
				m.mu.Unlock()
				notifyStart(transferID, nil)
				m.emit(snap)
			}
		case "progress":
			if ev.ID == "" {
				continue
			}
			m.mu.Lock()
			if act, ok := m.active[ev.ID]; ok {
				act.record.TransferredBytes = ev.TransferredBytes
				act.record.TotalBytes = ev.TotalBytes
				act.record.CompletedFiles = ev.CompletedFiles
				act.record.TotalFiles = ev.TotalFiles
				act.record.CurrentFile = ev.CurrentFile
				act.record.SpeedBps = ev.SpeedBps
				act.record.UpdatedAt = uint64(time.Now().Unix())
			}
			snap := m.snapshotLocked()
			m.mu.Unlock()
			m.emit(snap)
		case "paused", "done":
			if ev.Transfer != nil {
				rec := ev.Transfer.toRecord()
				m.mu.Lock()
				delete(m.active, rec.ID)
				m.upsertRecordLocked(rec)
				snap := m.snapshotLocked()
				m.mu.Unlock()
				notifyStart(rec.ID, nil)
				m.emit(snap)
			}
		case "error":
			lastErr = ev.Error
			if ev.ID != "" {
				m.mu.Lock()
				if act, ok := m.active[ev.ID]; ok {
					rec := act.record
					rec.Status = "failed"
					rec.Error = ev.Error
					rec.CurrentFile = ""
					rec.SpeedBps = 0
					rec.UpdatedAt = uint64(time.Now().Unix())
					delete(m.active, ev.ID)
					m.upsertRecordLocked(rec)
				}
				snap := m.snapshotLocked()
				m.mu.Unlock()
				m.emit(snap)
			}
		}
	}

	err := cmd.Wait()
	_ = stdin.Close()

	if transferID != "" {
		m.mu.Lock()
		delete(m.active, transferID)
		m.mu.Unlock()
	}

	if !notified {
		msg := lastErr
		if msg == "" {
			msg = gitsync.FormatError(stderr.String())
		}
		if msg == "" && err != nil {
			msg = err.Error()
		}
		if msg == "" {
			msg = "发送失败"
		}
		notifyStart("", errors.New(msg))
	}

	// 结束后以磁盘记录为准同步一次。
	_, _ = m.Refresh(context.Background())
}

// Pause 优雅暂停一个进行中的发送任务（关闭 stdin 让 gitsync 保存断点后退出）。
func (m *Manager) Pause(id string) error {
	m.mu.Lock()
	act, ok := m.active[id]
	m.mu.Unlock()
	if !ok {
		return nil
	}
	return act.stdin.Close()
}

// Resume 续传一个暂停或失败的发送任务。
func (m *Manager) Resume(ctx context.Context, id string) (string, error) {
	m.mu.Lock()
	var target *TransferRecord
	for i := range m.records {
		if m.records[i].ID == id && m.records[i].Direction == "send" {
			rec := m.records[i]
			target = &rec
			break
		}
	}
	m.mu.Unlock()
	if target == nil {
		return "", errors.New("找不到可续传的发送记录")
	}
	if len(target.SourcePaths) == 0 {
		return "", errors.New("该记录缺少本地文件路径，无法续传")
	}
	return m.Send(ctx, target.Peer, target.SourcePaths, target.ID)
}

// Remove 移除一条传输记录（未完成的接收会同时清理暂存目录）。
func (m *Manager) Remove(ctx context.Context, id string) error {
	_ = m.Pause(id)
	if _, err := gitsync.Run(ctx, configTimeout, "transfer", "remove", id); err != nil {
		return err
	}
	_, _ = m.Refresh(ctx)
	return nil
}

// ClearCompleted 清除所有已完成的传输记录。
func (m *Manager) ClearCompleted(ctx context.Context) error {
	if _, err := gitsync.Run(ctx, configTimeout, "transfer", "clear"); err != nil {
		return err
	}
	_, _ = m.Refresh(ctx)
	return nil
}

// SetConfig 修改接收保存目录或自动接收开关。
func (m *Manager) SetConfig(ctx context.Context, receiveDir string, enabled bool) (TransferConfig, error) {
	args := []string{"transfer", "config", "--json", "--enabled", strconv.FormatBool(enabled)}
	if strings.TrimSpace(receiveDir) != "" {
		args = append(args, "--dir", receiveDir)
	}
	out, err := gitsync.Run(ctx, configTimeout, args...)
	if err != nil {
		return TransferConfig{}, err
	}
	var raw cliConfig
	if err := json.Unmarshal(out, &raw); err != nil {
		return TransferConfig{}, fmt.Errorf("无法解析传输配置：%w", err)
	}
	cfg := TransferConfig{ReceiveDir: raw.ReceiveDir, Enabled: raw.Enabled}
	m.mu.Lock()
	m.config = cfg
	snap := m.snapshotLocked()
	m.mu.Unlock()
	m.emit(snap)
	return cfg, nil
}

// Shutdown 退出应用前优雅暂停正在进行的发送任务，保留断点。
func (m *Manager) Shutdown() {
	m.mu.Lock()
	active := make([]*activeSend, 0, len(m.active))
	for _, a := range m.active {
		active = append(active, a)
	}
	m.mu.Unlock()
	for _, a := range active {
		_ = a.stdin.Close()
	}
	done := make(chan struct{})
	go func() {
		m.wg.Wait()
		close(done)
	}()
	select {
	case <-done:
	case <-time.After(3 * time.Second):
		for _, a := range active {
			a.cancel()
		}
	}
}

func (m *Manager) upsertRecordLocked(rec TransferRecord) {
	for i := range m.records {
		if m.records[i].ID == rec.ID && m.records[i].Direction == rec.Direction {
			m.records[i] = rec
			return
		}
	}
	m.records = append([]TransferRecord{rec}, m.records...)
}

func (m *Manager) snapshotLocked() TransferState {
	merged := make([]TransferRecord, 0, len(m.records)+len(m.active))
	seen := make(map[string]bool, len(m.active))

	for id, act := range m.active {
		merged = append(merged, act.record)
		seen[id+":send"] = true
	}
	for _, rec := range m.records {
		if seen[rec.ID+":"+rec.Direction] {
			continue
		}
		merged = append(merged, rec)
	}
	slices.SortFunc(merged, func(a, b TransferRecord) int {
		aRun := a.Status == "running"
		bRun := b.Status == "running"
		if aRun != bRun {
			if aRun {
				return -1
			}
			return 1
		}
		if a.UpdatedAt != b.UpdatedAt {
			if a.UpdatedAt > b.UpdatedAt {
				return -1
			}
			return 1
		}
		return strings.Compare(a.ID, b.ID)
	})
	return TransferState{
		Supported: m.supported,
		Config:    m.config,
		Transfers: merged,
		Error:     m.lastErr,
	}
}

func (m *Manager) emit(state TransferState) {
	if m.onChange != nil {
		m.onChange(state)
	}
}

func notifyReceived(rec TransferRecord) {
	if !mygo.NotificationsSupported() {
		return
	}
	body := fmt.Sprintf("来自 %s：%s", rec.Peer, rec.Title)
	if rec.SaveDir != "" {
		body = fmt.Sprintf("%s（已保存到 %s）", body, rec.SaveDir)
	}
	n := mygo.NewNotification(mygo.NotificationOptions{
		ID:    "transfer-" + rec.ID,
		Title: "已收到文件",
		Body:  body,
	})
	_ = n.Show()
}

// ---- CLI JSON 结构（snake_case） ----

type cliConfig struct {
	ReceiveDir string `json:"receive_dir"`
	Enabled    bool   `json:"enabled"`
}

type cliItem struct {
	Name  string `json:"name"`
	IsDir bool   `json:"is_dir"`
	Size  uint64 `json:"size"`
}

type cliRecord struct {
	ID               string    `json:"id"`
	Direction        string    `json:"direction"`
	Peer             string    `json:"peer"`
	Status           string    `json:"status"`
	Title            string    `json:"title"`
	Items            []cliItem `json:"items"`
	SourcePaths      []string  `json:"source_paths"`
	SaveDir          string    `json:"save_dir"`
	SavedPaths       []string  `json:"saved_paths"`
	TotalFiles       uint64    `json:"total_files"`
	CompletedFiles   uint64    `json:"completed_files"`
	TotalBytes       uint64    `json:"total_bytes"`
	TransferredBytes uint64    `json:"transferred_bytes"`
	CurrentFile      string    `json:"current_file"`
	CreatedAt        uint64    `json:"created_at"`
	UpdatedAt        uint64    `json:"updated_at"`
	Error            string    `json:"error"`
}

func (r cliRecord) toRecord() TransferRecord {
	items := make([]TransferItem, 0, len(r.Items))
	for _, it := range r.Items {
		items = append(items, TransferItem(it))
	}
	src := r.SourcePaths
	if src == nil {
		src = []string{}
	}
	saved := r.SavedPaths
	if saved == nil {
		saved = []string{}
	}
	return TransferRecord{
		ID:               r.ID,
		Direction:        r.Direction,
		Peer:             r.Peer,
		Status:           r.Status,
		Title:            r.Title,
		Items:            items,
		SourcePaths:      src,
		SaveDir:          r.SaveDir,
		SavedPaths:       saved,
		TotalFiles:       r.TotalFiles,
		CompletedFiles:   r.CompletedFiles,
		TotalBytes:       r.TotalBytes,
		TransferredBytes: r.TransferredBytes,
		CurrentFile:      r.CurrentFile,
		CreatedAt:        r.CreatedAt,
		UpdatedAt:        r.UpdatedAt,
		Error:            r.Error,
	}
}

type cliTransferList struct {
	Config    cliConfig   `json:"config"`
	Transfers []cliRecord `json:"transfers"`
}

type cliEvent struct {
	Event            string     `json:"event"`
	ID               string     `json:"id"`
	Transfer         *cliRecord `json:"transfer"`
	TransferredBytes uint64     `json:"transferred_bytes"`
	TotalBytes       uint64     `json:"total_bytes"`
	CompletedFiles   uint64     `json:"completed_files"`
	TotalFiles       uint64     `json:"total_files"`
	CurrentFile      string     `json:"current_file"`
	SpeedBps         uint64     `json:"speed_bps"`
	Error            string     `json:"error"`
}
