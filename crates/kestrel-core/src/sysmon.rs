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

    /// What one process actually holds: (GPU bytes over all NVIDIA GPUs, resident
    /// RAM bytes). GPU is None when the driver can't say (e.g. AMD).
    pub fn process_usage(&self, pid: u32) -> (Option<u64>, u64) {
        (self.gpu_usage(pid), process_rss(pid))
    }

    /// GPU bytes one process holds over all NVIDIA GPUs; None when the driver
    /// can't say (e.g. AMD).
    pub fn gpu_usage(&self, pid: u32) -> Option<u64> {
        self.nvml.as_ref().and_then(|n| {
            let n = n.lock().unwrap();
            let mut total = None;
            for i in 0..n.device_count().ok()? {
                let Ok(d) = n.device_by_index(i) else { continue };
                for p in d.running_compute_processes().unwrap_or_default() {
                    if p.pid == pid {
                        if let nvml_wrapper::enums::device::UsedGpuMemory::Used(b) = p.used_gpu_memory {
                            *total.get_or_insert(0) += b;
                        }
                    }
                }
            }
            total
        })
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

/// Resident memory of a process (anonymous + file-backed, i.e. incl. the
/// mmapped weights that are actually in RAM), bytes.
pub fn process_rss(pid: u32) -> u64 {
    process_mem(pid).rss
}

/// A process's resident memory split the way /proc/<pid>/status reports it,
/// bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcMem {
    /// VmRSS: everything resident.
    pub rss: u64,
    /// RssAnon: heap, KV cache, compute buffers, copied weights.
    pub anon: u64,
    /// RssFile: mmapped files in RAM (the model weights with mmap on).
    pub file: u64,
    /// RssShmem: shared memory.
    pub shmem: u64,
    /// VmLck: mlocked pages (anonymous and file-backed alike).
    pub locked: u64,
}

impl ProcMem {
    pub fn from_status(text: &str) -> Self {
        let get = |k: &str| kb_field(text, k);
        Self { rss: get("VmRSS:"), anon: get("RssAnon:"), file: get("RssFile:"), shmem: get("RssShmem:"), locked: get("VmLck:") }
    }

    /// RAM that unloading this process would give back ON TOP of MemAvailable.
    /// MemAvailable already counts reclaimable page cache, which includes the
    /// mmapped weights (RssFile); adding the whole RSS would count those
    /// twice. Anonymous and shared memory are not in MemAvailable, and neither
    /// are mlocked file pages (they sit on the unevictable list), so those
    /// count.
    pub fn held(&self) -> u64 {
        let locked_file = self.locked.saturating_sub(self.anon + self.shmem).min(self.file);
        self.anon + self.shmem + locked_file
    }
}

/// Resident memory of a process, split (zeros if it's gone).
pub fn process_mem(pid: u32) -> ProcMem {
    std::fs::read_to_string(format!("/proc/{pid}/status")).map(|t| ProcMem::from_status(&t)).unwrap_or_default()
}

/// A `Key:   123 kB` field of /proc/meminfo or /proc/<pid>/status, bytes.
fn kb_field(text: &str, key: &str) -> u64 {
    text.lines()
        .find_map(|l| l.strip_prefix(key).and_then(|r| r.trim().trim_end_matches("kB").trim().parse::<u64>().ok()))
        .unwrap_or(0)
        * 1024
}

/// RAM the system could still hand out (MemAvailable), bytes.
pub fn ram_available() -> u64 {
    kb_field(&std::fs::read_to_string("/proc/meminfo").unwrap_or_default(), "MemAvailable:")
}

/// Installed RAM (MemTotal), bytes.
pub fn ram_total() -> u64 {
    kb_field(&std::fs::read_to_string("/proc/meminfo").unwrap_or_default(), "MemTotal:")
}

fn meminfo() -> (MemStat, MemStat) {
    let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let get = |k: &str| kb_field(&text, k);
    let (total, avail) = (get("MemTotal:"), get("MemAvailable:"));
    let (st, sf) = (get("SwapTotal:"), get("SwapFree:"));
    (MemStat { used: total.saturating_sub(avail), total }, MemStat { used: st.saturating_sub(sf), total: st })
}

#[cfg(test)]
mod tests {
    use super::ProcMem;

    const K: u64 = 1024;

    #[test]
    fn held_skips_mmapped_weights() {
        // llama-server with a 19 GB mmapped model, 3 GB of KV/compute.
        let s = "Name:\tllama-server\nVmLck:\t       0 kB\nVmRSS:\t22020096 kB\nRssAnon:\t 3145728 kB\nRssFile:\t18874368 kB\nRssShmem:\t       0 kB\n";
        let m = ProcMem::from_status(s);
        assert_eq!(m.rss, 22020096 * K);
        assert_eq!(m.held(), 3145728 * K);
    }

    #[test]
    fn held_counts_mlocked_weights() {
        let s = "VmLck:\t22020096 kB\nVmRSS:\t22020096 kB\nRssAnon:\t 3145728 kB\nRssFile:\t18874368 kB\nRssShmem:\t       0 kB\n";
        assert_eq!(ProcMem::from_status(s).held(), 22020096 * K);
    }

    #[test]
    fn held_ignores_locked_anon_only() {
        // Pinned anonymous buffers alone must not pull file pages in.
        let s = "VmLck:\t 1048576 kB\nVmRSS:\t 5242880 kB\nRssAnon:\t 2097152 kB\nRssFile:\t 3145728 kB\nRssShmem:\t       0 kB\n";
        assert_eq!(ProcMem::from_status(s).held(), 2097152 * K);
    }

    #[test]
    fn own_process_reads() {
        let m = super::process_mem(std::process::id());
        assert!(m.rss > 0 && m.anon > 0 && m.held() <= m.rss, "{m:?}");
        assert_eq!(super::process_mem(u32::MAX), ProcMem::default());
    }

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
