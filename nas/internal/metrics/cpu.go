package metrics

import (
	"fmt"
	"log"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"
)

// cpuSampler 读取 /proc/stat 计算使用率；温度优先读 /sys/class/hwmon（AMD k10temp 只注册 hwmon），
// 回退 /sys/class/thermal。
type cpuSampler struct {
	proc string
	sys  string

	// vendor 是启动时读一次的 CPU 厂商（amd / intel），供小屏品牌底图选择。
	vendor string

	mu      sync.RWMutex
	usage   float64
	temp    *float64
	load    [3]float64
	hasLoad bool
	// 30 分钟平均负载：对 load1 的逐秒采样取均值（内核只给 1/5/15 分钟三档）
	load30   *float64
	loadHist []loadSample
	prevAll  uint64
	prevIdl  uint64
	hasPrev  bool
}

// load30Window 是自算「30 分钟平均负载」的窗口长度；采样覆盖满整个窗口才给值。
const load30Window = 30 * time.Minute

type loadSample struct {
	at int64 // Unix 秒
	v  float64
}

func newCPUSampler(proc, sys string) *cpuSampler {
	return &cpuSampler{proc: proc, sys: sys, vendor: readCPUVendor(proc)}
}

// vendorName 返回启动时探测到的 CPU 厂商（amd / intel），未知为空串。
func (s *cpuSampler) vendorName() string { return s.vendor }

// readCPUVendor 从 /proc/cpuinfo 的 vendor_id 判断厂商。
// x86 上固定是 GenuineIntel / AuthenticAMD；ARM 机器没有该字段，
// 按构建架构直接判为 arm（小屏据此一律选 ARM 专用底图）。
func readCPUVendor(procDir string) string {
	if runtime.GOARCH == "arm64" || runtime.GOARCH == "arm" {
		return "arm"
	}
	b, err := os.ReadFile(filepath.Join(procDir, "cpuinfo"))
	if err != nil {
		return ""
	}
	for _, line := range strings.Split(string(b), "\n") {
		key, val, ok := strings.Cut(line, ":")
		if !ok || strings.TrimSpace(key) != "vendor_id" {
			continue
		}
		switch strings.TrimSpace(val) {
		case "GenuineIntel":
			return "intel"
		case "AuthenticAMD":
			return "amd"
		}
		return ""
	}
	return ""
}

func (s *cpuSampler) snapshot() (float64, *float64) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.usage, s.temp
}

// loadSnapshot 返回 1 / 5 / 15 分钟平均负载与自算的 30 分钟均值；读取失败时 ok=false。
func (s *cpuSampler) loadSnapshot() (l1, l5, l15 float64, ok bool, l30 *float64) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.load[0], s.load[1], s.load[2], s.hasLoad, s.load30
}

func (s *cpuSampler) sample() {
	s.sampleUsage()
	s.sampleTemp()
	s.sampleLoad()
}

// sampleLoad 读 /proc/loadavg 的前三个字段（1/5/15 分钟平均负载）。无需 root、零 IO。
func (s *cpuSampler) sampleLoad() {
	b, err := os.ReadFile(filepath.Join(s.proc, "loadavg"))
	if err != nil {
		return
	}
	f := strings.Fields(string(b))
	if len(f) < 3 {
		return
	}
	var v [3]float64
	for i := 0; i < 3; i++ {
		n, err := strconv.ParseFloat(f[i], 64)
		if err != nil {
			return
		}
		v[i] = n
	}
	s.mu.Lock()
	s.load = v
	s.hasLoad = true
	s.pushLoad(time.Now(), v[0])
	s.mu.Unlock()
}

// pushLoad 记录一次 load1 采样并维护 30 分钟窗口（调用方需持有写锁）。
// 窗口覆盖满 30 分钟才给 load30——刚启动时只有几分钟数据，不能当成"30 分钟平均"。
func (s *cpuSampler) pushLoad(now time.Time, l1 float64) {
	cut := now.Add(-load30Window).Unix()
	s.loadHist = append(s.loadHist, loadSample{at: now.Unix(), v: l1})
	// 丢掉窗口外的样本
	drop := 0
	for drop < len(s.loadHist) && s.loadHist[drop].at < cut {
		drop++
	}
	if drop > 0 {
		s.loadHist = s.loadHist[drop:]
	}
	// 最早样本还没到窗口边界（采样不足 30 分钟）→ 不给值
	if len(s.loadHist) == 0 || s.loadHist[0].at > cut+2 {
		s.load30 = nil
		return
	}
	sum := 0.0
	for _, e := range s.loadHist {
		sum += e.v
	}
	m := sum / float64(len(s.loadHist))
	s.load30 = &m
}

func (s *cpuSampler) sampleUsage() {
	b, err := os.ReadFile(filepath.Join(s.proc, "stat"))
	if err != nil {
		return
	}
	for _, line := range strings.Split(string(b), "\n") {
		if !strings.HasPrefix(line, "cpu ") {
			continue
		}
		f := strings.Fields(line)
		if len(f) < 5 {
			return
		}
		var all, idl uint64
		for i, v := range f[1:] {
			n, err := strconv.ParseUint(v, 10, 64)
			if err != nil {
				return
			}
			all += n
			if i == 3 || i == 4 { // idle + iowait
				idl += n
			}
		}
		s.mu.Lock()
		if s.hasPrev && all > s.prevAll {
			busy := float64((all - s.prevAll) - (idl - s.prevIdl))
			s.usage = busy / float64(all-s.prevAll) * 100
		}
		s.prevAll, s.prevIdl, s.hasPrev = all, idl, true
		s.mu.Unlock()
		return
	}
}

// CPU 温度来源优先级：
//  1. hwmon 中已知的 CPU 传感器驱动——AMD 平台（如 Ryzen 5825U 的 k10temp）的 CPU 温度
//     只注册 hwmon，不创建 thermal_zone，只看热区会读不到（表现为客户端一直显示 --°）；
//  2. thermal_zone 中已知的 CPU 类型；
//  3. 第一个可读热区（兜底，保持原有行为）。
var cpuHwmonDrivers = []string{"k10temp", "zenpower", "coretemp", "cpu_thermal", "soc_thermal", "cpu-thermal"}

// hwmon 通道按 tempN_label 小写包含匹配，越靠前越优先：
// AMD 的 Tctl/Tdie、Intel 的 Package id 0，其次多 CCD 的 Tccd1/Tccd2。
var cpuTempLabels = []string{"tctl", "tdie", "package id 0", "package", "tccd"}

// thermal_zone 的 type 白名单。不含 k10temp——它是 hwmon 驱动名，不是热区类型。
var cpuThermalTypes = []string{"x86_pkg_temp", "cpu_thermal", "coretemp", "cpu-thermal", "soc_thermal"}

// 未命中任何已知标签的通道排在已知标签之后
const tempRankUnknown = 100

func (s *cpuSampler) setTemp(v float64) {
	s.mu.Lock()
	s.temp = &v
	s.mu.Unlock()
}

func (s *cpuSampler) sampleTemp() {
	if v, ok := s.tempFromHwmon(); ok {
		s.setTemp(v)
		return
	}
	zones, err := filepath.Glob(filepath.Join(s.sys, "class/thermal/thermal_zone*"))
	if err != nil || len(zones) == 0 {
		return
	}
	readZone := func(z string) (string, float64, bool) {
		tb, err1 := os.ReadFile(filepath.Join(z, "type"))
		vb, err2 := os.ReadFile(filepath.Join(z, "temp"))
		if err1 != nil || err2 != nil {
			return "", 0, false
		}
		v, err := strconv.ParseFloat(strings.TrimSpace(string(vb)), 64)
		if err != nil {
			return "", 0, false
		}
		return strings.TrimSpace(string(tb)), v / 1000.0, true
	}
	var first float64
	haveFirst := false
	for _, z := range zones {
		typ, val, ok := readZone(z)
		if !ok {
			continue
		}
		if !haveFirst {
			first, haveFirst = val, true
		}
		if slices.Contains(cpuThermalTypes, typ) {
			s.setTemp(val)
			return
		}
	}
	if haveFirst {
		s.setTemp(first)
	}
}

// tempFromHwmon 在 /sys/class/hwmon 下按驱动名找 CPU 传感器（AMD k10temp、Intel coretemp 等）。
func (s *cpuSampler) tempFromHwmon() (float64, bool) {
	dirs, _ := filepath.Glob(filepath.Join(s.sys, "class/hwmon/hwmon*"))
	for _, dir := range dirs {
		nb, err := os.ReadFile(filepath.Join(dir, "name"))
		if err != nil {
			continue
		}
		if !slices.Contains(cpuHwmonDrivers, strings.TrimSpace(string(nb))) {
			continue
		}
		if v, ok := pickHwmonTemp(dir); ok {
			return v, true
		}
	}
	return 0, false
}

// pickHwmonTemp 在该 hwmon 目录下挑一个 CPU 温度通道：
// 命中已知 label 的优先，其次通道号小的（temp1 优先），并过滤 0 与超范围读数。
func pickHwmonTemp(dir string) (float64, bool) {
	inputs, _ := filepath.Glob(filepath.Join(dir, "temp*_input"))
	bestRank, bestIdx := tempRankUnknown+1, 0
	bestVal, found := 0.0, false
	for _, in := range inputs {
		num := strings.TrimSuffix(strings.TrimPrefix(filepath.Base(in), "temp"), "_input")
		idx, err := strconv.Atoi(num)
		if err != nil {
			continue
		}
		v, ok := readMilliC(in)
		if !ok {
			continue
		}
		rank := hwmonLabelRank(dir, num)
		if !found || rank < bestRank || (rank == bestRank && idx < bestIdx) {
			bestRank, bestIdx, bestVal, found = rank, idx, v, true
		}
	}
	return bestVal, found
}

// hwmonLabelRank 读 tempN_label 判断优先级；无 label 或无法识别时返回 tempRankUnknown。
func hwmonLabelRank(dir, num string) int {
	lb, err := os.ReadFile(filepath.Join(dir, "temp"+num+"_label"))
	if err != nil {
		return tempRankUnknown
	}
	l := strings.ToLower(strings.TrimSpace(string(lb)))
	for i, want := range cpuTempLabels {
		if strings.Contains(l, want) {
			return i
		}
	}
	return tempRankUnknown
}

// readMilliC 读毫摄氏度并转摄氏度；过滤 0 与明显异常的读数（部分机型传感器会返回 0）。
func readMilliC(p string) (float64, bool) {
	b, err := os.ReadFile(p)
	if err != nil {
		return 0, false
	}
	v, err := strconv.ParseFloat(strings.TrimSpace(string(b)), 64)
	if err != nil {
		return 0, false
	}
	c := v / 1000.0
	if c <= 0 || c > 130 {
		return 0, false
	}
	return c, true
}

// logTempSources 启动时打印一次温度源探测结果。
// 目的：用户报「CPU 温度不显示」时，日志里就能看到这台机器的 hwmon / 热区实际长什么样，
// 不必再去用户机器上跑命令（本应用无法远程取证）。
func (s *cpuSampler) logTempSources() {
	hw := make([]string, 0, 4)
	dirs, _ := filepath.Glob(filepath.Join(s.sys, "class/hwmon/hwmon*"))
	for _, dir := range dirs {
		nb, err := os.ReadFile(filepath.Join(dir, "name"))
		if err != nil {
			continue
		}
		parts := []string{strings.TrimSpace(string(nb))}
		inputs, _ := filepath.Glob(filepath.Join(dir, "temp*_input"))
		for _, in := range inputs {
			num := strings.TrimSuffix(strings.TrimPrefix(filepath.Base(in), "temp"), "_input")
			v, ok := readMilliC(in)
			if !ok {
				continue
			}
			label := "temp" + num
			if lb, err := os.ReadFile(filepath.Join(dir, "temp"+num+"_label")); err == nil {
				label = strings.TrimSpace(string(lb))
			}
			parts = append(parts, fmt.Sprintf("%s=%.1f", label, v))
		}
		hw = append(hw, filepath.Base(dir)+":"+strings.Join(parts, ","))
	}

	zs := make([]string, 0, 4)
	zones, _ := filepath.Glob(filepath.Join(s.sys, "class/thermal/thermal_zone*"))
	for _, z := range zones {
		tb, e1 := os.ReadFile(filepath.Join(z, "type"))
		vb, e2 := os.ReadFile(filepath.Join(z, "temp"))
		if e1 != nil || e2 != nil {
			continue
		}
		v, err := strconv.ParseFloat(strings.TrimSpace(string(vb)), 64)
		if err != nil {
			continue
		}
		zs = append(zs, fmt.Sprintf("%s=%.1f", strings.TrimSpace(string(tb)), v/1000.0))
	}

	s.sampleTemp()
	_, t := s.snapshot()
	res := "未找到（客户端将显示 --°）"
	if t != nil {
		res = fmt.Sprintf("%.1f°C", *t)
	}
	log.Printf("CPU 温度探测：hwmon[%s] thermal_zone[%s] 结果=%s",
		strings.Join(hw, " "), strings.Join(zs, " "), res)
}
