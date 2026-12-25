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
