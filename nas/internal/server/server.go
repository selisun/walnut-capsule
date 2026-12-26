package server

import (
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/json"
	"fmt"
	"log"
	"net"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/gorilla/websocket"

	"hetao-nas/internal/metrics"
)

const (
	wsMaxConns   = 64
	wsPongWait   = 60 * time.Second
	wsPingPeriod = 45 * time.Second
	wsWriteWait  = 5 * time.Second
)

type Server struct {
	col      *metrics.Collector
	tok      *TokenStore
	screen   ScreenDeps
	upgrader websocket.Upgrader
	conns    int32
	clients  *ClientRegistry

	access   *AccessPolicy
	extMu    sync.Mutex
	extConns map[*websocket.Conn]struct{}

	// wsTicketKey 用于签发短时 WebSocket 票据，避免长期配对令牌出现在 URL/代理日志。
	wsTicketKey []byte
}

// SetAccessPolicy 注入共享的外网连接开关；关闭时立即断开已建立的外网连接。
func (s *Server) SetAccessPolicy(p *AccessPolicy) {
	if p == nil {
		p = NewAccessPolicy("")
	}
	s.access = p
	p.OnChange(func(allow bool) {
		if !allow {
			s.closeExternalConns()
		}
	})
}

func (s *Server) accessPolicy() *AccessPolicy {
	if s.access == nil {
		return nil
	}
	return s.access
}

func (s *Server) closeExternalConns() {
	s.extMu.Lock()
	conns := make([]*websocket.Conn, 0, len(s.extConns))
	for c := range s.extConns {
		conns = append(conns, c)
	}
	s.extMu.Unlock()
	for _, c := range conns {
		_ = c.WriteControl(websocket.CloseMessage,
			websocket.FormatCloseMessage(websocket.ClosePolicyViolation, "external connection disabled"),
			time.Now().Add(time.Second))
		_ = c.Close()
	}
}

func (s *Server) trackExternalConn(c *websocket.Conn, external bool) func() {
	if !external {
		return func() {}
	}
	s.extMu.Lock()
	if s.extConns == nil {
		s.extConns = map[*websocket.Conn]struct{}{}
	}
	s.extConns[c] = struct{}{}
	s.extMu.Unlock()
	return func() {
		s.extMu.Lock()
		delete(s.extConns, c)
		s.extMu.Unlock()
	}
}

func New(col *metrics.Collector, tok *TokenStore, screen ScreenDeps) *Server {
	key := make([]byte, 32)
	if _, err := rand.Read(key); err != nil {
		// 极端情况下退回进程内随机种子，至少不共享固定密钥
		copy(key, []byte(fmt.Sprintf("%d-%d", time.Now().UnixNano(), len(key))))
	}
	return &Server{
		col:         col,
		tok:         tok,
		screen:      screen,
		clients:     NewClientRegistry(),
		wsTicketKey: key,
		upgrader: websocket.Upgrader{
			ReadBufferSize:  1024,
			WriteBufferSize: 4096,
			// 桌面客户端不带 Origin（放行）；浏览器跨源 WS 只允许同源/网关转发来源。
			CheckOrigin: func(r *http.Request) bool {
				origin := r.Header.Get("Origin")
				if origin == "" {
					return true
				}
				u, err := url.Parse(origin)
				if err != nil {
					return false
				}
				if strings.EqualFold(u.Host, r.Host) {
					return true
				}
				// 经飞牛统一网关转发时 Host 可能被改写（带端口/不带端口不一致），
				// 比较主机名并参考 X-Forwarded-Host；WS 本身仍校验配对令牌。
				oh := u.Hostname()
				if oh != "" && (strings.EqualFold(oh, hostOnly(r.Host)) || strings.EqualFold(oh, hostOnly(r.Header.Get("X-Forwarded-Host")))) {
					return true
				}
				// 管理页经本机 unix socket 网关接入时，对端 UID 已核验、网关已完成登录鉴权。
				return peerAllowed(r.Context())
			},
		},
	}
}

// hostOnly 去掉端口，返回小写主机名；用于比较被代理改写后的 Host。
func hostOnly(h string) string {
	h = strings.TrimSpace(h)
	if h == "" {
		return ""
	}
	if host, _, err := net.SplitHostPort(h); err == nil {
		return host
	}
	return strings.Trim(h, "[]")
}

// Clients 暴露连接登记表，供管理页展示与断开/禁用（与 WS 服务共用同一份状态）。
func (s *Server) Clients() *ClientRegistry { return s.clients }

func (s *Server) Handler() http.Handler {
	mux := http.NewServeMux()
	// 对外 API 一律要求配对令牌：不允许任何免鉴权访问（含健康检查）。
	mux.HandleFunc("/health", s.accessGuard(s.auth(s.handleHealth)))
	mux.HandleFunc("/metrics", s.accessGuard(s.auth(s.handleMetricsAwake)))
	// NAS 端小屏设置：与电脑端「写配置 + 重启进程」同构，供客户端下发。
	mux.HandleFunc("/screen/config", s.accessGuard(s.auth(s.handleScreenConfig)))
	mux.HandleFunc("/ws-ticket", s.accessGuard(s.auth(s.handleWSTicket)))
	mux.HandleFunc("/ws", s.accessGuard(s.handleWS))
	return mux
}

// accessGuard 在服务端执行「允许外网连接」权限：局域网直连始终放行，
// 外网/网关转发入口仅在开关开启时放行。来源无法可靠判定时按外网处理。
func (s *Server) accessGuard(next http.HandlerFunc) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		if classifySource(r) == SourceExternal && !s.accessPolicy().AllowExternal() {
			log.Printf("access denied: path=%s source=external", r.URL.Path)
			http.Error(w, "external connection disabled", http.StatusForbidden)
			return
		}
		next(w, r)
	}
}

// auth 要求配对令牌：X-Capsule-Token、Authorization: Bearer 或旧版 ?token=。
// 令牌仅在局域网链路使用，常量时间比较避免时序侧信道。
func (s *Server) auth(next http.HandlerFunc) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		if !s.validToken(r) {
			w.Header().Set("WWW-Authenticate", `Bearer realm="hetao-nas"`)
			http.Error(w, "unauthorized", http.StatusUnauthorized)
			return
		}
		next(w, r)
	}
}

func (s *Server) validToken(r *http.Request) bool {
	token := s.tok.Get()
	if token == "" {
		return false // 未配置令牌一律拒绝（正常不会发生，main 保证令牌非空）
	}
	provided := tokenFromRequest(r)
	return subtle.ConstantTimeCompare([]byte(provided), []byte(token)) == 1
}

// tokenFromRequest 优先读取自定义头 X-Capsule-Token（不进入 URL/代理日志），
// 兼容 Authorization: Bearer 与旧版 ?token=。
func tokenFromRequest(r *http.Request) string {
	if h := strings.TrimSpace(r.Header.Get("X-Capsule-Token")); h != "" {
		return h
	}
	if h := r.Header.Get("Authorization"); strings.HasPrefix(h, "Bearer ") {
		return strings.TrimSpace(strings.TrimPrefix(h, "Bearer "))
	}
	return r.URL.Query().Get("token")
}

// handleWSTicket 用已认证请求换取 60 秒有效的一次性 WebSocket 票据。
func (s *Server) handleWSTicket(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	token := s.tok.Get()
	if token == "" {
		http.Error(w, "unauthorized", http.StatusUnauthorized)
		return
	}
	exp := time.Now().Add(60 * time.Second).Unix()
	ticket := s.signWSTicket(token, exp)
	writeJSON(w, map[string]any{"ticket": ticket, "expires": exp})
}

func (s *Server) signWSTicket(token string, exp int64) string {
	mac := hmac.New(sha256.New, s.wsTicketKey)
	mac.Write([]byte(strconv.FormatInt(exp, 10)))
	mac.Write([]byte{0})
	mac.Write([]byte(token))
	return fmt.Sprintf("%d.%x", exp, mac.Sum(nil))
}

func (s *Server) validWSTicket(ticket, token string) bool {
	parts := strings.SplitN(ticket, ".", 2)
	if len(parts) != 2 || token == "" {
		return false
	}
	exp, err := strconv.ParseInt(parts[0], 10, 64)
	if err != nil || time.Now().Unix() > exp {
		return false
	}
	want := s.signWSTicket(token, exp)
	return subtle.ConstantTimeCompare([]byte(ticket), []byte(want)) == 1
}

func (s *Server) handleHealth(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, map[string]any{"status": "ok", "timestamp": time.Now().UnixMilli()})
}

func (s *Server) handleMetrics(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, s.col.Snapshot())
}

// handleMetricsAwake 会在请求期间唤醒采集器（空闲休眠时同步首采），结束后释放。
func (s *Server) handleMetricsAwake(w http.ResponseWriter, r *http.Request) {
	s.col.Acquire()
	defer s.col.Release()
	s.handleMetrics(w, r)
}

func writeJSON(w http.ResponseWriter, v any) {
	w.Header().Set("Content-Type", "application/json")
	if err := json.NewEncoder(w).Encode(v); err != nil {
		log.Printf("write json: %v", err)
	}
}

// ---- WebSocket 订阅推送 ----

type subscribeMsg struct {
	Type     string   `json:"type"`
	Metrics  []string `json:"metrics"`
	Interval int      `json:"interval"` // 毫秒
	// hello：新版电脑端自报设备名与版本，便于管理页识别；旧版不发送。
	Device  string `json:"device"`
	Version string `json:"version"`
}

// subscription 单连接订阅状态，readPump 写、writePump 读。
type subscription struct {
	mu       sync.Mutex
	prefixes map[string]bool // nil = 全量
	interval time.Duration
	changed  chan struct{}
}

func newSubscription() *subscription {
	return &subscription{interval: time.Second, changed: make(chan struct{}, 1)}
}

func (sub *subscription) update(m subscribeMsg) {
	sub.mu.Lock()
	if len(m.Metrics) == 0 {
		sub.prefixes = nil
	} else {
		sub.prefixes = map[string]bool{}
		for _, k := range m.Metrics {
			if p, ok := metricPrefix(k); ok {
				sub.prefixes[p] = true
			}
		}
	}
	if m.Interval >= 200 && m.Interval <= 60000 {
		sub.interval = time.Duration(m.Interval) * time.Millisecond
	}
	sub.mu.Unlock()
	select {
	case sub.changed <- struct{}{}:
	default:
	}
}

func (sub *subscription) get() (map[string]bool, time.Duration) {
	sub.mu.Lock()
	defer sub.mu.Unlock()
	return sub.prefixes, sub.interval
}

// metricPrefix 将 "cpu.usage" 这类键映射到快照分区。
func metricPrefix(key string) (string, bool) {
	head, _, _ := strings.Cut(key, ".")
	switch head {
	case "cpu", "gpu", "mem", "disk", "net":
		return head, true
	default:
		return "", false
	}
}

func (s *Server) handleWS(w http.ResponseWriter, r *http.Request) {
	// WS 支持 X-Capsule-Token / Bearer 头，以及浏览器经 /ws-ticket 换取的短时票据；
	// 兼容旧版 ?token=。校验失败直接 401，不升级、不暴露内部状态。
	// 注意：令牌为空时也必须拒绝（否则空 token 与空明文相等会误判为通过）。
	// 令牌与变更通道同锁取样：Reset 发生在两次取样之间时不会再漏踢旧会话。
	token, tokenChanged := s.tok.Snapshot()
	authorized := false
	if ticket := strings.TrimSpace(r.URL.Query().Get("ticket")); ticket != "" {
		authorized = s.validWSTicket(ticket, token)
	} else {
		provided := tokenFromRequest(r)
		authorized = token != "" &&
			subtle.ConstantTimeCompare([]byte(provided), []byte(token)) == 1
	}
	if !authorized {
		http.Error(w, "unauthorized", http.StatusUnauthorized)
		return
	}
	// 被管理员禁用的电脑端直接拒绝；403 会让新版客户端进入“认证失败”并停止重连。
	ip := remoteIP(r)
	if _, ok := PeerUID(r.Context()); ok {
		log.Printf("ws: 网关转发连接，客户端 IP=%s", ip)
	}
	if s.clients.IsBlocked(ip) {
		log.Printf("ws: 拒绝已禁用的电脑端 %s", ip)
		http.Error(w, "blocked by admin", http.StatusForbidden)
		return
	}
	// 连接上限：每连接 2 goroutine + 读/写缓冲，15MB 限额下不能无限接。
	if atomic.AddInt32(&s.conns, 1) > wsMaxConns {
		atomic.AddInt32(&s.conns, -1)
		http.Error(w, "too many connections", http.StatusServiceUnavailable)
		return
	}
	defer atomic.AddInt32(&s.conns, -1)
	s.col.Acquire()
	defer s.col.Release()
	conn, err := s.upgrader.Upgrade(w, r, nil)
	if err != nil {
		log.Printf("ws upgrade: %v", err)
		return
	}
	defer conn.Close()
	defer s.trackExternalConn(conn, classifySource(r) == SourceExternal)()

	// 登记在线电脑端；管理员断开时通过 closeFn 立即关闭连接。
	id := s.clients.Register(ip, func() {
		_ = conn.WriteControl(websocket.CloseMessage,
			websocket.FormatCloseMessage(websocket.ClosePolicyViolation, "kicked by admin"),
			time.Now().Add(time.Second))
		_ = conn.Close()
	})
	defer s.clients.Unregister(id)

	sub := newSubscription()
	done := make(chan struct{})

	go s.wsWritePump(conn, sub, done, tokenChanged)
	s.wsReadPump(conn, sub, done, id)
}

func (s *Server) wsReadPump(conn *websocket.Conn, sub *subscription, done chan<- struct{}, id string) {
	defer close(done)
	conn.SetReadLimit(4096)
	// 心跳：客户端每 45 秒收到 ping 并自动回 pong；60 秒没 pong 视为半开连接。
	_ = conn.SetReadDeadline(time.Now().Add(wsPongWait))
	conn.SetPongHandler(func(string) error {
		_ = conn.SetReadDeadline(time.Now().Add(wsPongWait))
		return nil
	})
	for {
		var m subscribeMsg
		if err := conn.ReadJSON(&m); err != nil {
			return // 对端关闭、超时或协议错误
		}
		switch m.Type {
		case "subscribe":
			sub.update(m)
			detail := "全部指标"
			if len(m.Metrics) > 0 {
				detail = "精简指标"
			}
			s.clients.SetDetail(id, detail)
		case "hello":
			s.clients.SetHello(id, m.Device, m.Version)
		}
	}
}

func (s *Server) wsWritePump(conn *websocket.Conn, sub *subscription, done <-chan struct{}, tokenChanged <-chan struct{}) {
	_, interval := sub.get()
	t := time.NewTicker(interval)
	defer t.Stop()
	ping := time.NewTicker(wsPingPeriod)
	defer ping.Stop()
	// 令牌重置时立即断开本连接：WS 只在握手时校验令牌，不主动踢会一直收推送。
	// 客户端随后重连会拿到 401，进入“令牌错误”并停止重连。
	for {
		select {
		case <-done:
			return
		case <-tokenChanged:
			log.Printf("ws: 令牌已重置，断开旧会话")
			_ = conn.WriteControl(websocket.CloseMessage,
				websocket.FormatCloseMessage(websocket.ClosePolicyViolation, "token rotated"),
				time.Now().Add(time.Second))
			_ = conn.Close() // 让阻塞在 ReadJSON 的 readPump 立即返回
			return
		case <-sub.changed:
			_, interval = sub.get()
			t.Reset(interval)
		case <-ping.C:
			if err := conn.WriteControl(websocket.PingMessage, nil, time.Now().Add(wsWriteWait)); err != nil {
				_ = conn.Close() // 写失败必须关连接，否则 readPump 永远阻塞
				return
			}
		case <-t.C:
			prefixes, _ := sub.get()
			snap := s.col.Snapshot()
			payload := buildPayload(&snap, prefixes)
			conn.SetWriteDeadline(time.Now().Add(wsWriteWait))
			if err := conn.WriteJSON(payload); err != nil {
				_ = conn.Close() // 让阻塞在 ReadJSON 的 readPump 立即返回
				return
			}
		}
	}
}

// buildPayload 按订阅前缀裁剪快照；prefixes 为 nil 时返回全量。
func buildPayload(snap *metrics.Snapshot, prefixes map[string]bool) map[string]any {
	out := map[string]any{"timestamp": snap.Timestamp, "hostname": snap.Hostname}
	full := prefixes == nil
	if full || prefixes["cpu"] {
		out["cpu"] = snap.CPU
	}
	if full || prefixes["gpu"] {
		out["gpus"] = snap.GPUs
	}
	if full || prefixes["mem"] {
		out["memory"] = snap.Memory
	}
	if full || prefixes["disk"] {
		out["disks"] = snap.Disks
		out["volumes"] = snap.Volumes
	}
	if full || prefixes["net"] {
		out["network"] = snap.Network
		out["traffic"] = snap.Traffic
	}
	return out
}

// remoteIP 取连接对端 IP；解析失败时原样返回。
// 经飞牛统一网关（本机 unix socket 转发）时对端是网关自身，真实客户端 IP 在网关注入的
// X-Forwarded-For / X-Real-IP 里；仅对白名单网关对端采信，局域网直连不读这两个头以免被伪造。
func remoteIP(r *http.Request) string {
	if _, ok := PeerUID(r.Context()); ok && peerAllowed(r.Context()) {
		if ip := forwardedIP(r); ip != "" {
			return ip
		}
	}
	host, _, err := net.SplitHostPort(r.RemoteAddr)
	if err != nil {
		return r.RemoteAddr
	}
	return host
}

// forwardedIP 从 X-Forwarded-For 取最右侧合法 IP（网关追加的真实对端地址），
// 不采信客户端可伪造的最左侧值；没有 XFF 时回退 X-Real-IP。
func forwardedIP(r *http.Request) string {
	if xff := r.Header.Get("X-Forwarded-For"); xff != "" {
		parts := strings.Split(xff, ",")
		for i := len(parts) - 1; i >= 0; i-- {
			if p := net.ParseIP(strings.TrimSpace(parts[i])); p != nil {
				return p.String()
			}
		}
	}
	if xr := strings.TrimSpace(r.Header.Get("X-Real-IP")); xr != "" {
		if p := net.ParseIP(xr); p != nil {
			return p.String()
		}
	}
	return ""
}
