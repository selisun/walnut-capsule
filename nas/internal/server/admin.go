package server

import (
	"encoding/json"
	"log"
	"net"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"hetao-nas/internal/metrics"
)

// AdminDeps 管理页依赖。管理页只挂在飞牛统一网关的 unix socket 上，
// 登录态由网关校验；管理类接口再由 requireAdmin 校验网关转发的管理员身份，
// 只读接口不回显任何密钥（局域网 TCP 端口不暴露本页面）。
type AdminDeps struct {
	Col      *metrics.Collector
	Tok      *TokenStore
	Clients  *ClientRegistry // 与 WS 服务共用：在线电脑端展示、断开与禁用
	Access   *AccessPolicy   // 与数据服务共用：「允许外网连接」开关
	Version  string
	Hostname string
	LogPath  string
	StateDir string // 持久化网卡选择与手动协商速率（iface / netspeed 文件）
	// ServicePort 是实际监听的局域网端口（安装时由用户填写，默认 18765）。
	ServicePort int
	IconPath    string // 管理页品牌图标（app/ui/images/icon_64.png）
	// 电脑端安装器信息（随 fpk 一起下发，供管理页下载）
	SetupPath     string // 安装器文件路径（app/ui/download/hetao-capsule-setup-<版本>.exe）
	ClientVersion string // 安装器版本号
	ClientSize    int64  // 安装器字节数（0 表示缺失）
	ClientSHA256  string // 安装器 SHA256 十六进制
	Start         time.Time
}

type admin struct{ AdminDeps }

// NewAdmin 返回管理页 handler；prefix 为网关前缀（如 /app/hetaocapsule），
// 网关转发时保留完整前缀，这里统一剥离后交给内部路由。
func NewAdmin(prefix string, d AdminDeps) http.Handler {
	a := &admin{d}
	mux := http.NewServeMux()
	mux.HandleFunc("/", a.handleIndex)
	mux.HandleFunc("/api/state", a.handleState)
	mux.HandleFunc("/api/usage", a.handleUsage)
	// 管理类接口要求飞牛网关注入的管理员身份（X-Trim-Isadmin）。
	// 网关只负责登录态与业务权限的区分交给应用（见文档「管理接口需要管理员身份」）。
	mux.HandleFunc("/api/iface", requireAdmin(a.handleIface))
	mux.HandleFunc("/api/netspeed", requireAdmin(a.handleNetSpeed))
	mux.HandleFunc("/api/token", requireAdmin(a.handleTokenPlain))
	mux.HandleFunc("/api/token/reset", requireAdmin(a.handleTokenReset))
	// 客户端管理：查看在线电脑端、断开单条连接、按 IP 禁用/解禁。
	mux.HandleFunc("/api/clients", requireAdmin(a.handleClients))
	mux.HandleFunc("/api/clients/kick", requireAdmin(a.handleClientKick))
	mux.HandleFunc("/api/clients/block", requireAdmin(a.handleClientBlock))
	// 「允许外网连接」开关：局域网直连不受影响，外网/网关入口按此开关放行或拒绝。
	mux.HandleFunc("/api/external", requireAdmin(a.handleExternal))
	mux.HandleFunc("/api/logs", requireAdmin(a.handleLogs))
	// 确权页取回：返回网关转发过来的飞牛会话 Cookie，供浏览器确权页交给电脑端。
	// 仅管理员可读，且只回传白名单 Cookie，不回显其它请求头或密钥。
	mux.HandleFunc("/api/remote", requireAdmin(a.handleRemote))
	mux.HandleFunc("/api/icon", a.handleIcon)
	mux.HandleFunc("/api/download", a.handleDownload)
	return stripPrefix(prefix, securityHeaders(mux))
}

// securityHeaders 给管理页统一加基础安全响应头：
// 禁止内容类型嗅探、不外带 Referer；`/api/` 下的响应一律不缓存（其中含令牌与实时数据）。
func securityHeaders(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		h := w.Header()
		h.Set("X-Content-Type-Options", "nosniff")
		h.Set("Referrer-Policy", "no-referrer")
		// 飞牛桌面以同源 iframe 加载管理页，只允许同源嵌入，禁止第三方站点点击劫持。
		h.Set("X-Frame-Options", "SAMEORIGIN")
		h.Set("Content-Security-Policy", "frame-ancestors 'self'")
		if strings.HasPrefix(r.URL.Path, "/api/") {
			h.Set("Cache-Control", "no-store")
		}
		next.ServeHTTP(w, r)
	})
}

// requireAdmin 校验网关转发的管理员身份；非管理员一律 403。
// 只有只读展示类接口（/、/api/state、/api/usage、图标与安装包）不在此列，且都不含密钥。
//
// 写接口额外要求自定义头 X-Capsule-Csrf: 1 与 JSON 内容类型：
// 浏览器跨站表单无法设置自定义头，跨站 fetch 会被 CORS 预检拦住，避免 CSRF。
// 同时校验管理员头不能重复出现（防止客户端伪造 + 网关注入叠加绕过）。
func requireAdmin(next http.HandlerFunc) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		// 先校验 unix socket 对端 UID：防止本机其它用户进程绕过网关直连 socket。
		// 白名单见 ADMIN_SOCKET_ALLOW_UIDS；未配置时默认只允许 root 与网关 worker（nobody）。
		if !peerAllowed(r.Context()) {
			http.Error(w, "forbidden: peer not allowed", http.StatusForbidden)
			return
		}
		adminVals := r.Header.Values("X-Trim-Isadmin")
		if len(adminVals) != 1 || !strings.EqualFold(strings.TrimSpace(adminVals[0]), "true") {
			log.Printf("admin required denied: path=%s isadmin_count=%d isadmin=%q uid=%q",
				r.URL.Path, len(adminVals), r.Header.Get("X-Trim-Isadmin"), r.Header.Get("X-Trim-Userid"))
			http.Error(w, "forbidden: admin required", http.StatusForbidden)
			return
		}
		if isStateChanging(r.Method) {
			if strings.TrimSpace(r.Header.Get("X-Capsule-Csrf")) != "1" ||
				!strings.HasPrefix(strings.ToLower(strings.TrimSpace(r.Header.Get("Content-Type"))), "application/json") {
				http.Error(w, "forbidden: csrf check failed", http.StatusForbidden)
				return
			}
			if !sameOriginRequest(r) {
				http.Error(w, "forbidden: cross-site request", http.StatusForbidden)
				return
			}
		}
		next(w, r)
	}
}

func isStateChanging(method string) bool {
	switch method {
	case http.MethodGet, http.MethodHead, http.MethodOptions:
		return false
	default:
		return true
	}
}

// sameOriginRequest 拒绝浏览器明确标记的跨站请求与不透明来源；
// 跨站表单/脚本已先被自定义头 + JSON 类型拦截，这里不再依赖可能被网关改写的 Host。
func sameOriginRequest(r *http.Request) bool {
	if strings.EqualFold(strings.TrimSpace(r.Header.Get("Sec-Fetch-Site")), "cross-site") {
		return false
	}
	origin := strings.TrimSpace(r.Header.Get("Origin"))
	if origin == "" {
		origin = strings.TrimSpace(r.Header.Get("Referer"))
	}
	if origin == "null" {
		return false
	}
	if origin == "" {
		return true
	}
	u, err := url.Parse(origin)
	return err == nil && u.Scheme != "" && u.Host != ""
}

// MaskToken 只保留令牌前 4 位，其余打码。用于日志与管理页默认展示，避免明文密钥外泄。
func MaskToken(v string) string {
	if v == "" {
		return ""
	}
	if len(v) <= 4 {
		return "••••"
	}
	return v[:4] + "••••••••"
}

func stripPrefix(prefix string, h http.Handler) http.Handler {
	if prefix == "" {
		return h
	}
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasPrefix(r.URL.Path, prefix) {
			p := strings.TrimPrefix(r.URL.Path, prefix)
			if p == "" {
				p = "/"
			}
			r.URL.Path = p
		}
		h.ServeHTTP(w, r)
	})
}

func (a *admin) handleIndex(w http.ResponseWriter, _ *http.Request) {
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("Cache-Control", "no-store")
	html := indexHTML
	// 品牌图标 URL 带上版本参数：图标自身可长期缓存，升级后 URL 变化即可自动取新图
	// （否则浏览器会按 max-age 继续用旧图标，表现为“换了图标但管理页没变”）
	if v := iconVersion(a.Version); v != "" {
		html = strings.Replace(html, `src="api/icon"`, `src="api/icon?v=`+v+`"`, 1)
	}
	_, _ = w.Write([]byte(html))
}

// iconVersion 只保留 URL 安全字符，避免把环境变量值直接拼进 HTML/URL。
func iconVersion(v string) string {
	return strings.Map(func(r rune) rune {
		switch {
		case r >= '0' && r <= '9', r >= 'A' && r <= 'Z', r >= 'a' && r <= 'z',
			r == '.', r == '-', r == '_':
			return r
		default:
			return -1
		}
	}, v)
}

func (a *admin) handleState(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, map[string]any{
		"hostname":           a.Hostname,
		"version":            a.Version,
		"uptime_sec":         int64(time.Since(a.Start).Seconds()),
		"token_masked":       MaskToken(a.Tok.Get()),    // 完整令牌只经管理员接口 /api/token 下发
		"iface":              a.Col.NetIface(),          // 手动指定（空=自动）
		"iface_effective":    a.Col.NetIfaceEffective(), // 实际生效
		"ifaces":             a.Col.NetIfaces(),
		"net_speeds":         a.Col.NetSpeeds(),         // 手动填写的协商速率（网卡名 → Mbps）
		"speed_effective":    a.Col.NetSpeedEffective(), // 生效网卡的协商速率（0=未知）
		"gpu_status":         a.Col.GPUStatus(),         // 显卡采集状态（正常/驱动未加载/设备未就绪…）
		"collector_running":  a.Col.Running(),           // 采集循环是否正在运行（空闲休眠时为 false）
		"collector_sleeping": a.Col.Sleeping(),          // 无连接空闲休眠中
		"last_sample_sec":    a.Col.LastSampleAgo(),     // 距最近一次采样的秒数（-1=尚未采样）
		"service_port":       a.ServicePort,
		"client_version":     a.ClientVersion,
		"client_size":        a.ClientSize,
		"client_sha256":      a.ClientSHA256,
		"client_available":   a.ClientSize > 0,
		"clients_online":     a.clientsOnline(),
		"allow_external":     a.Access.AllowExternal(),
	})
}

// handleExternal 读取或修改「允许外网连接」开关；修改立即持久化并作用于数据服务。
func (a *admin) handleExternal(w http.ResponseWriter, r *http.Request) {
	switch r.Method {
	case http.MethodGet:
		writeJSON(w, map[string]any{"allow_external": a.Access.AllowExternal()})
	case http.MethodPost:
		if a.Access == nil {
			http.Error(w, "access policy unavailable", http.StatusServiceUnavailable)
			return
		}
		var req struct {
			Allow *bool `json:"allow_external"`
		}
		r.Body = http.MaxBytesReader(w, r.Body, 4096)
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil || req.Allow == nil {
			http.Error(w, "bad json", http.StatusBadRequest)
			return
		}
		if err := a.Access.SetAllowExternal(*req.Allow); err != nil {
			log.Printf("external setting save failed: %v", err)
			http.Error(w, "save failed", http.StatusInternalServerError)
			return
		}
		log.Printf("external connection allowed=%v", *req.Allow)
		writeJSON(w, map[string]any{"ok": true, "allow_external": a.Access.AllowExternal()})
	default:
		w.Header().Set("Allow", "GET, POST")
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
	}
}

// handleTokenPlain 返回完整配对令牌，供管理页「显示/复制」（仅管理员可访问）。
func (a *admin) handleTokenPlain(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, map[string]any{"token": a.Tok.Get()})
}

// remoteCookieNames 是飞牛网关会话所需的白名单 Cookie。
// ost/osrt 是新版 ticket-cookie 登录态的网关会话 Cookie。
var remoteCookieNames = map[string]bool{
	"fnos-token":      true,
	"fnos-long-token": true,
	"ost":             true,
	"osrt":            true,
}

// handleRemote 返回可带回电脑端的网关会话 Cookie（仅 fnos-token / fnos-long-token）。
// 浏览器打开管理页时，网关会把用户 Cookie 一并转发；这里只挑白名单项，避免把其它
// 应用的 Cookie 一并带出。
func safeCookieName(name string) string {
	var b strings.Builder
	for _, c := range name {
		if (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '_' || c == '-' || c == '.' {
			b.WriteRune(c)
		} else {
			b.WriteByte('?')
		}
		if b.Len() >= 40 {
			break
		}
	}
	if b.Len() == 0 {
		return "?"
	}
	return b.String()
}

func (a *admin) handleRemote(w http.ResponseWriter, r *http.Request) {
	var parts []string
	var names []string
	var otherNames []string
	headers := r.Header.Values("Cookie")
	total := 0
	for _, h := range headers {
		for _, kv := range strings.Split(h, ";") {
			if strings.TrimSpace(kv) == "" {
				continue
			}
			total++
			name, val, ok := strings.Cut(strings.TrimSpace(kv), "=")
			name = strings.TrimSpace(name)
			if !ok {
				continue
			}
			if !remoteCookieNames[name] {
				if len(otherNames) < 12 {
					otherNames = append(otherNames, safeCookieName(name))
				}
				continue
			}
			names = append(names, name)
			parts = append(parts, name+"="+strings.TrimSpace(val))
		}
	}
	// 只记录 Cookie 头数量与名称，不记录值，便于确认网关是否转发了会话 Cookie。
	log.Printf("remote cookie headers=%d total=%d names=%v other=%v", len(headers), total, names, otherNames)
	writeJSON(w, map[string]any{"cookie": strings.Join(parts, "; ")})
}

// handleUsage 返回本应用进程自身的 CPU 与内存占用，供管理页顶栏展示。
func (a *admin) handleUsage(w http.ResponseWriter, _ *http.Request) {
	cpu, mem := metrics.SelfUsage()
	writeJSON(w, map[string]any{"cpu_percent": cpu, "mem_bytes": mem})
}

type ifaceReq struct {
	Name string `json:"name"`
}

func (a *admin) handleIface(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	var req ifaceReq
	// 请求体只有一个小 JSON：限制 4KB，避免超大 body 占用内存（NAS 端内存限额 15MB）
	r.Body = http.MaxBytesReader(w, r.Body, 4096)
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		http.Error(w, "bad json", http.StatusBadRequest)
		return
	}
	name := strings.TrimSpace(req.Name)
	// 仅接受已发现的网卡名（或空串=自动），避免写入任意值。
	if name != "" {
		ok := false
		for _, n := range a.Col.NetIfaces() {
			if n == name {
				ok = true
				break
			}
		}
		if !ok {
			http.Error(w, "unknown interface", http.StatusBadRequest)
			return
		}
	}
	a.Col.SetNetIface(name)
	if a.StateDir != "" {
		_ = os.WriteFile(filepath.Join(a.StateDir, "iface"), []byte(name), 0600)
	}
	writeJSON(w, map[string]any{"ok": true, "iface": name})
}

// maxSpeedMbps 手动协商速率上限（400 Gbps），防止写入明显不合理的值。
const maxSpeedMbps = 400_000

type netSpeedReq struct {
	Name string `json:"name"`
	Mbps int    `json:"mbps"`
}

// handleNetSpeed 手动设置某块网卡的协商速率（Mbps）。WiFi 网卡不导出
// /sys/class/net/*/speed，无法自动识别，需管理员按实际链路填写；
// 客户端据此计算网络环占比。mbps=0 表示清除该网卡的手动值、恢复自动读取。
func (a *admin) handleNetSpeed(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	var req netSpeedReq
	r.Body = http.MaxBytesReader(w, r.Body, 4096)
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		http.Error(w, "bad json", http.StatusBadRequest)
		return
	}
	name := strings.TrimSpace(req.Name)
	if name == "" {
		http.Error(w, "interface required", http.StatusBadRequest)
		return
	}
	// 仅接受已发现的网卡名，避免把任意键写进配置文件。
	ok := false
	for _, n := range a.Col.NetIfaces() {
		if n == name {
			ok = true
			break
		}
	}
	if !ok {
		http.Error(w, "unknown interface", http.StatusBadRequest)
		return
	}
	if req.Mbps < 0 || req.Mbps > maxSpeedMbps {
		http.Error(w, "invalid speed", http.StatusBadRequest)
		return
	}
	a.Col.SetNetSpeed(name, req.Mbps)
	if a.StateDir != "" {
		if b, err := json.Marshal(a.Col.NetSpeeds()); err == nil {
			_ = os.WriteFile(filepath.Join(a.StateDir, "netspeed"), b, 0600)
		}
	}
	writeJSON(w, map[string]any{"ok": true, "name": name, "mbps": req.Mbps})
}

func (a *admin) handleTokenReset(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	tok, err := a.Tok.Reset()
	if err != nil {
		http.Error(w, "reset failed: "+err.Error(), http.StatusInternalServerError)
		return
	}
	writeJSON(w, map[string]any{"ok": true, "token": tok})
}

func (a *admin) clientsOnline() int {
	if a.Clients == nil {
		return 0
	}
	return a.Clients.Count()
}

// handleClients 返回在线电脑端与禁用名单（只读；断开/禁用走下面的 POST 接口）。
func (a *admin) handleClients(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	if a.Clients == nil {
		http.Error(w, "clients unavailable", http.StatusInternalServerError)
		return
	}
	active, blocked := a.Clients.Snapshot()
	writeJSON(w, map[string]any{"active": active, "blocked": blocked})
}

type clientKickReq struct {
	ID string `json:"id"`
}

// handleClientKick 断开一条在线连接；客户端会按退避自动重连，适合临时踢下线。
func (a *admin) handleClientKick(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	if a.Clients == nil {
		http.Error(w, "clients unavailable", http.StatusInternalServerError)
		return
	}
	var req clientKickReq
	r.Body = http.MaxBytesReader(w, r.Body, 4096)
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		http.Error(w, "bad json", http.StatusBadRequest)
		return
	}
	id := strings.TrimSpace(req.ID)
	if id == "" {
		http.Error(w, "id required", http.StatusBadRequest)
		return
	}
	kicked := a.Clients.Kick(id)
	writeJSON(w, map[string]any{"ok": true, "kicked": kicked})
}

type clientBlockReq struct {
	IP      string `json:"ip"`
	Blocked bool   `json:"blocked"`
}

// handleClientBlock 按 IP 禁用/解禁电脑端。禁用名单落盘，重启后仍然生效；
// 禁用时立即断开该 IP 的所有在线连接，客户端重连会收到 403 并停止重试。
func (a *admin) handleClientBlock(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	if a.Clients == nil {
		http.Error(w, "clients unavailable", http.StatusInternalServerError)
		return
	}
	var req clientBlockReq
	r.Body = http.MaxBytesReader(w, r.Body, 4096)
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		http.Error(w, "bad json", http.StatusBadRequest)
		return
	}
	p := net.ParseIP(strings.TrimSpace(req.IP))
	if p == nil {
		http.Error(w, "invalid ip", http.StatusBadRequest)
		return
	}
	ip := p.String()
	if err := a.Clients.SetBlocked(ip, req.Blocked); err != nil {
		log.Printf("保存禁用名单失败：%v", err)
		http.Error(w, "save failed", http.StatusInternalServerError)
		return
	}
	kicked := 0
	if req.Blocked {
		kicked = a.Clients.KickIP(ip)
	}
	writeJSON(w, map[string]any{"ok": true, "ip": ip, "blocked": req.Blocked, "kicked": kicked})
}

// maxLogTailBytes 单次最多读日志末尾 256KB：日志会长期累积，
// 整份读入会按文件大小吃内存（NAS 端内存限额 15MB），这里只读尾部。
const maxLogTailBytes = 256 << 10

func (a *admin) handleLogs(w http.ResponseWriter, r *http.Request) {
	n := 200
	if v := r.URL.Query().Get("lines"); v != "" {
		if p, err := strconv.Atoi(v); err == nil && p > 0 && p <= 2000 {
			n = p
		}
	}
	w.Header().Set("Content-Type", "text/plain; charset=utf-8")
	if a.LogPath == "" {
		_, _ = w.Write([]byte("(未配置日志路径)"))
		return
	}
	f, err := os.Open(a.LogPath)
	if err != nil {
		_, _ = w.Write([]byte("(读取日志失败: " + err.Error() + ")"))
		return
	}
	defer f.Close()
	st, err := f.Stat()
	if err != nil {
		_, _ = w.Write([]byte("(读取日志失败: " + err.Error() + ")"))
		return
	}
	size := st.Size()
	start := int64(0)
	if size > maxLogTailBytes {
		start = size - maxLogTailBytes
	}
	buf := make([]byte, size-start)
	if _, err := f.ReadAt(buf, start); err != nil && size > start {
		_, _ = w.Write([]byte("(读取日志失败: " + err.Error() + ")"))
		return
	}
	text := strings.TrimRight(string(buf), "\n")
	lines := strings.Split(text, "\n")
	// 从文件中间截断时，第一行可能不完整，直接丢掉
	if start > 0 && len(lines) > 1 {
		lines = lines[1:]
	}
	if len(lines) > n {
		lines = lines[len(lines)-n:]
	}
	_, _ = w.Write([]byte(strings.Join(lines, "\n")))
}

// handleIcon 返回管理页品牌图标（64x64 PNG）。
func (a *admin) handleIcon(w http.ResponseWriter, _ *http.Request) {
	b, err := os.ReadFile(a.IconPath)
	if err != nil {
		http.NotFound(w, nil)
		return
	}
	w.Header().Set("Content-Type", "image/png")
	// URL 带版本参数（见 handleIndex），同一版本内可长期缓存
	w.Header().Set("Cache-Control", "public, max-age=31536000, immutable")
	_, _ = w.Write(b)
}

// handleDownload 下发电脑端安装器（浏览器直接下载）。
func (a *admin) handleDownload(w http.ResponseWriter, r *http.Request) {
	if a.SetupPath == "" {
		http.NotFound(w, r)
		return
	}
	f, err := os.Open(a.SetupPath)
	if err != nil {
		http.NotFound(w, r)
		return
	}
	defer f.Close()
	st, err := f.Stat()
	if err != nil {
		http.Error(w, "stat failed", http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", "application/octet-stream")
	name := filepath.Base(a.SetupPath)
	w.Header().Set("Content-Disposition", `attachment; filename="`+name+`"`)
	http.ServeContent(w, r, name, st.ModTime(), f)
}
