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
	"runtime"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/egoist/mygo"

	"my-app/internal/gitsync"
	"my-app/internal/settings"
)

// Flow 流水线把最新构建的 gitsync CLI、安装包与便携 zip 上传到 Cloudreve /builds/gitsync，
// 支持环境变量 GITSYNC_UPDATE_SHARE / GITSYNC_UPDATE_SERVER 覆盖。
var (
	updateServer = "https://cloudreve.haowu.fun"
	updateShare  = "BWS7"

	setupName    = regexp.MustCompile(`(?i)^gitsync-setup-(\d+(?:\.\d+)*)-amd64\.exe$`)
	portableName = regexp.MustCompile(`(?i)^gitsync-(\d+(?:\.\d+)*)-portable\.zip$`)
	cliWinName   = regexp.MustCompile(`(?i)^gitsync-(\d+(?:\.\d+)*)-windows-x64\.exe$`)
	cliMacName   = regexp.MustCompile(`(?i)^gitsync-(\d+(?:\.\d+)*)-macos-arm64$`)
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
	Current  string `json:"current"`
	Latest   string `json:"latest,omitempty"`
	AppNewer bool   `json:"appNewer"`
	// Newer 为 true 表示应用或命令行/后台服务至少有一项可更新。
	Newer bool `json:"newer"`
	// CLI / 后台服务的当前与最新版本。
	CliCurrent string `json:"cliCurrent,omitempty"`
	CliLatest  string `json:"cliLatest,omitempty"`
	CliNewer   bool   `json:"cliNewer"`
	// Portable 表示当前是从便携 zip 运行（覆盖目录），否则为安装包（静默运行安装程序）。
	Portable  bool   `json:"portable"`
	File      string `json:"file,omitempty"`
	Size      int64  `json:"size,omitempty"`
	Published int64  `json:"published,omitempty"` // Unix 毫秒
	Checked   int64  `json:"checked,omitempty"`   // Unix 毫秒
	Checking  bool   `json:"checking"`
	// Installing 为 true 时，Done 表示已下载字节数，Stage 描述当前阶段。
	Installing bool   `json:"installing"`
	Stage      string `json:"stage,omitempty"`
	Done       int64  `json:"done"`
	Error      string `json:"error,omitempty"`
	AutoCheck  bool   `json:"autoCheck"`
}

// Manager 负责检查网盘上的新版本并执行下载安装（支持同时更新桌面端与 gitsync CLI/后台服务）。
type Manager struct {
	store    *settings.Store
	onChange func(UpdateState)

	mu      sync.Mutex
	state   UpdateState
	path    string // 网盘分享内的桌面端文件路径
	sig     string // 对应 .sig 签名文件路径，缺失为空
	appSize int64
	cliPath string // 网盘分享内的 CLI 文件路径
	cliSig  string // CLI 对应 .sig 签名文件路径
	cliFile string
	cliSize int64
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
	cliCurrent, cliExe := detectLocalCLI()

	m.mu.Lock()
	s := &m.state
	s.Checking = false
	s.Current = mygo.App.Version()
	s.CliCurrent = cliCurrent
	s.Portable = portable()
	if m.store != nil {
		s.AutoCheck = m.store.Get().AutoCheckUpdate
	}
	s.Checked = time.Now().UnixMilli()
	s.Error = ""
	if err != nil {
		s.Error = err.Error()
	} else {
		f, v := newest(files, s.Portable)
		cf, cv := newestCLI(files, runtime.GOOS, runtime.GOARCH)
		if f == nil && cf == nil {
			s.Error = "网盘里没有找到安装包"
		} else {
			if f != nil {
				s.Latest, s.File, s.Published = v, f.Name, f.UpdatedAt.UnixMilli()
				s.AppNewer = s.Current != "" && compareVersions(v, s.Current) > 0
				m.path, m.sig, m.appSize = f.Path, findSig(files, f.Name), f.Size
			} else {
				s.AppNewer = false
				m.path, m.sig, m.appSize = "", "", 0
			}

			if cf != nil && cliExe != "" {
				s.CliLatest = cv
				s.CliNewer = cliCurrent == "" || compareVersions(cv, cliCurrent) > 0
				m.cliPath, m.cliSig, m.cliFile, m.cliSize = cf.Path, findSig(files, cf.Name), cf.Name, cf.Size
				if s.Published == 0 {
					s.Published = cf.UpdatedAt.UnixMilli()
				}
			} else {
				s.CliLatest = cv
				s.CliNewer = false
				m.cliPath, m.cliSig, m.cliFile, m.cliSize = "", "", "", 0
			}

			s.Newer = s.AppNewer || s.CliNewer
			var total int64
			if s.AppNewer {
				total += m.appSize
			}
			if s.CliNewer {
				total += m.cliSize
			}
			s.Size = total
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

// Install 下载新版本、验签后更新命令行/后台服务，并在桌面端也有新版时退出重启安装。
func (m *Manager) Install() error {
	m.mu.Lock()
	s := m.state
	if s.Installing {
		m.mu.Unlock()
		return nil
	}
	if !s.Newer {
		m.mu.Unlock()
		return errors.New("没有可以安装的新版本，先检查更新")
	}
	if s.AppNewer && (m.path == "" || m.sig == "") {
		m.mu.Unlock()
		return errors.New("网盘里的新版本没有签名，不能自动安装：请到网盘手动下载")
	}
	if s.CliNewer && (m.cliPath == "" || m.cliSig == "") {
		m.mu.Unlock()
		return errors.New("网盘里的命令行新版本没有签名，不能自动安装：请到网盘手动下载")
	}
	m.state.Installing, m.state.Done, m.state.Stage, m.state.Error = true, 0, "", ""
	plan := installPlan{
		state:   s,
		appPath: m.path,
		appSig:  m.sig,
		appSize: m.appSize,
		cliPath: m.cliPath,
		cliSig:  m.cliSig,
		cliFile: m.cliFile,
		cliSize: m.cliSize,
	}
	m.mu.Unlock()
	m.tell()

	err := m.install(plan)
	m.mu.Lock()
	m.state.Installing = false
	m.state.Stage = ""
	if err != nil {
		m.state.Error = err.Error()
	}
	m.mu.Unlock()
	m.tell()
	return err
}

type installPlan struct {
	state   UpdateState
	appPath string
	appSig  string
	appSize int64
	cliPath string
	cliSig  string
	cliFile string
	cliSize int64
}

func (m *Manager) install(plan installPlan) error {
	var progressBase int64

	// 先更新 gitsync 命令行与后台服务：这样即使桌面端稍后重启，后台服务也已是最新版本；
	// 如果仅 CLI 有更新，原地完成后无需重启桌面端。
	if plan.state.CliNewer {
		m.setStage("正在下载命令行与后台服务…")
		if err := m.installCLI(plan, progressBase); err != nil {
			return fmt.Errorf("更新命令行/后台服务失败：%w", err)
		}
		progressBase += plan.cliSize
		m.mu.Lock()
		m.state.CliCurrent = plan.state.CliLatest
		m.state.CliNewer = false
		m.state.Newer = m.state.AppNewer
		m.mu.Unlock()
		m.tell()
	}

	if !plan.state.AppNewer {
		return nil
	}

	m.setStage("正在下载桌面应用…")
	exe, err := os.Executable()
	if err != nil {
		return err
	}
	exe, _ = filepath.EvalSymlinks(exe)
	dir, err := os.MkdirTemp("", "gitsync-update-")
	if err != nil {
		return err
	}
	sig, err := downloadSmall(plan.appSig)
	if err != nil {
		_ = os.RemoveAll(dir)
		return fmt.Errorf("取签名：%w", err)
	}
	link, err := downloadURL(plan.appPath)
	if err != nil {
		_ = os.RemoveAll(dir)
		return fmt.Errorf("取下载地址：%w", err)
	}
	file := filepath.Join(dir, plan.state.File)
	if err := m.download(link, file, plan.appSize, progressBase); err != nil {
		_ = os.RemoveAll(dir)
		return fmt.Errorf("下载：%w", err)
	}
	if err := verifyUpdate(file, plan.state.File, sig); err != nil {
		_ = os.RemoveAll(dir)
		log.Printf("update: %s: %v", plan.state.File, err)
		return err
	}
	src := ""
	if plan.state.Portable {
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
	log.Printf("update: %s → %s, quitting", plan.state.Current, plan.state.Latest)
	go mygo.App.Quit()
	return nil
}

func (m *Manager) installCLI(plan installPlan, progressBase int64) error {
	targetExe, err := gitsync.Program()
	if err != nil {
		return errors.New("未找到已安装的 gitsync 程序")
	}
	if resolved, err := filepath.EvalSymlinks(targetExe); err == nil {
		targetExe = resolved
	}

	dir, err := os.MkdirTemp("", "gitsync-cli-update-")
	if err != nil {
		return err
	}
	defer func() { _ = os.RemoveAll(dir) }()

	sig, err := downloadSmall(plan.cliSig)
	if err != nil {
		return fmt.Errorf("取签名：%w", err)
	}
	link, err := downloadURL(plan.cliPath)
	if err != nil {
		return fmt.Errorf("取下载地址：%w", err)
	}
	downloaded := filepath.Join(dir, plan.cliFile)
	if err := m.download(link, downloaded, plan.cliSize, progressBase); err != nil {
		return fmt.Errorf("下载：%w", err)
	}
	if err := verifyUpdate(downloaded, plan.cliFile, sig); err != nil {
		log.Printf("update cli: %s: %v", plan.cliFile, err)
		return err
	}
	if runtime.GOOS != "windows" {
		if err := os.Chmod(downloaded, 0o755); err != nil {
			return err
		}
	}

	// 确认下载的新版程序能够在本机正常运行且版本号一致。
	verOut, err := runHiddenOutput(downloaded, "--version")
	if err != nil {
		return fmt.Errorf("新版本无法在本机运行：%w", err)
	}
	if got := parseVersionOutput(verOut); got != plan.state.CliLatest {
		return fmt.Errorf("新版本自检不匹配（期望 %s，实际 %q）", plan.state.CliLatest, got)
	}

	// 替换前先确认后台服务是否已安装。
	serviceInstalled := isCLIServiceInstalled(targetExe)

	m.setStage("正在替换命令行并重启后台服务…")
	if err := replaceBinary(downloaded, targetExe); err != nil {
		return fmt.Errorf("替换 %s 失败：%w", targetExe, err)
	}
	log.Printf("update cli: %s → %s (%s)", plan.state.CliCurrent, plan.state.CliLatest, targetExe)

	if serviceInstalled {
		if _, err := runHiddenOutput(targetExe, "service", "install"); err != nil {
			return fmt.Errorf("命令行已更新，但后台服务重启失败：%w", err)
		}
		log.Printf("update cli: background service restarted")
	}
	return nil
}

func (m *Manager) setStage(stage string) {
	m.mu.Lock()
	m.state.Stage = stage
	m.mu.Unlock()
	m.tell()
}

func (m *Manager) download(link, file string, size, progressBase int64) error {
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
				m.state.Done = progressBase + done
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
	m.mu.Lock()
	m.state.Done = progressBase + done
	m.mu.Unlock()
	m.tell()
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

func findSig(files []shareFile, name string) string {
	want := name + ".sig"
	for _, g := range files {
		if g.Type == 0 && g.Name == want {
			return g.Path
		}
	}
	return ""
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

func newestCLI(files []shareFile, goos, goarch string) (*shareFile, string) {
	var re *regexp.Regexp
	switch {
	case goos == "windows" && goarch == "amd64":
		re = cliWinName
	case goos == "darwin" && goarch == "arm64":
		re = cliMacName
	default:
		return nil, ""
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

func detectLocalCLI() (version, exe string) {
	exe, err := gitsync.Program()
	if err != nil {
		return "", ""
	}
	out, err := runHiddenOutput(exe, "--version")
	if err != nil {
		return "", exe
	}
	return parseVersionOutput(out), exe
}

func parseVersionOutput(out string) string {
	line := strings.TrimSpace(out)
	if idx := strings.IndexByte(line, '\n'); idx >= 0 {
		line = strings.TrimSpace(line[:idx])
	}
	return strings.TrimSpace(strings.TrimPrefix(line, "gitsync "))
}

func isCLIServiceInstalled(exe string) bool {
	out, err := runHiddenOutput(exe, "info")
	if err != nil {
		return false
	}
	return !strings.Contains(out, "未安装")
}

func runHiddenOutput(exe string, args ...string) (string, error) {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	cmd := gitsync.Command(ctx, exe, args...)
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	if err := cmd.Run(); err != nil {
		msg := gitsync.FormatError(stderr.String())
		if msg != "" {
			return "", errors.New(msg)
		}
		return "", err
	}
	return stdout.String(), nil
}

// replaceBinary 用与 Rust `update::replace` 一致的方式安全替换正在运行的程序：
// 先复制到目标同目录的 .new，Windows 上先把旧程序改名为 .old（被占用时加时间戳），再原子改名。
func replaceBinary(newFile, targetExe string) error {
	staged := targetExe + ".new"
	if err := copyFile(newFile, staged); err != nil {
		return err
	}
	cleanupStaged := true
	defer func() {
		if cleanupStaged {
			_ = os.Remove(staged)
		}
	}()

	if runtime.GOOS == "windows" {
		old := targetExe + ".old"
		if err := os.Remove(old); err != nil && !errors.Is(err, os.ErrNotExist) {
			old = fmt.Sprintf("%s.old.%d", targetExe, time.Now().Unix())
		}
		if err := os.Rename(targetExe, old); err != nil {
			return err
		}
		if err := os.Rename(staged, targetExe); err != nil {
			_ = os.Rename(old, targetExe)
			return err
		}
		cleanupStaged = false
		return nil
	}

	if err := os.Rename(staged, targetExe); err != nil {
		return err
	}
	cleanupStaged = false
	return nil
}

func copyFile(src, dst string) error {
	in, err := os.Open(src)
	if err != nil {
		return err
	}
	defer in.Close()
	mode := os.FileMode(0o755)
	if info, err := in.Stat(); err == nil {
		mode = info.Mode() | 0o111
	}
	out, err := os.OpenFile(dst, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, mode)
	if err != nil {
		return err
	}
	_, err = io.Copy(out, in)
	if cerr := out.Close(); err == nil {
		err = cerr
	}
	return err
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
