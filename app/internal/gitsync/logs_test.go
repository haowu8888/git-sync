package gitsync

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestServiceNameMatchesRust(t *testing.T) {
	if got := serviceName("D:/ideaApp/jsjd/jsg-machine"); got != "gitsync-jsg-machine-acf9cb89" {
		t.Fatalf("serviceName = %q, want gitsync-jsg-machine-acf9cb89", got)
	}
	if got := serviceName("/Users/me/中文目录"); !strings.HasPrefix(got, "gitsync-repo-") {
		t.Fatalf("serviceName non-ascii = %q", got)
	}
}

func TestReadLogHandlesMissingBOMAndTail(t *testing.T) {
	dir := t.TempDir()
	t.Setenv("GITSYNC_CONFIG_DIR", dir)

	missing, err := ReadLog("", 100)
	if err != nil {
		t.Fatal(err)
	}
	if missing.Exists || missing.Content != "" {
		t.Fatalf("missing log = %+v", missing)
	}

	logsDir := filepath.Join(dir, "logs")
	if err := os.MkdirAll(logsDir, 0o755); err != nil {
		t.Fatal(err)
	}
	logFile := filepath.Join(logsDir, "gitsync.log")
	content := "\xef\xbb\xbfline1\r\nline2\r\nline3\r\nline4\r\n"
	if err := os.WriteFile(logFile, []byte(content), 0o600); err != nil {
		t.Fatal(err)
	}

	got, err := ReadLog("", 2)
	if err != nil {
		t.Fatal(err)
	}
	if !got.Exists || !got.Truncated || got.Content != "line3\nline4" {
		t.Fatalf("ReadLog tail = %+v", got)
	}

	all, err := ReadLog("", 10)
	if err != nil {
		t.Fatal(err)
	}
	if !all.Exists || all.Truncated || all.Content != "line1\nline2\nline3\nline4" {
		t.Fatalf("ReadLog all = %+v", all)
	}
}
