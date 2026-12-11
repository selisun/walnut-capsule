package server

import (
	"encoding/json"
	"log"
	"net"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"sync"
	"time"
)

// blockedClientsFile 持久化被禁用的电脑端 IP；重启后仍然生效。
// 放在 TRIM_PKGVAR 状态目录，随应用卸载/升级保留。
const blockedClientsFile = "blocked_clients.json"

// ClientRegistry 登记当前通过配对令牌连接本 NAS 的电脑端，
// 供管理页展示与断开/禁用。只存在内存里的会话，进程重启即清空；
// 禁用名单落盘，避免重启后自动解禁。
type ClientRegistry struct {
	mu       sync.Mutex
	seq      int
	active   map[string]*clientSession
	blocked  map[string]bool
	stateDir string
}

type clientSession struct {
	id          string
	ip          string
	device      string
	version     string
	detail      string
	connectedAt time.Time
	closeOnce   sync.Once
	closeFn     func()
}

// ClientInfo 是管理页展示用的连接快照。
type ClientInfo struct {
	ID           string `json:"id"`
	IP           string `json:"ip"`
	Device       string `json:"device"`
	Version      string `json:"version"`
	Detail       string `json:"detail"`
	ConnectedAt  int64  `json:"connected_at"`
	ConnectedSec int64  `json:"connected_sec"`
}

func NewClientRegistry() *ClientRegistry {
	return &ClientRegistry{
		active:  map[string]*clientSession{},
		blocked: map[string]bool{},
	}
}

// SetStateDir 指定禁用名单的持久化目录，并加载已有名单。
func (r *ClientRegistry) SetStateDir(dir string) {
	r.mu.Lock()
	r.stateDir = dir
	r.mu.Unlock()
	if dir == "" {
		return
	}
	b, err := os.ReadFile(filepath.Join(dir, blockedClientsFile))
	if err != nil {
		return
	}
	var f struct {
		Blocked []string `json:"blocked"`
	}
	if err := json.Unmarshal(b, &f); err != nil {
		log.Printf("解析 %s 失败：%v", blockedClientsFile, err)
		return
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, ip := range f.Blocked {
		if p := net.ParseIP(ip); p != nil {
			r.blocked[p.String()] = true
		}
	}
}

// Register 登记一条新连接，返回会话 ID。closeFn 用于管理员断开时立即关闭连接。
func (r *ClientRegistry) Register(ip string, closeFn func()) string {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.seq++
	id := strconv.Itoa(r.seq)
	r.active[id] = &clientSession{
		id:          id,
		ip:          canonicalIP(ip),
		detail:      "全部指标",
		connectedAt: time.Now(),
		closeFn:     closeFn,
	}
	return id
}

func (r *ClientRegistry) Unregister(id string) {
	r.mu.Lock()
	delete(r.active, id)
	r.mu.Unlock()
}

// SetHello 记录电脑端自报的设备名与版本。旧版客户端不会发 hello，
// 管理页显示为“未知设备”，不影响连接与断开。
func (r *ClientRegistry) SetHello(id, device, version string) {
	device = clip(device, 64)
	version = clip(version, 32)
	r.mu.Lock()
	defer r.mu.Unlock()
	if s := r.active[id]; s != nil {
		if device != "" {
			s.device = device
		}
		if version != "" {
			s.version = version
		}
	}
}

// SetDetail 记录该连接订阅的是全部指标还是精简指标（电脑端折叠/展开）。
func (r *ClientRegistry) SetDetail(id, detail string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if s := r.active[id]; s != nil {
		s.detail = detail
	}
}

// Kick 断开指定会话；客户端通常会按退避自动重连。
func (r *ClientRegistry) Kick(id string) bool {
	r.mu.Lock()
	s := r.active[id]
	r.mu.Unlock()
	if s == nil {
		return false
	}
	s.closeOnce.Do(s.closeFn)
	return true
}

// KickIP 断开某 IP 的全部连接（禁用时使用）。
func (r *ClientRegistry) KickIP(ip string) int {
	ip = canonicalIP(ip)
	r.mu.Lock()
	sessions := make([]*clientSession, 0, 2)
	for _, s := range r.active {
		if s.ip == ip {
			sessions = append(sessions, s)
		}
	}
	r.mu.Unlock()
	for _, s := range sessions {
		s.closeOnce.Do(s.closeFn)
	}
	return len(sessions)
}

// SetBlocked 更新禁用名单并落盘。禁用时调用方应同时 KickIP。
func (r *ClientRegistry) SetBlocked(ip string, blocked bool) error {
	ip = canonicalIP(ip)
	r.mu.Lock()
	defer r.mu.Unlock()
	if blocked {
		r.blocked[ip] = true
	} else {
		delete(r.blocked, ip)
	}
	return r.saveBlockedLocked()
}

func (r *ClientRegistry) IsBlocked(ip string) bool {
	ip = canonicalIP(ip)
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.blocked[ip]
}

// Snapshot 返回在线连接（按连接时间升序）与禁用 IP 列表（按字典序）。
func (r *ClientRegistry) Snapshot() ([]ClientInfo, []string) {
	now := time.Now()
	r.mu.Lock()
	defer r.mu.Unlock()
	active := make([]ClientInfo, 0, len(r.active))
	for _, s := range r.active {
		active = append(active, ClientInfo{
			ID:           s.id,
			IP:           s.ip,
			Device:       s.device,
			Version:      s.version,
			Detail:       s.detail,
			ConnectedAt:  s.connectedAt.Unix(),
			ConnectedSec: int64(now.Sub(s.connectedAt).Seconds()),
		})
	}
	sort.Slice(active, func(i, j int) bool {
		if active[i].ConnectedAt != active[j].ConnectedAt {
			return active[i].ConnectedAt < active[j].ConnectedAt
		}
		return active[i].ID < active[j].ID
	})
	blocked := make([]string, 0, len(r.blocked))
	for ip := range r.blocked {
		blocked = append(blocked, ip)
	}
	sort.Strings(blocked)
	return active, blocked
}

func (r *ClientRegistry) Count() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	return len(r.active)
}

func (r *ClientRegistry) saveBlockedLocked() error {
	if r.stateDir == "" {
		return nil
	}
	blocked := make([]string, 0, len(r.blocked))
	for ip := range r.blocked {
		blocked = append(blocked, ip)
	}
	sort.Strings(blocked)
	data, err := json.Marshal(struct {
		Blocked []string `json:"blocked"`
	}{blocked})
	if err != nil {
		return err
	}
	path := filepath.Join(r.stateDir, blockedClientsFile)
	tmp := path + ".tmp"
	if err := os.WriteFile(tmp, data, 0600); err != nil {
		return err
	}
	return os.Rename(tmp, path)
}

// canonicalIP 统一 IPv4/IPv6 文本形式；无法解析时原样返回（仅用于展示/日志）。
func canonicalIP(ip string) string {
	if p := net.ParseIP(ip); p != nil {
		return p.String()
	}
	return ip
}

// clip 按字符数截断，避免电脑端自报字段过长撑爆管理页。
func clip(s string, max int) string {
	rs := []rune(s)
	if len(rs) <= max {
		return s
	}
	return string(rs[:max])
}
