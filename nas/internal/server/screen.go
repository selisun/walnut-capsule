package server

import (
	"encoding/json"
	"fmt"
	"log"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"syscall"
	"time"
)

// ScreenDeps NAS 端小屏控制依赖。
//
// 与电脑端「写本地 config.toml + 重启本地 hetao-screen 进程」完全同构，
// 只是动作发生在 NAS 上：客户端把设置 POST 过来，这里落盘并重启小屏进程。
type ScreenDeps struct {
	BinaryPath string // {app}/hetao-screen-nas
	ConfigPath string // {app}/screen/config.toml
	ThemeDir   string // {app}/screen/themes
	StateDir   string // {TRIM_PKGVAR}：pid 与日志
}

// Enabled 未随 FPK 部署小屏二进制时（如 x86 平台包）关闭该接口。
func (d ScreenDeps) Enabled() bool {
	if d.BinaryPath == "" || d.ConfigPath == "" {
		return false
	}
	st, err := os.Stat(d.BinaryPath)
	return err == nil && !st.IsDir()
}

type screenConfig struct {
	Theme       string   `json:"theme"`
	Orientation string   `json:"orientation"`
	Flip        string   `json:"flip"`
	RefreshSecs int      `json:"refresh_secs"`
	Brightness  int      `json:"brightness"`
	Visible     []string `json:"visible"`
}

var screenVisibleAllowed = map[string]bool{
	"cpu": true, "memory": true, "gpu": true, "network": true,
	"disk": true, "storage": true, "temp": true, "clock": true,
}

// availableThemes 返回主题目录下已安装的主题 id（= JSON 文件名去扩展名）。
func (d ScreenDeps) availableThemes() []string {
	entries, err := os.ReadDir(d.ThemeDir)
	if err != nil {
		return nil
	}
	out := make([]string, 0, len(entries))
	for _, e := range entries {
		name := e.Name()
		if e.IsDir() || !strings.HasSuffix(name, ".json") {
			continue
		}
		out = append(out, strings.TrimSuffix(name, ".json"))
	}
	sort.Strings(out)
	return out
}

// currentTheme 从现有 config.toml 里取 theme 行；解析失败时返回空串。
func (d ScreenDeps) currentTheme() string {
	b, err := os.ReadFile(d.ConfigPath)
	if err != nil {
		return ""
	}
	for _, line := range strings.Split(string(b), "\n") {
		line = strings.TrimSpace(line)
		if strings.HasPrefix(line, "theme = ") {
			return strings.Trim(strings.TrimPrefix(line, "theme = "), `"`)
		}
	}
	return ""
}

func (s screenConfig) validate(themes []string) error {
	if !contains(themes, s.Theme) {
		return fmt.Errorf("未知主题：%s", s.Theme)
	}
	switch s.Orientation {
	case "portrait", "landscape":
	default:
		return fmt.Errorf("方向非法：%s", s.Orientation)
	}
	switch s.Flip {
	case "normal", "flipped":
	default:
		return fmt.Errorf("翻转非法：%s", s.Flip)
	}
	if s.RefreshSecs < 1 || s.RefreshSecs > 60 {
		return fmt.Errorf("刷新间隔越界：%d", s.RefreshSecs)
	}
	if s.Brightness < 0 || s.Brightness > 100 {
		return fmt.Errorf("亮度越界：%d", s.Brightness)
	}
	if len(s.Visible) == 0 {
		return fmt.Errorf("至少需要显示一项")
	}
	for _, v := range s.Visible {
		if !screenVisibleAllowed[v] {
			return fmt.Errorf("未知显示项：%s", v)
		}
	}
	return nil
}

// renderTOML 生成小屏配置。字段全部经过白名单校验，值里不含引号等特殊字符。
func (s screenConfig) renderTOML() string {
	var b strings.Builder
	b.WriteString("# 由核桃胶囊客户端生成（NAS 端小屏），请勿手改；改客户端设置即可。\n")
	b.WriteString("version = 1\n\n[display]\n")
	fmt.Fprintf(&b, "theme = %q\n", s.Theme)
	fmt.Fprintf(&b, "orientation = %q\n", s.Orientation)
	fmt.Fprintf(&b, "flip = %q\n", s.Flip)
	fmt.Fprintf(&b, "refresh_secs = %d\n", s.RefreshSecs)
	fmt.Fprintf(&b, "brightness = %d\n\n[components]\n", s.Brightness)

	quoted := make([]string, 0, len(s.Visible))
	for _, v := range s.Visible {
		quoted = append(quoted, strconv.Quote(v))
	}
	joined := "[" + strings.Join(quoted, ", ") + "]"
	fmt.Fprintf(&b, "visible = %s\norder = %s\n\n[logging]\nlevel = \"info\"\n", joined, joined)
	return b.String()
}

// writeConfig 原子写入：先写临时文件再 rename，避免小屏进程读到半截内容。
func (d ScreenDeps) writeConfig(text string) error {
	if err := os.MkdirAll(filepath.Dir(d.ConfigPath), 0o755); err != nil {
		return err
	}
	tmp := d.ConfigPath + ".tmp"
	if err := os.WriteFile(tmp, []byte(text), 0o644); err != nil {
		return err
	}
	return os.Rename(tmp, d.ConfigPath)
}

// restart 结束旧进程并按新配置拉起。与电脑端 taskkill + 重新 spawn 对应。
func (d ScreenDeps) restart() error {
	pidPath := filepath.Join(d.StateDir, "hetao-screen-nas.pid")
	if b, err := os.ReadFile(pidPath); err == nil {
		if pid, err := strconv.Atoi(strings.TrimSpace(string(b))); err == nil && pid > 1 {
			_ = syscall.Kill(pid, syscall.SIGTERM)
			for i := 0; i < 20; i++ {
				if err := syscall.Kill(pid, 0); err != nil {
					break // 已退出
				}
				time.Sleep(100 * time.Millisecond)
			}
			_ = syscall.Kill(pid, syscall.SIGKILL)
		}
	}

	logPath := filepath.Join(d.StateDir, "hetao-screen-nas.log")
	logFile, err := os.OpenFile(logPath, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
	if err != nil {
		return err
	}
	defer logFile.Close()

	cmd := exec.Command(d.BinaryPath, "--config", d.ConfigPath)
	cmd.Stdout = logFile
	cmd.Stderr = logFile
	// 独立进程组：主服务重启时不连带杀掉小屏进程
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	if err := cmd.Start(); err != nil {
		return err
	}
	if err := os.WriteFile(pidPath, []byte(strconv.Itoa(cmd.Process.Pid)), 0o644); err != nil {
		log.Printf("screen: 写 pid 失败：%v", err)
	}
	return cmd.Process.Release()
}

// handleScreenConfig GET 返回可用主题与当前值；POST 落盘并重启小屏进程。
func (s *Server) handleScreenConfig(w http.ResponseWriter, r *http.Request) {
	if !s.screen.Enabled() {
		http.Error(w, "screen driver not installed", http.StatusServiceUnavailable)
		return
	}
	switch r.Method {
	case http.MethodGet:
		writeJSON(w, map[string]any{
			"themes":  s.screen.availableThemes(),
			"current": s.screen.currentTheme(),
		})
	case http.MethodPost:
		var c screenConfig
		dec := json.NewDecoder(http.MaxBytesReader(w, r.Body, 4096))
		if err := dec.Decode(&c); err != nil {
			http.Error(w, "invalid json", http.StatusBadRequest)
			return
		}
		if err := c.validate(s.screen.availableThemes()); err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
		if err := s.screen.writeConfig(c.renderTOML()); err != nil {
			log.Printf("screen: 写配置失败：%v", err)
			http.Error(w, "write config failed", http.StatusInternalServerError)
			return
		}
		if err := s.screen.restart(); err != nil {
			log.Printf("screen: 重启失败：%v", err)
			http.Error(w, "restart failed", http.StatusInternalServerError)
			return
		}
		log.Printf("screen: 配置已更新并重启（theme=%s）", c.Theme)
		writeJSON(w, map[string]any{"ok": true, "theme": c.Theme})
	default:
		w.Header().Set("Allow", "GET, POST")
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
	}
}

func contains(list []string, v string) bool {
	for _, item := range list {
		if item == v {
			return true
		}
	}
	return false
}
