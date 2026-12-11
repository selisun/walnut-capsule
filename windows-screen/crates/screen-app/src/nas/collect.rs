//! NAS 侧指标采集：直接读 `/proc` 与 `/sys`，不依赖 `hetao-nas` 进程。
//!
//! 对应 `docs/windows-screen/46-NAS端小屏驱动进程ADR.md` D3：
//! 第一阶段读 `/proc/stat`、`/proc/meminfo`、`/proc/net/dev`、`/proc/diskstats`、`thermal_zone*`。
//!
//! 所有解析函数对畸形输入返回 `None`，由调用方决定隐藏对应卡片——不 panic、不伪造 0。

use screen_core::snapshot::{
    CpuMetrics, DiskMetrics, MemoryMetrics, NasInfo, NetworkMetrics, Snapshot,
};

/// 采集器：保存上一次累计值，用于把「计数器」换算成「速率」。
///
/// 首帧没有历史基准，速率类字段为 `None`（屏上显示 `--`），第二帧起才有值。
#[derive(Debug, Default)]
pub struct Collector {
    last_cpu: Option<(u64, u64)>,
    last_net: Option<(u64, u64)>,
    last_disk: Option<(u64, u64)>,
    last_ms: Option<i64>,
    iface: Option<String>,
    disk: Option<String>,
}

impl Collector {
    pub fn new() -> Self {
        Self::default()
    }

    /// 采一帧快照。`seq` 由调用方递增，`now_ms` 为 Unix 毫秒。
    pub fn sample(&mut self, seq: u64, now_ms: i64) -> Snapshot {
        let mut snap = Snapshot::new(seq, now_ms);
        snap.nas = NasInfo {
            name: read_trim("/proc/sys/kernel/hostname"),
            online: Some(true),
            addr: None,
        };

        snap.metrics.cpu = Some(self.cpu_metrics());
        snap.metrics.memory = memory_metrics();
        // ARM 平台没有可用的 GPU 使用率/温度数据源：保持 None，屏上显示占位符
        snap.metrics.gpu = None;
        snap.metrics.network = self.network_metrics(now_ms);
        snap.metrics.disk = self.disk_metrics(now_ms);
        snap.metrics.storage = Vec::new();

        snap
    }

    fn cpu_metrics(&mut self) -> CpuMetrics {
        let usage_pct = read_text("/proc/stat")
            .and_then(|text| parse_proc_stat(&text))
            .and_then(|(total, idle)| {
                let prev = self.last_cpu.replace((total, idle));
                prev.and_then(|(prev_total, prev_idle)| {
                    let dt = total.saturating_sub(prev_total);
                    if dt == 0 {
                        return None;
                    }
                    let di = idle.saturating_sub(prev_idle);
                    Some((dt.saturating_sub(di)) as f32 / dt as f32 * 100.0)
                })
            });

        CpuMetrics {
            usage_pct,
            temp_c: cpu_temp(),
            // ARM 平台统一标记，客户端据此选 ARM 专用底图（ADR-46 D9）
            vendor: Some("arm".to_string()),
            ..Default::default()
        }
    }

    fn network_metrics(&mut self, now_ms: i64) -> Option<NetworkMetrics> {
        let text = read_text("/proc/net/dev")?;
        let (iface, rx, tx) = parse_net_dev(&text)?;
        let dt = self.elapsed_secs(now_ms)?;

        let prev = self.last_net.replace((rx, tx));
        self.iface = Some(iface.clone());
        let (down_bps, up_bps) = match prev {
            Some((prev_rx, prev_tx)) => (
                Some(((rx.saturating_sub(prev_rx)) as f64 / dt) as u64),
                Some(((tx.saturating_sub(prev_tx)) as f64 / dt) as u64),
            ),
            None => (None, None),
        };
        Some(NetworkMetrics {
            iface: Some(iface),
            up_bps,
            down_bps,
        })
    }

    fn disk_metrics(&mut self, now_ms: i64) -> Option<DiskMetrics> {
        let text = read_text("/proc/diskstats")?;
        let (device, read_sectors, write_sectors) = parse_diskstats(&text)?;
        let dt = self.elapsed_secs(now_ms)?;

        let prev = self.last_disk.replace((read_sectors, write_sectors));
        self.disk = Some(device.clone());
        let (read_bps, write_bps) = match prev {
            Some((prev_r, prev_w)) => (
                Some(sectors_to_bps(read_sectors.saturating_sub(prev_r), dt)),
                Some(sectors_to_bps(write_sectors.saturating_sub(prev_w), dt)),
            ),
            None => (None, None),
        };
        Some(DiskMetrics {
            device: Some(device),
            read_bps,
            write_bps,
        })
    }

    /// 距上次采样的秒数；首次采样返回 `None`。
    fn elapsed_secs(&mut self, now_ms: i64) -> Option<f64> {
        let dt = self
            .last_ms
            .replace(now_ms)
            .map(|prev| (now_ms.saturating_sub(prev)) as f64 / 1000.0)?;
        if dt <= 0.0 {
            return None;
        }
        Some(dt)
    }
}

fn sectors_to_bps(sectors: u64, dt: f64) -> u64 {
    ((sectors as f64) * 512.0 / dt) as u64
}

fn read_trim(path: &str) -> Option<String> {
    read_text(path).map(|text| text.trim().to_string())
}

fn read_text(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// `/proc/stat` 第一行 `cpu ...`：返回 (总时间, 空闲时间)，单位均为 jiffies。
pub fn parse_proc_stat(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().find(|l| l.starts_with("cpu "))?;
    let values: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|v| v.parse::<u64>().ok())
        .collect();
    if values.len() < 4 {
        return None;
    }
    let total: u64 = values.iter().sum();
    // idle + iowait 视为空闲（与 top 的统计口径一致）
    let idle = values[3] + values.get(4).copied().unwrap_or(0);
    Some((total, idle))
}

/// `/proc/meminfo`：返回 (总量, 可用量)，单位字节。
pub fn parse_meminfo(text: &str) -> Option<(u64, u64)> {
    let mut total_kb = None;
    let mut avail_kb = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        match parts.next()? {
            "MemTotal:" => total_kb = parts.next().and_then(|v| v.parse::<u64>().ok()),
            "MemAvailable:" => avail_kb = parts.next().and_then(|v| v.parse::<u64>().ok()),
            _ => {}
        }
    }
    Some((total_kb? * 1024, avail_kb? * 1024))
}

fn memory_metrics() -> Option<MemoryMetrics> {
    let (total, available) = parse_meminfo(&read_text("/proc/meminfo")?)?;
    let used = total.saturating_sub(available);
    let usage_pct = if total == 0 {
        None
    } else {
        Some(used as f32 / total as f32 * 100.0)
    };
    Some(MemoryMetrics {
        usage_pct,
        used_bytes: Some(used),
        total_bytes: Some(total),
        cached_bytes: None,
        available_bytes: Some(available),
    })
}

/// `/proc/net/dev`：选取第一个非 `lo` 接口，返回 (接口名, 累计收字节, 累计发字节)。
pub fn parse_net_dev(text: &str) -> Option<(String, u64, u64)> {
    for line in text.lines().skip(2) {
        let (name, rest) = line.split_once(':')?;
        let name = name.trim();
        if name.is_empty() || name == "lo" {
            continue;
        }
        let fields: Vec<&str> = rest.split_whitespace().collect();
        // 接收：bytes(0)；发送：bytes(8)
        let rx = fields.first()?.parse::<u64>().ok()?;
        let tx = fields.get(8)?.parse::<u64>().ok()?;
        return Some((name.to_string(), rx, tx));
    }
    None
}

/// `/proc/diskstats`：按「RAID 卷 → LVM → 物理盘」分层取读写扇区。
///
/// NAS 上第一个非虚拟设备往往是 eMMC（`mmcblk*`）系统盘，读写几乎恒为 0；
/// 用户关心的是数据盘。同一层内累加（md 之间互不重叠），跨层不重复累加
/// （md 建在物理盘之上，两层相加会翻倍）。
pub fn parse_diskstats(text: &str) -> Option<(String, u64, u64)> {
    let mut rows: Vec<(u8, String, u64, u64)> = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 {
            continue;
        }
        let name = fields[2];
        let Some(rank) = disk_layer(name) else {
            continue;
        };
        let read_sectors = fields[5].parse::<u64>().ok()?;
        let write_sectors = fields[9].parse::<u64>().ok()?;
        rows.push((rank, name.to_string(), read_sectors, write_sectors));
    }

    // 从最贴近用户的层开始找，找到哪层就只算哪层
    for layer in 0..=3u8 {
        let group: Vec<&(u8, String, u64, u64)> =
            rows.iter().filter(|(r, ..)| *r == layer).collect();
        if group.is_empty() {
            continue;
        }
        let read: u64 = group.iter().map(|(_, _, r, _)| *r).sum();
        let write: u64 = group.iter().map(|(_, _, _, w)| *w).sum();
        let label = if group.len() == 1 {
            group[0].1.clone()
        } else {
            // 多设备时给出层名，避免显示某一个具体设备造成误解
            match layer {
                0 => "md".to_string(),
                1 => "dm".to_string(),
                _ => "disk".to_string(),
            }
        };
        return Some((label, read, write));
    }
    None
}

/// 设备所属层级；`None` 表示忽略（回环、内存盘、光驱、eMMC 系统盘）。
fn disk_layer(name: &str) -> Option<u8> {
    if name.starts_with("loop")
        || name.starts_with("ram")
        || name.starts_with("sr")
        || name.starts_with("zram")
    {
        return None;
    }
    // eMMC / SD：NAS 上通常只是系统分区，不代表用户的数据盘
    if name.starts_with("mmcblk") {
        return None;
    }
    if name.starts_with("md") {
        return Some(0); // RAID 卷
    }
    if name.starts_with("dm-") {
        return Some(1); // LVM / 加密卷
    }
    if name.starts_with("sd") || name.starts_with("nvme") || name.starts_with("hd") {
        return Some(2); // 物理盘
    }
    Some(3)
}

/// CPU 温度：遍历 `thermal_zone*`，优先 CPU/SoC 类传感器，取第一个有效值。
fn cpu_temp() -> Option<f32> {
    let mut fallback = None;
    for index in 0..16 {
        let base = format!("/sys/class/thermal/thermal_zone{index}");
        let kind = read_trim(&format!("{base}/type")).unwrap_or_default();
        let Some(raw) = read_trim(&format!("{base}/temp")) else {
            continue;
        };
        let Ok(milli) = raw.parse::<i64>() else {
            continue;
        };
        // 异常值（未校准的传感器会给出 0 或极大值）一律丢弃
        if !(1_000..=200_000).contains(&milli) {
            continue;
        }
        let celsius = milli as f32 / 1000.0;
        let lower = kind.to_ascii_lowercase();
        if lower.contains("cpu") || lower.contains("soc") || lower.contains("x86_pkg") {
            return Some(celsius);
        }
        if fallback.is_none() {
            fallback = Some(celsius);
        }
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_stat_parses_total_and_idle() {
        let text = "cpu  100 0 100 800 0 0 0 0 0 0\ncpu0 1 2 3 4\n";
        let (total, idle) = parse_proc_stat(text).expect("parse");
        assert_eq!(total, 1000);
        assert_eq!(idle, 800);
    }

    #[test]
    fn proc_stat_rejects_truncated_line() {
        assert!(parse_proc_stat("cpu 1 2\n").is_none());
        assert!(parse_proc_stat("intr 1 2 3\n").is_none());
    }

    #[test]
    fn meminfo_converts_kb_to_bytes() {
        let text = "MemTotal:       4000000 kB\nMemFree:  100 kB\nMemAvailable:   1000000 kB\n";
        let (total, avail) = parse_meminfo(text).expect("parse");
        assert_eq!(total, 4_000_000 * 1024);
        assert_eq!(avail, 1_000_000 * 1024);
    }

    #[test]
    fn meminfo_missing_field_is_none() {
        assert!(parse_meminfo("MemTotal: 100 kB\n").is_none());
    }

    #[test]
    fn net_dev_skips_loopback() {
        let text = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:    1000      10    0    0    0     0          0         0     1000      10    0    0    0     0       0          0
  eth0: 5000000    4000    0    0    0     0          0         0  1000000     800    0    0    0     0       0          0
";
        let (iface, rx, tx) = parse_net_dev(text).expect("parse");
        assert_eq!(iface, "eth0");
        assert_eq!(rx, 5_000_000);
        assert_eq!(tx, 1_000_000);
    }

    #[test]
    fn diskstats_skips_virtual_devices() {
        let text = "\
   7       0 loop0 1 0 8 0 1 0 8 0 0 0 0
   8       0 sda 100 0 2000 0 200 0 4000 0 0 0 0
";
        let (dev, read_sectors, write_sectors) = parse_diskstats(text).expect("parse");
        assert_eq!(dev, "sda");
        assert_eq!(read_sectors, 2000);
        assert_eq!(write_sectors, 4000);
    }

    #[test]
    fn diskstats_prefers_raid_over_physical_and_emmc() {
        // N1 真实形态：eMMC 系统盘 + sda + md0/md1
        let text = "\
 179       0 mmcblk1 4074 3 346864 5404 16893 9301 472645 135283
   8       0 sda 53409 7697 6499357 382287 86786 880 5838834 1081179
   9       0 md0 854 0 45600 1096 6015 0 243413 147780
   9       1 md1 2792 0 280280 5140 10808 0 450157 242208
";
        let (dev, read_sectors, write_sectors) = parse_diskstats(text).expect("parse");
        // 选中 RAID 层并累加，绝不会是读数为 0 的 eMMC
        assert_eq!(dev, "md");
        assert_eq!(read_sectors, 45600 + 280280);
        assert_eq!(write_sectors, 243413 + 450157);
    }

    #[test]
    fn diskstats_ignores_emmc_when_no_data_disk() {
        let text = " 179       0 mmcblk1 4074 3 346864 5404 16893 9301 472645 135283\n";
        assert!(parse_diskstats(text).is_none());
    }

    #[test]
    fn collector_first_sample_has_no_rates() {
        let mut collector = Collector::new();
        let snap = collector.sample(1, 1_000);
        // 首次采样没有基准，速率必须为 None 而不是 0
        if let Some(net) = &snap.metrics.network {
            assert!(net.down_bps.is_none(), "首帧不应伪造 0 速率");
        }
        if let Some(disk) = &snap.metrics.disk {
            assert!(disk.read_bps.is_none(), "首帧不应伪造 0 速率");
        }
    }

    #[test]
    fn collector_marks_arm_vendor() {
        let mut collector = Collector::new();
        let snap = collector.sample(1, 1_000);
        assert_eq!(
            snap.metrics.cpu.and_then(|c| c.vendor),
            Some("arm".to_string())
        );
    }
}
