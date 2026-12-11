package server

import (
	"crypto/subtle"
	"encoding/json"
	"log"
	"net"
	"net/http"
	"net/url"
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
}

func New(col *metrics.Collector, tok *TokenStore, screen ScreenDeps) *Server {
	return &Server{
		col:     col,
		tok:     tok,
		screen:  screen,
		clients: NewClientRegistry(),
		upgrader: websocket.Upgrader{
			ReadBufferSize:  1024,
			WriteBufferSize: 4096,
			// 桌面客户端不带 Origin（放行）；浏览器跨源 WS 只允许同源。
			CheckOrigin: func(r *http.Request) bool {
				origin := r.Header.Get("Origin")
				if origin == "" {
					return true
				}
				u, err := url.Parse(origin)
				return err == nil && strings.EqualFold(u.Host, r.Host)
			},
		},
	}
}

// Clients 暴露连接登记表，供管理页展示与断开/禁用（与 WS 服务共用同一份状态）。
func (s *Server) Clients() *ClientRegistry { return s.clients }

func (s *Server) Handler() http.Handler {
	mux := http.NewServeMux()
	// 对外 API 一律要求配对令牌：不允许任何免鉴权访问（含健康检查）。
	mux.HandleFunc("/health", s.auth(s.handleHealth))
	mux.HandleFunc("/metrics", s.auth(s.handleMetrics))
	// NAS 端小屏设置：与电脑端「写配置 + 重启进程」同构，供客户端下发。
	mux.HandleFunc("/screen/config", s.auth(s.handleScreenConfig))
	mux.HandleFunc("/ws", s.handleWS)
	return mux
}

// auth 要求配对令牌：Authorization: Bearer <token> 或 ?token=<token>。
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
	provided := r.URL.Query().Get("token")
	if h := r.Header.Get("Authorization"); strings.HasPrefix(h, "Bearer ") {
		provided = strings.TrimPrefix(h, "Bearer ")
	}
	return subtle.ConstantTimeCompare([]byte(provided), []byte(token)) == 1
}

func (s *Server) handleHealth(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, map[string]any{"status": "ok", "timestamp": time.Now().UnixMilli()})
}

func (s *Server) handleMetrics(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, s.col.Snapshot())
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
	// WS 子协议难以携带标准鉴权头，统一用 ?token=<配对令牌>；
	// 校验失败直接 401，不升级、不暴露任何内部状态。
	// 注意：令牌为空时也必须拒绝（否则空 token 与空明文相等会误判为通过）。
	// 令牌与变更通道同锁取样：Reset 发生在两次取样之间时不会再漏踢旧会话。
	token, tokenChanged := s.tok.Snapshot()
	if token == "" || subtle.ConstantTimeCompare([]byte(r.URL.Query().Get("token")), []byte(token)) != 1 {
		http.Error(w, "unauthorized", http.StatusUnauthorized)
		return
	}
	// 被管理员禁用的电脑端直接拒绝；403 会让新版客户端进入“认证失败”并停止重连。
	ip := remoteIP(r)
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
	conn, err := s.upgrader.Upgrade(w, r, nil)
	if err != nil {
		log.Printf("ws upgrade: %v", err)
		return
	}
	defer conn.Close()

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

// remoteIP 取局域网连接的对端 IP；解析失败时原样返回。
func remoteIP(r *http.Request) string {
	host, _, err := net.SplitHostPort(r.RemoteAddr)
	if err != nil {
		return r.RemoteAddr
	}
	return host
}
