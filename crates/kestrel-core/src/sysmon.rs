//! Live VRAM and RAM usage. NVIDIA through NVML (loaded at runtime, so it's
//! optional), AMD through amdgpu sysfs counters (ROCm or Vulkan alike), RAM and
//! swap from /proc/meminfo.

use serde::Serialize;
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Default)]
pub struct GpuStat {
    pub name: String,
    pub backend: String,
    pub used: u64,
    pub total: u64,
    pub util_percent: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct MemStat {
    pub used: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Snapshot {
    pub gpus: Vec<GpuStat>,
    pub ram: MemStat,
    pub swap: MemStat,
}

pub struct SysMon {
    nvml: Option<Mutex<nvml_wrapper::Nvml>>,
}

impl Default for SysMon {
    fn default() -> Self {
        Self::new()
    }
}

impl SysMon {
    pub fn new() -> Self {
        Self { nvml: nvml_wrapper::Nvml::init().ok().map(Mutex::new) }
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut gpus = self.nvidia();
        gpus.extend(amdgpu());
        let (ram, swap) = meminfo();
        Snapshot { gpus, ram, swap }
    }

    fn nvidia(&self) -> Vec<GpuStat> {
        let Some(n) = &self.nvml else { return Vec::new() };
        let n = n.lock().unwrap();
        let count = n.device_count().unwrap_or(0);
        (0..count)
            .filter_map(|i| {
                let d = n.device_by_index(i).ok()?;
                let m = d.memory_info().ok()?;
                Some(GpuStat {
                    name: d.name().unwrap_or_else(|_| "NVIDIA GPU".into()),
                    backend: "nvidia".into(),
                    used: m.used,
                    total: m.total,
                    util_percent: d.utilization_rates().ok().map(|u| u.gpu),
                })
            })
            .collect()
    }
}

fn read_u64(p: &std::path::Path) -> Option<u64> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

fn amdgpu() -> Vec<GpuStat> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/sys/class/drm") else { return out };
    let mut cards: Vec<_> = rd
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("card") && !n.contains('-')
        })
        .collect();
    cards.sort_by_key(|e| e.file_name());
    for c in cards {
        let dev = c.path().join("device");
        let (Some(total), Some(used)) = (read_u64(&dev.join("mem_info_vram_total")), read_u64(&dev.join("mem_info_vram_used"))) else {
            continue;
        };
        let name = std::fs::read_to_string(dev.join("product_name"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("AMD GPU ({})", c.file_name().to_string_lossy()));
        out.push(GpuStat {
            name,
            backend: "amdgpu".into(),
            used,
            total,
            util_percent: read_u64(&dev.join("gpu_busy_percent")).map(|v| v as u32),
        });
    }
    out
}

fn meminfo() -> (MemStat, MemStat) {
    let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let get = |k: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(k).and_then(|r| r.trim().trim_end_matches(" kB").trim().parse::<u64>().ok()))
            .unwrap_or(0)
            * 1024
    };
    let (total, avail) = (get("MemTotal:"), get("MemAvailable:"));
    let (st, sf) = (get("SwapTotal:"), get("SwapFree:"));
    (MemStat { used: total.saturating_sub(avail), total }, MemStat { used: st.saturating_sub(sf), total: st })
}

#[cfg(test)]
mod tests {
    #[test]
    fn snapshot_reads_something() {
        let s = super::SysMon::new().snapshot();
        assert!(s.ram.total > 0 && s.ram.used <= s.ram.total);
        for g in &s.gpus {
            assert!(g.total > 0 && g.used <= g.total, "{g:?}");
        }
        eprintln!("{s:?}");
    }
}
