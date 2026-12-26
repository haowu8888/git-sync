package transfer

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"slices"
	"strings"
	"time"

	"my-app/internal/gitsync"
)

type activeSend struct {
	stdin  io.WriteCloser
	cancel context.CancelFunc
	record TransferRecord
}

type process struct {
	cmd    *exec.Cmd
	stderr bytes.Buffer
	stdout io.ReadCloser
	active *activeSend
}

func launch(program string, args []string) (*process, error) {
	ctx, cancel := context.WithCancel(context.Background())
	cmd := gitsync.Command(ctx, program, args...)
	stdin, err := cmd.StdinPipe()
	if err != nil {
		cancel()
		return nil, err
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		_ = stdin.Close()
		cancel()
		return nil, err
	}
	proc := &process{cmd: cmd, stdout: stdout, active: &activeSend{stdin: stdin, cancel: cancel}}
	cmd.Stderr = &proc.stderr
	if err := cmd.Start(); err != nil {
		cancel()
		return nil, fmt.Errorf("启动文件传输失败：%w", err)
	}
	return proc, nil
}

// Send 启动一个发送任务（支持多文件、文件夹及指定 resumeID 断点续传）。
func (m *Manager) Send(ctx context.Context, req SendRequest) (string, error) {
	peer, paths, resumeID := req.Peer, req.Paths, req.ResumeID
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

	if m.sending(req) {
		return "", errors.New("这批文件正在发送或暂停中")
	}
	proc, err := launch(program, args)
	if err != nil {
		return "", err
	}
	started := make(chan startResult, 1)
	m.wg.Add(1)
	go m.watchSend(proc, started)
	select {
	case res := <-started:
		return res.id, res.err
	case <-ctx.Done():
		return "", ctx.Err()
	}
}

// SendRequest 描述一次新发送或断点续传。
type SendRequest struct {
	Peer     string
	Paths    []string
	ResumeID string
}

func (m *Manager) sending(req SendRequest) bool {
	m.mu.Lock()
	defer m.mu.Unlock()
	for id, a := range m.active {
		if id == req.ResumeID || (a.record.Peer == req.Peer && slices.Equal(a.record.SourcePaths, req.Paths)) {
			return true
		}
	}
	return false
}

type startResult struct {
	id  string
	err error
}

func (m *Manager) watchSend(proc *process, started chan<- startResult) {
	defer m.wg.Done()
	defer proc.active.cancel()
	decoder := json.NewDecoder(proc.stdout)
	var streamErr error
	var id string
	for {
		var ev cliEvent
		err := decoder.Decode(&ev)
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			streamErr = fmt.Errorf("读取传输进度失败：%w", err)
			proc.active.cancel()
			break
		}
		if ev.Event == "start" && ev.Transfer != nil {
			id = ev.Transfer.ID
			m.register(proc.active, ev.Transfer.toRecord())
			started <- startResult{id: id}
			continue
		}
		if ev.Event == "error" {
			streamErr = errors.New(ev.Error)
		}
		m.updateSend(proc.active, ev)
	}
	err := proc.cmd.Wait()
	if streamErr == nil {
		streamErr = processError(proc.stderr.String(), err)
	}
	if id == "" {
		started <- startResult{err: streamErr}
		return
	}
	// 正常结束事件已移除该进程。仅为缺少结束事件的异常退出补记错误。
	m.updateSend(proc.active, cliEvent{Event: "error", ID: id, Error: streamErr.Error()})
}

func processError(stderr string, err error) error {
	if msg := gitsync.FormatError(stderr); msg != "" {
		return errors.New(msg)
	}
	if err != nil {
		return err
	}
	return errors.New("传输进程未返回结束状态")
}

func (m *Manager) register(act *activeSend, rec TransferRecord) {
	m.mu.Lock()
	act.record = rec
	m.active[rec.ID] = act
	snap := m.snapshotLocked()
	m.mu.Unlock()
	m.emit(snap)
}

func (m *Manager) updateSend(act *activeSend, ev cliEvent) {
	m.mu.Lock()
	id := act.record.ID
	if m.active[id] != act {
		m.mu.Unlock()
		return
	}
	switch ev.Event {
	case "preparing":
		act.record.Stage = ev.Stage
	case "progress":
		act.record = progress(act.record, ev)
	case "paused", "done":
		if ev.Transfer != nil {
			m.upsertRecordLocked(ev.Transfer.toRecord())
			delete(m.active, id)
		}
	case "error":
		rec := act.record
		rec.Status, rec.Error = "failed", ev.Error
		rec.CurrentFile, rec.Stage, rec.SpeedBps = "", "", 0
		rec.UpdatedAt = uint64(time.Now().Unix())
		m.upsertRecordLocked(rec)
		delete(m.active, id)
	}
	snap := m.snapshotLocked()
	m.mu.Unlock()
	m.emit(snap)
}

func progress(rec TransferRecord, ev cliEvent) TransferRecord {
	rec.Stage = ""
	rec.TransferredBytes = ev.TransferredBytes
	rec.TotalBytes = ev.TotalBytes
	rec.CompletedFiles = ev.CompletedFiles
	rec.TotalFiles = ev.TotalFiles
	rec.CurrentFile = ev.CurrentFile
	rec.SpeedBps = ev.SpeedBps
	rec.UpdatedAt = uint64(time.Now().Unix())
	return rec
}

// Pause 只关闭一次输入管道，收到 CLI 的最终事件后再允许续传。
func (m *Manager) Pause(id string) error {
	m.mu.Lock()
	act := m.active[id]
	if act == nil || act.record.Status == "pausing" {
		m.mu.Unlock()
		return nil
	}
	if err := act.stdin.Close(); err != nil && !errors.Is(err, os.ErrClosed) {
		m.mu.Unlock()
		return fmt.Errorf("通知发送进程暂停失败：%w", err)
	}
	act.record.Status = "pausing"
	snap := m.snapshotLocked()
	m.mu.Unlock()
	m.emit(snap)
	return nil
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
	return m.Send(ctx, SendRequest{Peer: target.Peer, Paths: target.SourcePaths, ResumeID: target.ID})
}
