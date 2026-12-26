package server

import (
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
)

const accessFileName = "allow_external"

// AccessPolicy 是「允许外网连接」开关。默认关闭；配置写入状态目录后可跨重启保留。
type AccessPolicy struct {
	mu       sync.RWMutex
	stateDir string
	allow    bool
	onChange []func(bool)
}

// NewAccessPolicy 从状态目录读取开关（仅明确的 1/true 视为开启，其余安全默认关闭）。
func NewAccessPolicy(stateDir string) *AccessPolicy {
	p := &AccessPolicy{stateDir: stateDir}
	if stateDir == "" {
		return p
	}
	if b, err := os.ReadFile(filepath.Join(stateDir, accessFileName)); err == nil {
		v := strings.ToLower(strings.TrimSpace(string(b)))
		p.allow = v == "1" || v == "true"
	}
	return p
}

// AllowExternal 返回当前是否允许外网连接。
func (p *AccessPolicy) AllowExternal() bool {
	if p == nil {
		return false
	}
	p.mu.RLock()
	defer p.mu.RUnlock()
	return p.allow
}

// SetAllowExternal 持久化并立即切换开关；写盘失败时保持原值不变。
func (p *AccessPolicy) SetAllowExternal(v bool) error {
	p.mu.Lock()
	if p.stateDir != "" {
		path := filepath.Join(p.stateDir, accessFileName)
		val := "0"
		if v {
			val = "1"
		}
		tmp := path + ".tmp"
		if err := os.WriteFile(tmp, []byte(val), 0o600); err != nil {
			p.mu.Unlock()
			return err
		}
		if err := os.Rename(tmp, path); err != nil {
			p.mu.Unlock()
			return err
		}
	}
	p.allow = v
	cbs := append([]func(bool){}, p.onChange...)
	p.mu.Unlock()
	for _, fn := range cbs {
		fn(v)
	}
	return nil
}

// OnChange 注册开关变化回调（在锁外执行）。
func (p *AccessPolicy) OnChange(fn func(bool)) {
	if p == nil || fn == nil {
		return
	}
	p.mu.Lock()
	p.onChange = append(p.onChange, fn)
	p.mu.Unlock()
}

// SourceKind 表示请求经过判定后的网络来源类型。
type SourceKind int

const (
	SourceLAN SourceKind = iota
	SourceExternal
)

func (k SourceKind) String() string {
	if k == SourceLAN {
		return "lan"
	}
	return "external"
}

// classifySource 基于服务端可见的连接事实判定请求来源：
//  1. 来自飞牛统一网关 unix socket（PeerUID 存在）→ 外网入口（官方远程/反代入口）；
//  2. 带代理转发头，或 Host/X-Forwarded-Host 为飞牛远程域名 → 外网入口；
//  3. 主 TCP 服务的对端地址若为私网/回环/链路本地/ULA → 局域网直连；公网或无法解析 → 外网。
//
// 客户端提交的任何 is_external 参数/字段都不参与判断。
func classifySource(r *http.Request) SourceKind {
	if r == nil {
		return SourceExternal
	}
	// 统一网关转发的数据请求都经 unix socket 到达，按外网入口处理。
	if _, ok := PeerUID(r.Context()); ok {
		return SourceExternal
	}
	if hasProxySignals(r) {
		return SourceExternal
	}
	host, _, err := net.SplitHostPort(strings.TrimSpace(r.RemoteAddr))
	if err != nil {
		host = strings.TrimSpace(r.RemoteAddr)
	}
	ip := net.ParseIP(strings.Trim(host, "[]"))
	if ip == nil {
		return SourceExternal
	}
	if isLANIP(ip) {
		return SourceLAN
	}
	return SourceExternal
}

func hasProxySignals(r *http.Request) bool {
	for _, h := range []string{"X-Forwarded-For", "X-Real-IP", "Forwarded", "X-Forwarded-Host"} {
		if strings.TrimSpace(r.Header.Get(h)) != "" {
			return true
		}
	}
	for _, h := range []string{r.Host, r.Header.Get("X-Forwarded-Host")} {
		if isRemoteGatewayHost(h) {
			return true
		}
	}
	return false
}

func isRemoteGatewayHost(h string) bool {
	host := strings.ToLower(hostOnly(h))
	if host == "" {
		return false
	}
	for _, d := range []string{"5ddd.com", "fnnas.net", "fnos.net"} {
		if host == d || strings.HasSuffix(host, "."+d) {
			return true
		}
	}
	return false
}

func isLANIP(ip net.IP) bool {
	if v4 := ip.To4(); v4 != nil {
		ip = v4
	}
	return ip.IsLoopback() || ip.IsPrivate() || ip.IsLinkLocalUnicast() ||
		(len(ip) == net.IPv6len && ip[0]&0xfe == 0xfc) // fc00::/7 ULA
}
