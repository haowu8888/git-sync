package updates

import (
	"crypto/ed25519"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"os"
	"path/filepath"
	"testing"
)

func TestNewestMatchesKindAndVersion(t *testing.T) {
	files := []shareFile{
		{Type: 0, Name: "gitsync-0.7.99-windows-x64.exe", Path: "p0"},
		{Type: 0, Name: "gitsync-setup-0.2.9-amd64.exe", Path: "p1"},
		{Type: 0, Name: "gitsync-setup-0.2.10-amd64.exe", Path: "p2"},
		{Type: 0, Name: "GitSync-0.2.10-portable.zip", Path: "p3"},
		{Type: 0, Name: "GitSync-0.2.2-portable.zip", Path: "p4"},
	}

	gotSetup, vSetup := newest(files, false)
	if gotSetup == nil || vSetup != "0.2.10" || gotSetup.Path != "p2" {
		t.Fatalf("setup = %+v %q", gotSetup, vSetup)
	}
	gotPortable, vPortable := newest(files, true)
	if gotPortable == nil || vPortable != "0.2.10" || gotPortable.Path != "p3" {
		t.Fatalf("portable = %+v %q", gotPortable, vPortable)
	}
}

func TestVerifyUpdate(t *testing.T) {
	pub, priv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	oldKey := updateKey
	updateKey = pub
	t.Cleanup(func() { updateKey = oldKey })

	dir := t.TempDir()
	name := "gitsync-setup-0.2.10-amd64.exe"
	file := filepath.Join(dir, name)
	payload := []byte("installer bytes")
	if err := os.WriteFile(file, payload, 0o644); err != nil {
		t.Fatal(err)
	}
	sum := sha256.Sum256(payload)
	sig := base64.StdEncoding.EncodeToString(ed25519.Sign(priv, updateMessage(name, sum[:])))

	if err := verifyUpdate(file, name, []byte(sig+"\n")); err != nil {
		t.Fatalf("合法签名应通过: %v", err)
	}
	if err := verifyUpdate(file, "other.exe", []byte(sig)); err == nil {
		t.Fatal("文件名不一致应拒绝")
	}
	if err := os.WriteFile(file, []byte("tampered"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := verifyUpdate(file, name, []byte(sig)); err == nil {
		t.Fatal("篡改文件应拒绝")
	}
}

func TestNewestCLIAndVersionParsing(t *testing.T) {
	files := []shareFile{
		{Type: 0, Name: "gitsync-setup-0.2.9-amd64.exe", Path: "p1"},
		{Type: 0, Name: "gitsync-0.8.3-windows-x64.exe", Path: "c3"},
		{Type: 0, Name: "gitsync-0.8.10-windows-x64.exe", Path: "c10"},
		{Type: 0, Name: "gitsync-0.8.10-macos-arm64", Path: "m10"},
	}
	gotWin, vWin := newestCLI(files, "windows", "amd64")
	if gotWin == nil || vWin != "0.8.10" || gotWin.Path != "c10" {
		t.Fatalf("win cli = %+v %q", gotWin, vWin)
	}
	gotMac, vMac := newestCLI(files, "darwin", "arm64")
	if gotMac == nil || vMac != "0.8.10" || gotMac.Path != "m10" {
		t.Fatalf("mac cli = %+v %q", gotMac, vMac)
	}
	if got := parseVersionOutput("gitsync 0.8.10\r\n"); got != "0.8.10" {
		t.Fatalf("parseVersionOutput = %q", got)
	}
}

func TestReplaceBinarySwapsContent(t *testing.T) {
	dir := t.TempDir()
	target := filepath.Join(dir, "gitsync.exe")
	staged := filepath.Join(dir, "downloaded.exe")
	if err := os.WriteFile(target, []byte("old-bin"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(staged, []byte("new-bin"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := replaceBinary(staged, target); err != nil {
		t.Fatal(err)
	}
	got, err := os.ReadFile(target)
	if err != nil {
		t.Fatal(err)
	}
	if string(got) != "new-bin" {
		t.Fatalf("replaced content = %q, want %q", got, "new-bin")
	}
}
