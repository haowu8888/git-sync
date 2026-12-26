package transfer

import (
	"testing"
)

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
