package server

import (
	"strings"
	"testing"
)

func TestClientRegistryRegisterAndSnapshot(t *testing.T) {
	r := NewClientRegistry()
	closed := 0
	id1 := r.Register("192.168.1.10", func() { closed++ })
	id2 := r.Register("192.168.1.11", func() {})
	r.SetHello(id1, "DESKTOP-A", "0.3.26")
	r.SetDetail(id1, "精简指标")

	if got := r.Count(); got != 2 {
		t.Fatalf("Count() = %d, want 2", got)
	}
	active, blocked := r.Snapshot()
	if len(blocked) != 0 {
		t.Fatalf("blocked = %v, want empty", blocked)
	}
	if len(active) != 2 {
		t.Fatalf("len(active) = %d, want 2", len(active))
	}
	if active[0].ID != id1 || active[1].ID != id2 {
		t.Fatalf("active order = %s,%s, want %s,%s", active[0].ID, active[1].ID, id1, id2)
	}
	if active[0].Device != "DESKTOP-A" || active[0].Version != "0.3.26" || active[0].Detail != "精简指标" {
		t.Fatalf("session 1 = %+v", active[0])
	}
	if active[1].Device != "" || active[1].Version != "" {
		t.Fatalf("旧版客户端不应有设备信息：%+v", active[1])
	}

	if !r.Kick(id1) {
		t.Fatal("Kick(id1) = false, want true")
	}
	if closed != 1 {
		t.Fatalf("closed = %d, want 1", closed)
	}
	// 重复断开不应重复关闭连接
	if !r.Kick(id1) {
		t.Fatal("second Kick(id1) = false, want true")
	}
	if closed != 1 {
		t.Fatalf("closed = %d after second kick, want 1", closed)
	}
	if r.Kick("missing") {
		t.Fatal("Kick(missing) = true, want false")
	}

	r.Unregister(id1)
	if got := r.Count(); got != 1 {
		t.Fatalf("Count() after Unregister = %d, want 1", got)
	}
	if r.Kick(id1) {
		t.Fatal("Kick after Unregister = true, want false")
	}
}

func TestClientRegistryKickIP(t *testing.T) {
	r := NewClientRegistry()
	var closedA, closedB int
	r.Register("10.0.0.5", func() { closedA++ })
	r.Register("10.0.0.5", func() { closedA++ })
	r.Register("10.0.0.6", func() { closedB++ })

	if n := r.KickIP("10.0.0.5"); n != 2 {
		t.Fatalf("KickIP = %d, want 2", n)
	}
	if closedA != 2 {
		t.Fatalf("closedA = %d, want 2", closedA)
	}
	if closedB != 0 {
		t.Fatalf("closedB = %d, want 0（不应影响其他 IP）", closedB)
	}
}

func TestClientRegistryBlockedPersists(t *testing.T) {
	dir := t.TempDir()
	r := NewClientRegistry()
	r.SetStateDir(dir)

	if err := r.SetBlocked("192.168.1.20", true); err != nil {
		t.Fatalf("SetBlocked: %v", err)
	}
	if err := r.SetBlocked("::1", true); err != nil {
		t.Fatalf("SetBlocked v6: %v", err)
	}
	if !r.IsBlocked("192.168.1.20") || !r.IsBlocked("::1") {
		t.Fatal("禁用后 IsBlocked 应为 true")
	}

	// 模拟 NAS 应用重启：从同一状态目录重新加载
	r2 := NewClientRegistry()
	r2.SetStateDir(dir)
	if !r2.IsBlocked("192.168.1.20") {
		t.Fatal("重启后 192.168.1.20 应仍被禁用")
	}
	if !r2.IsBlocked("::1") {
		t.Fatal("重启后 ::1 应仍被禁用")
	}
	_, blocked := r2.Snapshot()
	if len(blocked) != 2 {
		t.Fatalf("blocked = %v, want 2 项", blocked)
	}

	if err := r2.SetBlocked("192.168.1.20", false); err != nil {
		t.Fatalf("解禁: %v", err)
	}
	r3 := NewClientRegistry()
	r3.SetStateDir(dir)
	if r3.IsBlocked("192.168.1.20") {
		t.Fatal("解除禁用后不应再被禁用")
	}
	if !r3.IsBlocked("::1") {
		t.Fatal("其他 IP 的禁用状态应保留")
	}
}

func TestClientRegistrySetHelloClip(t *testing.T) {
	r := NewClientRegistry()
	id := r.Register("192.168.1.30", func() {})
	r.SetHello(id, strings.Repeat("x", 100), strings.Repeat("9", 40))

	active, _ := r.Snapshot()
	if got := len([]rune(active[0].Device)); got != 64 {
		t.Fatalf("device rune len = %d, want 64", got)
	}
	if got := len([]rune(active[0].Version)); got != 32 {
		t.Fatalf("version rune len = %d, want 32", got)
	}
}

func TestClip(t *testing.T) {
	if got := clip("abcdef", 3); got != "abc" {
		t.Fatalf("clip ascii = %q", got)
	}
	if got := clip("中文设备名", 2); got != "中文" {
		t.Fatalf("clip rune = %q", got)
	}
	if got := clip("abc", 3); got != "abc" {
		t.Fatalf("clip exact = %q", got)
	}
}
