package metrics

import (
	"os"
	"path/filepath"
	"testing"
	"time"
)

func waitFor(t *testing.T, timeout time.Duration, cond func() bool) bool {
	t.Helper()
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		if cond() {
			return true
		}
		time.Sleep(5 * time.Millisecond)
	}
	return cond()
}

func TestCollectorIdleSleepAndWake(t *testing.T) {
	root := t.TempDir()
	proc := filepath.Join(root, "proc")
	sys := filepath.Join(root, "sys")
	for _, dir := range []string{proc, sys} {
		if err := os.MkdirAll(dir, 0o755); err != nil {
			t.Fatal(err)
		}
	}
	t.Setenv("HOST_PROC", proc)
	t.Setenv("HOST_SYS", sys)
	t.Setenv("HOST_ROOT", filepath.Join(root, "hostroot"))

	c := NewCollector("")
	c.idleGrace = 50 * time.Millisecond
	c.Run()

	// 启动后无连接：不发采样循环，直接处于空闲休眠
	if c.Running() || !c.Sleeping() {
		t.Fatalf("启动后应处于空闲休眠：running=%v sleeping=%v", c.Running(), c.Sleeping())
	}
	if c.LastSampleAgo() != -1 {
		t.Fatalf("休眠时不应已有采样：last=%d", c.LastSampleAgo())
	}

	// 首个连接：同步采一轮并唤醒
	c.Acquire()
	if !c.Running() || c.Sleeping() {
		t.Fatalf("Acquire 后应唤醒：running=%v sleeping=%v", c.Running(), c.Sleeping())
	}
	if c.LastSampleAgo() < 0 {
		t.Fatalf("唤醒时应同步完成首采")
	}

	// 多个持有者：只释放一个不会休眠
	c.Acquire()
	c.Release()
	time.Sleep(120 * time.Millisecond)
	if !c.Running() {
		t.Fatalf("仍有活跃连接时不应休眠")
	}

	// 全部释放：宽限期后进入休眠
	c.Release()
	if !waitFor(t, 2*time.Second, func() bool { return c.Sleeping() && !c.Running() }) {
		t.Fatalf("全部释放后应进入空闲休眠：running=%v sleeping=%v", c.Running(), c.Sleeping())
	}

	// 休眠后再次连接：立即唤醒并重新采样
	before := c.lastSample.Load()
	c.Acquire()
	if !c.Running() || c.Sleeping() {
		t.Fatalf("再次 Acquire 应唤醒")
	}
	if c.lastSample.Load() < before {
		t.Fatalf("唤醒后应重新采样")
	}
	c.Release()

	// 宽限期内重新 Acquire：取消休眠，不误睡
	time.Sleep(10 * time.Millisecond)
	c.Acquire()
	time.Sleep(120 * time.Millisecond)
	if !c.Running() {
		t.Fatalf("宽限期内重新 Acquire 不应休眠")
	}
	c.Release()
	if !waitFor(t, 2*time.Second, func() bool { return c.Sleeping() }) {
		t.Fatalf("最终应回到空闲休眠")
	}
}
