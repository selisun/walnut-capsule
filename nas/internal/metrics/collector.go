package metrics

import (
	"log"
	"os"
	"runtime/debug"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

const (
	fastInterval       = 1 * time.Second  // cpu/内存/盘速率/网络
	gpuInterval        = 3 * time.Second  // nvidia-smi（规格 2~5s）
	diskStatusInterval = 45 * time.Second // hdparm -C（规格 30~60s）
	defaultIdleGrace   = 30 * time.Second // 最后一个连接断开后，延迟多久进入空闲休眠
)

// Collector 调度各采样器并聚合快照。
// 路径经 HOST_PROC / HOST_SYS 环境变量注入，容器内挂宿主机 /proc、/sys。
type Collector struct {
	cpu      *cpuSampler
	mem      *memSampler
	disk     *diskSampler
	gpu      *gpuSampler
	net      *netSampler
	traffic  *trafficStore
	hostname string

	started    atomic.Int64 // 服务启动的 Unix 秒；0=未启动
	lastSample atomic.Int64 // 最近一次快速采样完成的 Unix 秒；0=尚未采样

	// 空闲休眠：无连接时停止采样循环并归还内存，有新连接时同步采一轮后恢复。
	stateMu   sync.Mutex
	active    int // 持有采集器的连接/请求数
	awake     bool
	idleTimer *time.Timer
	idleGen   int
	stopCh    chan struct{}
	loopDone  chan struct{}
	idleGrace time.Duration
}

func NewCollector(stateDir string) *Collector {
	proc := getenvOr("HOST_PROC", "/proc")
	sys := getenvOr("HOST_SYS", "/sys")
	root := getenvOr("HOST_ROOT", "") // 宿主机根在容器内的挂载点（/host/root），用于还原宿主路径
	traffic := newTrafficStore(stateDir)
	c := &Collector{
		cpu:       newCPUSampler(proc, sys),
		mem:       newMemSampler(proc),
		disk:      newDiskSampler(proc, sys, root),
		gpu:       newGPUSampler(sys),
		net:       newNetSampler(proc, sys, traffic),
		traffic:   traffic,
		hostname:  readHostname(proc),
		idleGrace: defaultIdleGrace,
	}
	// 启动时打一次温度源探测结果，便于用户报「CPU 温度不显示」时凭日志定位
	c.cpu.logTempSources()
	return c
}

// readHostname 取宿主机名：优先读挂载进来的宿主机 procfs
// （容器内 /host/proc/sys/kernel/hostname），回退当前 UTS 名
// （compose 配置 uts: host 后，UTS 名就是宿主机名）。
// 主机名运行期不变，启动时读一次即可。
func readHostname(proc string) string {
	if b, err := os.ReadFile(proc + "/sys/kernel/hostname"); err == nil {
		if h := strings.TrimSpace(string(b)); h != "" {
			return h
		}
	} else {
		log.Printf("read %s/sys/kernel/hostname: %v（改用 UTS 主机名）", proc, err)
	}
	if h, err := os.Hostname(); err == nil {
		h = strings.TrimSpace(h)
		if h != "" {
			return h
		}
	}
	return ""
}

// Run 标记采集服务启动（不阻塞）；采样循环在首个连接 Acquire 时才真正启动，
// 无连接时保持空闲休眠，不占用 CPU。
func (c *Collector) Run() {
	log.Printf("host: %q", c.hostname)
	c.started.Store(time.Now().Unix())
	log.Printf("空闲休眠已启用：无连接超过 %s 后暂停采集，收到连接自动恢复", c.idleGrace)
}

// Acquire 登记一个活跃连接/请求。首个持有者会立即同步采一轮并启动采样循环；
// 若正处于空闲休眠则在此处被唤醒。必须与 Release 成对调用。
func (c *Collector) Acquire() {
	c.stateMu.Lock()
	defer c.stateMu.Unlock()
	c.active++
	c.idleGen++
	if c.idleTimer != nil {
		c.idleTimer.Stop()
		c.idleTimer = nil
	}
	if !c.awake {
		c.startLocked()
	}
}

// Release 释放一个活跃连接/请求；归零后经 idleGrace 宽限期进入空闲休眠。
func (c *Collector) Release() {
	c.stateMu.Lock()
	defer c.stateMu.Unlock()
	if c.active <= 0 {
		return
	}
	c.active--
	if c.active > 0 || !c.awake || c.idleTimer != nil {
		return
	}
	gen := c.idleGen
	c.idleTimer = time.AfterFunc(c.idleGrace, func() { c.onIdle(gen) })
}

func (c *Collector) startLocked() {
	log.Printf("检测到连接，启动采集")
	c.awake = true
	// 恢复时立即同步采一轮，保证首个快照不是休眠前的旧数据。
	c.cpu.sample()
	c.mem.sample()
	c.disk.sampleRates()
	c.net.sample()
	c.gpu.sample()
	c.lastSample.Store(time.Now().Unix())
	go c.disk.sampleStatus()
	c.disk.sampleCapacity()

	stop := make(chan struct{})
	done := make(chan struct{})
	c.stopCh, c.loopDone = stop, done
	go c.runLoops(stop, done)
}

func (c *Collector) runLoops(stop <-chan struct{}, done chan<- struct{}) {
	defer close(done)
	fast := time.NewTicker(fastInterval)
	defer fast.Stop()
	gpu := time.NewTicker(gpuInterval)
	defer gpu.Stop()
	disk := time.NewTicker(diskStatusInterval)
	defer disk.Stop()
	for {
		select {
		case <-stop:
			return
		case <-fast.C:
			c.cpu.sample()
			c.mem.sample()
			c.disk.sampleRates()
			c.net.sample()
			c.lastSample.Store(time.Now().Unix())
		case <-gpu.C:
			c.gpu.sample()
		case <-disk.C:
			c.disk.sampleStatus()
			c.disk.sampleCapacity()
		}
	}
}

func (c *Collector) onIdle(gen int) {
	c.stateMu.Lock()
	defer c.stateMu.Unlock()
	if gen != c.idleGen || c.active > 0 || !c.awake {
		return // 休眠前已有新连接唤醒
	}
	c.idleTimer = nil
	close(c.stopCh)
	<-c.loopDone
	c.stopCh, c.loopDone = nil, nil
	c.awake = false
	log.Printf("无连接，暂停采集进入空闲休眠")
	debug.FreeOSMemory()
}

// Snapshot 聚合当前各采样器的最新值。
func (c *Collector) Snapshot() Snapshot {
	usage, temp := c.cpu.snapshot()
	l1, l5, l15, hasLoad, l30 := c.cpu.loadSnapshot()
	memUsage, memUsed, memTotal, memCache, memFree := c.mem.snapshot()
	cpu := CPU{Usage: usage, Temp: temp, Vendor: c.cpu.vendorName()}
	if hasLoad {
		cpu.Load1, cpu.Load5, cpu.Load15 = &l1, &l5, &l15
		cpu.Load30 = l30
	}
	return Snapshot{
		Timestamp: time.Now().UnixMilli(),
		Hostname:  c.hostname,
		CPU:       cpu,
		Memory: Memory{
			Usage: memUsage,
			Used:  memUsed,
			Total: memTotal,
			Cache: memCache,
			Free:  memFree,
		},
		Disks:   c.disk.snapshot(),
		Volumes: c.disk.snapshotVolumes(),
		GPUs:    c.gpu.snapshot(),
		Network: c.net.snapshot(),
		Traffic: c.traffic.snapshot(),
	}
}

// Hostname 返回宿主机名（启动时读取一次）。
func (c *Collector) Hostname() string { return c.hostname }

// GPUStatus 返回显卡采集状态短文案（管理页展示，说明为什么没有显卡数据）。
func (c *Collector) GPUStatus() string { return c.gpu.Status() }

// Running 返回采集循环当前是否在运行（空闲休眠时为 false）。
func (c *Collector) Running() bool {
	c.stateMu.Lock()
	defer c.stateMu.Unlock()
	return c.awake
}

// Sleeping 返回是否已启动但处于空闲休眠（无连接、采样循环已暂停）。
func (c *Collector) Sleeping() bool {
	c.stateMu.Lock()
	defer c.stateMu.Unlock()
	return c.started.Load() > 0 && !c.awake
}

// LastSampleAgo 返回距离最近一次快速采样完成的秒数；尚未采样返回 -1。
func (c *Collector) LastSampleAgo() int64 {
	t := c.lastSample.Load()
	if t == 0 {
		return -1
	}
	return int64(time.Since(time.Unix(t, 0)).Seconds())
}

// SetNetIface 运行时切换手动指定网卡（空串恢复自动选择）。
func (c *Collector) SetNetIface(name string) { c.net.setTarget(name) }

// NetIfaces 返回可用网卡名列表（供管理页下拉）。
func (c *Collector) NetIfaces() []string { return c.net.availableIfaces() }

// NetIface 返回当前手动指定的网卡（空串为自动）。
func (c *Collector) NetIface() string { return c.net.currentTarget() }

// NetIfaceEffective 返回当前实际生效的网卡（含自动选择结果）。
func (c *Collector) NetIfaceEffective() string { return c.net.effectiveTarget() }

// SetNetSpeed 手动设置网卡协商速率（Mbps）；mbps<=0 表示清除手动值、恢复自动读取。
// WiFi 网卡不导出 sysfs speed，需由管理页手动填写。
func (c *Collector) SetNetSpeed(name string, mbps int) { c.net.setSpeed(name, mbps) }

// NetSpeeds 返回手动设置的协商速率表（网卡名 → Mbps）。
func (c *Collector) NetSpeeds() map[string]int { return c.net.speedsSnapshot() }

// NetSpeedEffective 返回当前生效网卡的协商速率（Mbps，手动值优先）。
func (c *Collector) NetSpeedEffective() int { return c.net.effectiveSpeed() }

func getenvOr(key, def string) string {
	if v := os.Getenv(key); v != "" {
		return v
	}
	return def
}
