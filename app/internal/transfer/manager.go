// Package transfer 管理基于 gitsync CLI 的文件传输：实时进度、暂停/断点续传、
// 历史记录与接收配置，并在收到新文件时弹出桌面通知。
package transfer

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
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

// Manager 持有实时传输状态、活跃发送进程与历史记录，可并发使用。
type Manager struct {
	mu           sync.Mutex
	supported    bool
	config       TransferConfig
	records      []TransferRecord
	lastErr      string
	active       map[string]*activeSend
	receiving    map[string][]receiveSample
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
	m.config = TransferConfig(raw.Config)
	for _, rec := range records {
		if rec.Direction == "receive" && rec.Status == "completed" {
			if m.initialized && !m.seenReceived[rec.ID] {
				newlyReceived = append(newlyReceived, rec)
			}
			m.seenReceived[rec.ID] = true
		}
	}
	m.initialized = true
	m.receiving = measureReceives(m.receiving, records, time.Now())
	m.records = records
	snap := m.snapshotLocked()
	m.mu.Unlock()

	for _, rec := range newlyReceived {
		notifyReceived(rec)
	}
	m.emit(snap)
	return snap, nil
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
	cfg := TransferConfig(raw)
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
	active := make(map[string]context.CancelFunc, len(m.active))
	for id, a := range m.active {
		active[id] = a.cancel
	}
	m.mu.Unlock()
	for id := range active {
		_ = m.Pause(id)
	}
	done := make(chan struct{})
	go func() {
		m.wg.Wait()
		close(done)
	}()
	select {
	case <-done:
	case <-time.After(3 * time.Second):
		for _, cancel := range active {
			cancel()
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
		if rec.Direction == "receive" && rec.Status == "running" {
			rec.SpeedBps = receiveSpeed(m.receiving[rec.ID])
		}
		merged = append(merged, rec)
	}
	slices.SortFunc(merged, func(a, b TransferRecord) int {
		aRun := a.Status == "running" || a.Status == "pausing"
		bRun := b.Status == "running" || b.Status == "pausing"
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
