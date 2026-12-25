// Package updates 通过自建 Cloudreve 公开分享检查与安装新版（参考 toolbox 更新方案）：
// Flow 流水线构建安装包与便携 zip，用 Ed25519 私钥在旁边生成 .sig 签名文件并上传网盘；
// 应用拉取目录列表比对版本号，下载后校验 Ed25519 签名，再由独立脚本完成替换与重启。
package updates

import (
	"archive/zip"
	"bytes"
	"context"
	"crypto/ed25519"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/egoist/mygo"

	"my-app/internal/settings"
)

// Flow 流水线把最新构建的 gitsync CLI、安装包与便携 zip 上传到 Cloudreve /builds/gitsync，
// 首次运行流水线拿到公开分享码后填入 updateShare（也支持环境变量 GITSYNC_UPDATE_SHARE / GITSYNC_UPDATE_SERVER 覆盖）。
var (
	updateServer = "https://cloudreve.haowu.fun"
	updateShare  = ""

	setupName    = regexp.MustCompile(`(?i)^gitsync-setup-(\d+(?:\.\d+)*)-amd64\.exe$`)
	portableName = regexp.MustCompile(`(?i)^gitsync-(\d+(?:\.\d+)*)-portable\.zip$`)
)

// updateKey 是 Ed25519 公钥，对应 Flow 流水线密钥 GITSYNC_SIGN_KEY（私钥另保存在 %USERPROFILE%\.gitsync-signing）。
var updateKey = ed25519.PublicKey(mustBase64("t+LqE5Y8e11cgjjUUGyMI2oFy5zjgBaZKgZsto/nVpw="))

func mustBase64(s string) []byte {
	b, err := base64.StdEncoding.DecodeString(s)
	if err != nil {
		panic(err)
	}
	return b
}

// updateMessage 构造被签名的消息：带版本号的文件名 + 小写十六进制 SHA-256。
func updateMessage(name string, sum []byte) []byte {
	return []byte("gitsync-update\n" + name + "\n" + hex.EncodeToString(sum) + "\n")
}

// verifyUpdate 校验下载文件的 Ed25519 签名（Base64）。
func verifyUpdate(file, name string, sig []byte) error {
	s, err := base64.StdEncoding.DecodeString(strings.TrimSpace(string(sig)))
	if err != nil || len(s) != ed25519.SignatureSize {
		return errors.New("签名文件不对")
	}
	f, err := os.Open(file)
	if err != nil {
		return err
	}
	defer f.Close()
	h := sha256.New()
	if _, err := io.Copy(h, f); err != nil {
		return err
	}
	if !ed25519.Verify(updateKey, updateMessage(name, h.Sum(nil)), s) {
		return errors.New("签名对不上，文件可能在下载途中被改过，已停止更新")
	}
	return nil
}

// UpdateState 是设置页“更新”分组展示和订阅的状态。
type UpdateState struct {
	Current string `json:"current"`
	Latest  string `json:"latest,omitempty"`
	Newer   bool   `json:"newer"`
	// Portable 表示当前是从便携 zip 运行（覆盖目录），否则为安装包（静默运行安装程序）。
	Portable  bool   `json:"portable"`
	File      string `json:"file,omitempty"`
	Size      int64  `json:"size,omitempty"`
	Published int64  `json:"published,omitempty"` // Unix 毫秒
	Checked   int64  `json:"checked,omitempty"`   // Unix 毫秒
	Checking  bool   `json:"checking"`
	// Installing 为 true 时，Done 表示已下载字节数。
	Installing bool   `json:"installing"`
	Done       int64  `json:"done"`
	Error      string `json:"error,omitempty"`
	AutoCheck  bool   `json:"autoCheck"`
}

// Manager 负责检查网盘上的新版本并执行下载安装。
type Manager struct {
	store    *settings.Store
	onChange func(UpdateState)

	mu    sync.Mutex
	state UpdateState
	path  string // 网盘分享内的文件路径
	sig   string // 对应 .sig 签名文件路径，缺失为空
}

type shareFile struct {
	Type      int       `json:"type"`
	Name      string    `json:"name"`
	Size      int64     `json:"size"`
	Path      string    `json:"path"`
	UpdatedAt time.Time `json:"updated_at"`
}

var updateClient = &http.Client{Timeout: 20 * time.Second}

// New 创建更新管理器。
func New(store *settings.Store, onChange func(UpdateState)) *Manager {
	return &Manager{store: store, onChange: onChange}
}

// State 返回当前已知的更新状态，不访问网络。
func (m *Manager) State() UpdateState {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.state.Current = mygo.App.Version()
	m.state.Portable = portable()
	if m.store != nil {
		m.state.AutoCheck = m.store.Get().AutoCheckUpdate
	}
	return m.state
}

// SetAutoCheck 开关后台自动检查更新。
func (m *Manager) SetAutoCheck(on bool) error {
	if m.store == nil {
		return nil
	}
	next := m.store.Get()
	next.AutoCheckUpdate = on
	if err := m.store.Set(next); err != nil {
		return err
	}
	m.tell()
	return nil
}

// Check 查询 Cloudreve 公开分享中是否有更新的版本。
func (m *Manager) Check() (UpdateState, error) {
	m.mu.Lock()
	if m.state.Checking || m.state.Installing {
		s := m.state
		m.mu.Unlock()
		return s, nil
	}
	m.state.Checking = true
	m.state.Error = ""
	m.mu.Unlock()
	m.tell()

	files, err := listShare()
	m.mu.Lock()
	s := &m.state
	s.Checking = false
	s.Current = mygo.App.Version()
	s.Portable = portable()
	if m.store != nil {
		s.AutoCheck = m.store.Get().AutoCheckUpdate
	}
	s.Checked = time.Now().UnixMilli()
	s.Error = ""
	if err != nil {
		s.Error = err.Error()
	} else if f, v := newest(files, s.Portable); f == nil {
		s.Error = "网盘里没有找到安装包"
	} else {
		s.Latest, s.File, s.Size, s.Published = v, f.Name, f.Size, f.UpdatedAt.UnixMilli()
		s.Newer = s.Current != "" && compareVersions(v, s.Current) > 0
		m.path, m.sig = f.Path, ""
		for _, g := range files {
			if g.Type == 0 && g.Name == f.Name+".sig" {
				m.sig = g.Path
			}
		}
	}
	out := *s
	m.mu.Unlock()
	m.tell()
	if out.Error != "" {
		return out, errors.New(out.Error)
	}
	return out, nil
}

// Install 下载新版本、验签后退出应用，交由外部脚本替换并重启。
func (m *Manager) Install() error {
	m.mu.Lock()
	s := m.state
	if s.Installing {
		m.mu.Unlock()
		return nil
	}
	if !s.Newer || m.path == "" {
		m.mu.Unlock()
		return errors.New("没有可以安装的新版本，先检查更新")
	}
	if m.sig == "" {
		m.mu.Unlock()
		return errors.New("网盘里的新版本没有签名，不能自动安装：请到网盘手动下载")
	}
	m.state.Installing, m.state.Done, m.state.Error = true, 0, ""
	path, sig := m.path, m.sig
	m.mu.Unlock()
	m.tell()

	err := m.install(path, sig, s)
	m.mu.Lock()
	m.state.Installing = false
	if err != nil {
		m.state.Error = err.Error()
	}
	m.mu.Unlock()
	m.tell()
	return err
}

func (m *Manager) install(path, sigPath string, s UpdateState) error {
	exe, err := os.Executable()
	if err != nil {
		return err
	}
	exe, _ = filepath.EvalSymlinks(exe)
	dir, err := os.MkdirTemp("", "gitsync-update-")
	if err != nil {
		return err
	}
	sig, err := downloadSmall(sigPath)
	if err != nil {
		_ = os.RemoveAll(dir)
		return fmt.Errorf("取签名：%w", err)
	}
	link, err := downloadURL(path)
	if err != nil {
		_ = os.RemoveAll(dir)
		return fmt.Errorf("取下载地址：%w", err)
	}
	file := filepath.Join(dir, s.File)
	if err := m.download(link, file, s.Size); err != nil {
		_ = os.RemoveAll(dir)
		return fmt.Errorf("下载：%w", err)
	}
	if err := verifyUpdate(file, s.File, sig); err != nil {
		_ = os.RemoveAll(dir)
		log.Printf("update: %s: %v", s.File, err)
		return err
	}
	src := ""
	if s.Portable {
		src = filepath.Join(dir, "new")
		if err := unzip(file, src); err != nil {
			_ = os.RemoveAll(dir)
			return fmt.Errorf("解压：%w", err)
		}
		if _, err := os.Stat(filepath.Join(src, filepath.Base(exe))); err != nil {
			_ = os.RemoveAll(dir)
			return errors.New("压缩包里没有 " + filepath.Base(exe))
		}
	}
	if err := runUpdater(dir, file, src, exe); err != nil {
		_ = os.RemoveAll(dir)
		return err
	}
	log.Printf("update: %s → %s, quitting", s.Current, s.Latest)
	go mygo.App.Quit()
	return nil
}

func (m *Manager) download(link, file string, size int64) error {
	resp, err := (&http.Client{Timeout: 10 * time.Minute}).Get(link)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return fmt.Errorf("网盘返回 %s", resp.Status)
	}
	f, err := os.Create(file)
	if err != nil {
		return err
	}
	defer f.Close()
	var done int64
	last := time.Now()
	buf := make([]byte, 64<<10)
	for {
		n, rerr := resp.Body.Read(buf)
		if n > 0 {
			if _, err := f.Write(buf[:n]); err != nil {
				return err
			}
			done += int64(n)
			if time.Since(last) > 200*time.Millisecond {
				last = time.Now()
				m.mu.Lock()
				m.state.Done = done
				m.mu.Unlock()
				m.tell()
			}
		}
		if rerr == io.EOF {
			break
		}
		if rerr != nil {
			return rerr
		}
	}
	if size > 0 && done != size {
		return fmt.Errorf("只下载了 %d / %d 字节", done, size)
	}
	return f.Close()
}

// Watch 启动 1 分钟后检查一次，之后在开启自动检查时每 6 小时检查一次。
func (m *Manager) Watch() {
	time.Sleep(time.Minute)
	var last time.Time
	for {
		if m.autoCheckEnabled() && currentShare() != "" && time.Since(last.Round(0)) >= 6*time.Hour {
			last = time.Now()
			if _, err := m.Check(); err != nil {
				log.Println("update:", err)
			}
		}
		time.Sleep(10 * time.Minute)
	}
}

func (m *Manager) autoCheckEnabled() bool {
	return m.store != nil && m.store.Get().AutoCheckUpdate
}

func (m *Manager) tell() {
	if m.onChange != nil {
		m.onChange(m.State())
	}
}

// portable 判断当前是否是从免安装 zip 运行：安装程序会在 exe 同目录留下 Uninstall.exe。
func portable() bool {
	exe, err := os.Executable()
	if err != nil {
		return false
	}
	_, err = os.Stat(filepath.Join(filepath.Dir(exe), "Uninstall.exe"))
	return err != nil
}

func currentServer() string {
	if v := strings.TrimSpace(os.Getenv("GITSYNC_UPDATE_SERVER")); v != "" {
		return strings.TrimRight(v, "/")
	}
	return strings.TrimRight(updateServer, "/")
}

func currentShare() string {
	if v := strings.TrimSpace(os.Getenv("GITSYNC_UPDATE_SHARE")); v != "" {
		return v
	}
	return strings.TrimSpace(updateShare)
}

func listShare() ([]shareFile, error) {
	share := currentShare()
	if share == "" {
		return nil, errors.New("尚未配置更新网盘分享码，请先运行 Flow 流水线获取分享码")
	}
	q := url.Values{"uri": {"cloudreve://" + share + "@share/"}, "page": {"0"}, "page_size": {"100"}}
	var data struct {
		Files []shareFile `json:"files"`
	}
	if err := cloudreve(http.MethodGet, "/api/v4/file?"+q.Encode(), nil, &data); err != nil {
		return nil, err
	}
	return data.Files, nil
}

func downloadURL(path string) (string, error) {
	var data struct {
		URLs []struct {
			URL string `json:"url"`
		} `json:"urls"`
	}
	body := map[string]any{"uris": []string{path}, "download": true}
	if err := cloudreve(http.MethodPost, "/api/v4/file/url", body, &data); err != nil {
		return "", err
	}
	if len(data.URLs) == 0 || data.URLs[0].URL == "" {
		return "", errors.New("网盘没有给出下载地址")
	}
	return data.URLs[0].URL, nil
}

func downloadSmall(path string) ([]byte, error) {
	link, err := downloadURL(path)
	if err != nil {
		return nil, err
	}
	resp, err := updateClient.Get(link)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("网盘返回 %s", resp.Status)
	}
	return io.ReadAll(io.LimitReader(resp.Body, 4<<10))
}

// cloudreve 匿名调用 Cloudreve v4 公开分享 API。
func cloudreve(method, path string, body, out any) error {
	var r io.Reader
	if body != nil {
		b, _ := json.Marshal(body)
		r = bytes.NewReader(b)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, method, currentServer()+path, r)
	if err != nil {
		return err
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	resp, err := updateClient.Do(req)
	if err != nil {
		return fmt.Errorf("连不上网盘：%w", err)
	}
	defer resp.Body.Close()
	var res struct {
		Code int             `json:"code"`
		Msg  string          `json:"msg"`
		Data json.RawMessage `json:"data"`
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, 4<<20)).Decode(&res); err != nil {
		return fmt.Errorf("网盘返回 %s", resp.Status)
	}
	if res.Code != 0 {
		return fmt.Errorf("网盘：%s（%d）", res.Msg, res.Code)
	}
	return json.Unmarshal(res.Data, out)
}

func newest(files []shareFile, isPortable bool) (*shareFile, string) {
	re := setupName
	if isPortable {
		re = portableName
	}
	var best *shareFile
	var bestV string
	for i := range files {
		m := re.FindStringSubmatch(files[i].Name)
		if files[i].Type != 0 || m == nil {
			continue
		}
		if best == nil || compareVersions(m[1], bestV) > 0 {
			best, bestV = &files[i], m[1]
		}
	}
	return best, bestV
}

func compareVersions(a, b string) int {
	as, bs := strings.Split(a, "."), strings.Split(b, ".")
	for i := range max(len(as), len(bs)) {
		var x, y int
		if i < len(as) {
			x, _ = strconv.Atoi(as[i])
		}
		if i < len(bs) {
			y, _ = strconv.Atoi(bs[i])
		}
		if x != y {
			if x < y {
				return -1
			}
			return 1
		}
	}
	return 0
}

func unzip(file, dir string) error {
	z, err := zip.OpenReader(file)
	if err != nil {
		return err
	}
	defer z.Close()
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	for _, f := range z.File {
		name := filepath.Base(f.Name)
		if f.FileInfo().IsDir() || name != f.Name {
			continue
		}
		r, err := f.Open()
		if err != nil {
			return err
		}
		w, err := os.Create(filepath.Join(dir, name))
		if err == nil {
			_, err = io.Copy(w, r)
			if cerr := w.Close(); err == nil {
				err = cerr
			}
		}
		_ = r.Close()
		if err != nil {
			return err
		}
	}
	return nil
}
