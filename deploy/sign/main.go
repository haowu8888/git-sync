// sign 为 GitSync 的发布文件（CLI 二进制、安装包、便携 zip）生成 Ed25519 签名：
//
//	cd deploy/sign && go run . ../../release/*
//
// 在每个文件旁边生成 <file>.sig：Base64 编码的 Ed25519 签名，私钥种子取自环境变量
// GITSYNC_SIGN_KEY（流水线密钥，本机备份在 %USERPROFILE%\.gitsync-signing）。
// 签名内容为 "gitsync-update\n<文件名>\n<小写十六进制 SHA-256>\n"，与 CLI（src/update.rs）
// 和桌面端（app/internal/updates/updates.go）的验签逻辑完全一致。
package main

import (
	"crypto/ed25519"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
)

func main() {
	seed, err := base64.StdEncoding.DecodeString(strings.TrimSpace(os.Getenv("GITSYNC_SIGN_KEY")))
	if err != nil || len(seed) != ed25519.SeedSize {
		fail("GITSYNC_SIGN_KEY 没有设置或不对：发布的文件必须签名，客户端才会自动更新")
	}
	key := ed25519.NewKeyFromSeed(seed)
	files := 0
	for _, path := range os.Args[1:] {
		if strings.HasSuffix(path, ".sig") {
			continue
		}
		f, err := os.Open(path)
		if err != nil {
			fail(err.Error())
		}
		h := sha256.New()
		_, err = io.Copy(h, f)
		_ = f.Close()
		if err != nil {
			fail(err.Error())
		}
		name := filepath.Base(path)
		msg := "gitsync-update\n" + name + "\n" + hex.EncodeToString(h.Sum(nil)) + "\n"
		sig := base64.StdEncoding.EncodeToString(ed25519.Sign(key, []byte(msg)))
		if err := os.WriteFile(path+".sig", []byte(sig+"\n"), 0o644); err != nil {
			fail(err.Error())
		}
		fmt.Printf("已签名 %s\n", name)
		files++
	}
	if files == 0 {
		fail("没有要签名的文件")
	}
}

func fail(msg string) {
	fmt.Fprintln(os.Stderr, msg)
	os.Exit(1)
}
