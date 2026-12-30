package gitsync

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
)

const (
	defaultLogLines = 300
	maxLogLines     = 2000
	maxLogReadBytes = 512 * 1024 // 最多从尾部读取 512 KiB，避免大日志卡顿界面
)

// LogContent 是单个日志文件的尾部内容及元信息。
type LogContent struct {
	Path      string `json:"path"`
	Exists    bool   `json:"exists"`
	Size      int64  `json:"size"`
	UpdatedAt int64  `json:"updatedAt"`
	Truncated bool   `json:"truncated"`
	Content   string `json:"content"`
}

// LogsDir 返回 gitsync 日志目录路径（~/.gitsync/logs）。
func LogsDir() (string, error) {
	dir, err := configDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(dir, "logs"), nil
}

// LogPath 返回指定同步目录的日志路径；folderPath 为空时返回后台服务主日志路径。
func LogPath(folderPath string) (string, error) {
	logsDir, err := LogsDir()
	if err != nil {
		return "", err
	}
	if strings.TrimSpace(folderPath) == "" {
		return filepath.Join(logsDir, "gitsync.log"), nil
	}
	return filepath.Join(logsDir, serviceName(folderPath)+".log"), nil
}

// ReadLog 读取指定目录或后台服务日志的尾部内容；文件尚不存在时正常返回 Exists=false。
func ReadLog(folderPath string, lines int) (LogContent, error) {
	if lines <= 0 {
		lines = defaultLogLines
	} else if lines > maxLogLines {
		lines = maxLogLines
	}
	path, err := LogPath(folderPath)
	if err != nil {
		return LogContent{}, err
	}
	return readLogFile(path, lines)
}

func readLogFile(path string, maxLines int) (LogContent, error) {
	info, err := os.Stat(path)
	if errors.Is(err, os.ErrNotExist) {
		return LogContent{Path: path, Exists: false}, nil
	}
	if err != nil {
		return LogContent{}, fmt.Errorf("读取日志信息失败：%w", err)
	}

	f, err := os.Open(path) //nolint:gosec // 路径由受控的 ~/.gitsync/logs 目录和哈希文件名拼接而成
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return LogContent{Path: path, Exists: false}, nil
		}
		return LogContent{}, fmt.Errorf("打开日志文件失败：%w", err)
	}
	defer f.Close()

	size := info.Size()
	var offset int64
	truncated := false
	if size > maxLogReadBytes {
		offset = size - maxLogReadBytes
		truncated = true
		if _, err := f.Seek(offset, io.SeekStart); err != nil {
			return LogContent{}, fmt.Errorf("定位日志文件失败：%w", err)
		}
	}

	raw, err := io.ReadAll(io.LimitReader(f, maxLogReadBytes+1))
	if err != nil {
		return LogContent{}, fmt.Errorf("读取日志文件失败：%w", err)
	}

	if offset == 0 {
		// Windows 上 gitsync 新建日志时写入 UTF-8 BOM。
		raw = bytes.TrimPrefix(raw, []byte{0xEF, 0xBB, 0xBF})
	} else if idx := bytes.IndexByte(raw, '\n'); idx >= 0 {
		// 丢弃从中间截断的首行，避免出现残缺行或损坏 UTF-8 字符。
		raw = raw[idx+1:]
	}

	text := strings.ReplaceAll(string(raw), "\r\n", "\n")
	text = strings.TrimRight(text, "\n")
	if text != "" {
		all := strings.Split(text, "\n")
		if len(all) > maxLines {
			all = all[len(all)-maxLines:]
			truncated = true
		}
		text = strings.Join(all, "\n")
	}

	return LogContent{
		Path:      path,
		Exists:    true,
		Size:      size,
		UpdatedAt: info.ModTime().Unix(),
		Truncated: truncated,
		Content:   text,
	}, nil
}

// configDir 与 Rust 侧 crate::identity::config_dir 保持一致。
func configDir() (string, error) {
	if dir := os.Getenv("GITSYNC_CONFIG_DIR"); dir != "" {
		return dir, nil
	}
	home, err := os.UserHomeDir()
	if err != nil || home == "" {
		return "", fmt.Errorf("无法定位用户目录：%w", err)
	}
	return filepath.Join(home, ".gitsync"), nil
}

// serviceName 与 Rust 侧 crate::service::service_name 保持完全一致的命名与 FNV-1a 哈希。
func serviceName(repo string) string {
	trimmed := strings.TrimRight(repo, `/\`)
	folder := trimmed
	if idx := strings.LastIndexAny(trimmed, `/\`); idx >= 0 {
		folder = trimmed[idx+1:]
	}

	var b strings.Builder
	count := 0
	for _, r := range folder {
		if count >= 32 {
			break
		}
		count++
		switch {
		case r >= 'A' && r <= 'Z':
			b.WriteRune(r - 'A' + 'a')
		case (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9'):
			b.WriteRune(r)
		default:
			b.WriteByte('-')
		}
	}
	base := strings.Trim(b.String(), "-")
	if base == "" {
		base = "repo"
	}

	var hash uint32 = 0x811c9dc5
	for i := range len(repo) {
		hash ^= uint32(repo[i])
		hash *= 0x01000193
	}
	return fmt.Sprintf("gitsync-%s-%08x", base, hash)
}
