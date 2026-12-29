package transfer

import (
	"os"
	"sync"
	"testing"
	"time"
)

func TestReceiveSpeedUsesElapsedTimeAndResets(t *testing.T) {
	mgr := New(nil)
	now := time.Unix(100, 0)
	record := TransferRecord{ID: "in", Direction: "receive", Status: "running"}
	check := func(after time.Duration, bytes, want uint64) {
		t.Helper()
		now = now.Add(after)
		record.TransferredBytes = bytes
		mgr.records = []TransferRecord{record}
		mgr.receiving = measureReceives(mgr.receiving, mgr.records, now)
		if got := mgr.State().Transfers[0].SpeedBps; got != want {
			t.Fatalf("speed at %v: got %d, want %d", now, got, want)
		}
	}
	check(0, 0, 0)
	check(time.Second, 8000, 0) // 接收端恢复断点
	record.CurrentFile = "a"
	check(time.Second, 9000, 0)
	check(1500*time.Millisecond, 12000, 2000)
	check(1500*time.Millisecond, 12000, 1000)
	check(receiveWindow, 12000, 0)
	check(time.Second, 100, 0)
	check(time.Second, 500, 400)
	record.Status = "paused"
	check(time.Second, 500, 0)
	record.Status = "running"
	check(time.Second, 6000, 0)
	check(time.Second, 7000, 1000)
	record.Status = "completed"
	check(time.Second, 7000, 0)
	if len(mgr.receiving) != 0 {
		t.Fatal("completed receive still has samples")
	}
}

func TestPauseOnceWhileProgressArrives(t *testing.T) {
	reader, writer, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	defer reader.Close()
	mgr := New(nil)
	act := &activeSend{stdin: writer}
	mgr.register(act, TransferRecord{ID: "live", Direction: "send", Status: "running"})
	mgr.updateSend(act, cliEvent{Event: "preparing", ID: "live", Stage: "等待接收端确认清单和断点"})
	if mgr.State().Transfers[0].Stage == "" {
		t.Fatal("missing preparation stage")
	}
	var clicks sync.WaitGroup
	for range 8 {
		clicks.Add(1)
		go func() {
			defer clicks.Done()
			if err := mgr.Pause("live"); err != nil {
				t.Error(err)
			}
		}()
	}
	clicks.Wait()
	mgr.updateSend(act, cliEvent{Event: "progress", ID: "live", TransferredBytes: 42})
	got := mgr.State().Transfers[0]
	if got.Status != "pausing" || got.TransferredBytes != 42 || got.Stage != "" {
		t.Fatalf("during pause: %+v", got)
	}
	mgr.updateSend(act, cliEvent{Event: "paused", Transfer: &cliRecord{ID: "live", Direction: "send", Status: "paused", TransferredBytes: 42}})
	if got := mgr.State().Transfers[0]; got.Status != "paused" || got.Error != "" {
		t.Fatalf("after pause: %+v", got)
	}
}

func TestOldProcessCannotRemoveResumedTransfer(t *testing.T) {
	mgr := New(nil)
	old, current := &activeSend{}, &activeSend{}
	record := TransferRecord{ID: "live", Direction: "send", Status: "running"}
	mgr.register(old, record)
	mgr.updateSend(old, cliEvent{Event: "paused", Transfer: &cliRecord{ID: "live", Direction: "send", Status: "paused"}})
	mgr.register(current, record)
	mgr.updateSend(old, cliEvent{Event: "error", Error: "old process exited"})
	if got := mgr.State().Transfers[0]; got.Status != "running" || got.Error != "" {
		t.Fatalf("resumed transfer: %+v", got)
	}
}

func TestSnapshotMergesActiveAndSortsRunningFirst(t *testing.T) {
	mgr := New(nil)
	mgr.records = []TransferRecord{
		{
			ID:        "old",
			Direction: "receive",
			Status:    "completed",
			UpdatedAt: 200,
		},
		{
			ID:               "live",
			Direction:        "send",
			Status:           "running",
			TransferredBytes: 100,
			UpdatedAt:        150,
		},
	}
	mgr.active["live"] = &activeSend{
		record: TransferRecord{
			ID:               "live",
			Direction:        "send",
			Status:           "running",
			TransferredBytes: 500,
			SpeedBps:         1024,
			UpdatedAt:        160,
		},
	}

	snap := mgr.State()
	if len(snap.Transfers) != 2 {
		t.Fatalf("len(Transfers) = %d, want 2", len(snap.Transfers))
	}
	if snap.Transfers[0].ID != "live" || snap.Transfers[0].TransferredBytes != 500 || snap.Transfers[0].SpeedBps != 1024 {
		t.Fatalf("first transfer = %+v", snap.Transfers[0])
	}
	if snap.Transfers[1].ID != "old" {
		t.Fatalf("second transfer = %+v", snap.Transfers[1])
	}
}

func TestCliRecordToRecordInitializesSlices(t *testing.T) {
	rec := (cliRecord{
		ID:        "abc",
		Direction: "receive",
		Status:    "completed",
	}).toRecord()
	if rec.Items == nil || rec.SourcePaths == nil || rec.SavedPaths == nil {
		t.Fatalf("expected non-nil slices, got %+v", rec)
	}
}
