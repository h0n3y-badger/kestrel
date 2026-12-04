//! llama.cpp runtimes and compute backends, like LM Studio's runtime picker.
//!
//! A *runtime* is one `llama-server` install. Kestrel finds them all:
//! - Kestrel-managed: official ggml-org builds installed from Settings into
//!   `<data dir>/runtimes/<tag>-<variant>/` (CPU, Vulkan, CUDA, ROCm, SYCL, ...),
//! - a local build in `~/.local/opt/llama.cpp-kestrel/bin` (not in a Flatpak),
//! - in the Flatpak, the bundled build in `/app/llama.cpp/bin` (Vulkan + CPU),
//! - `llama-server` on PATH,
//! - Ollama's bundled copy, one runtime per backend folder (`cuda_v13`, `vulkan`, ...),
//! - a custom path from Settings.
//!
//! Each is probed once with `--list-devices` (cached by binary mtime) to learn
//! which devices it can drive. Modern builds load every backend library next to
//! the binary (`GGML_BACKEND_DL`), so one build can see the same NVIDIA card
//! as `CUDA0` *and* `Vulkan0`; Kestrel therefore picks one backend and passes
//! `--device` whenever the choice is narrower than "everything it found".
//!
//! Opinionated defaults: Auto picks the best backend present
//! (CUDA > ROCm > Vulkan > SYCL > OpenVINO > CPU) and, among runtimes that offer
//! it, an explicit custom path, then a local build, then Kestrel-managed (newest
//! first), then the Flatpak's bundled build, then PATH, then Ollama's.

use crate::settings::AppSettings;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

// ---------- devices ----------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Device {
    /// llama.cpp's name, as `--device` takes it: `CUDA0`, `Vulkan1`, `ROCm0`.
    pub name: String,
    /// Backend kind, lowercase: cuda, vulkan, rocm, sycl, openvino, metal, ...
    pub backend: String,
    pub description: String,
    pub total_mib: u64,
    pub free_mib: u64,
}

/// Backend kind of a device name (`Vulkan0` → `vulkan`, `ROCm1` → `rocm`).
pub fn kind_of(name: &str) -> String {
    let k = name.trim_end_matches(|c: char| c.is_ascii_digit()).to_ascii_lowercase();
    match k.as_str() {
        "hip" => "rocm".into(),
        _ => k,
    }
}

/// Preference among backends (higher is better); CPU is 0.
pub fn rank(kind: &str) -> u32 {
    match kind {
        "cuda" => 50,
        "rocm" => 40,
        "metal" => 40,
        "vulkan" => 30,
        "sycl" => 20,
        "openvino" => 10,
        "cpu" | "" => 0,
        _ => 5,
    }
}

/// Human name for a backend kind.
pub fn backend_label(kind: &str) -> String {
    match kind {
        "cuda" => "CUDA".into(),
        "rocm" => "ROCm".into(),
        "vulkan" => "Vulkan".into(),
        "sycl" => "SYCL".into(),
        "openvino" => "OpenVINO".into(),
        "metal" => "Metal".into(),
        "cpu" => "CPU".into(),
        k => k.to_uppercase(),
    }
}

/// Parse `llama-server --list-devices`:
/// `  CUDA0: NVIDIA GeForce RTX 5070 Ti (15898 MiB, 14611 MiB free)`.
pub fn parse_devices(out: &str) -> Vec<Device> {
    let mut v = Vec::new();
    let mut started = false;
    for line in out.lines() {
        if line.trim_start().starts_with("Available devices") {
            started = true;
            continue;
        }
        if !started {
            continue;
        }
        let l = line.trim();
        let Some((name, rest)) = l.split_once(": ") else { continue };
        if name.is_empty() || name.contains(' ') {
            continue;
        }
        let (desc, mem) = match rest.rfind(" (") {
            Some(i) if rest.ends_with(')') => (&rest[..i], &rest[i + 2..rest.len() - 1]),
            _ => (rest, ""),
        };
        let nums: Vec<u64> = mem.split(',').filter_map(|p| p.split_whitespace().next()?.parse().ok()).collect();
        v.push(Device {
            name: name.to_string(),
            backend: kind_of(name),
            description: desc.trim().to_string(),
            total_mib: nums.first().copied().unwrap_or(0),
            free_mib: nums.get(1).copied().unwrap_or(0),
        });
    }
    v
}

// ---------- runtimes ----------

#[derive(Debug, Clone, Serialize)]
pub struct Runtime {
    /// Stable id: the server path, plus `#<folder>` for Ollama's backend folders.
    pub id: String,
    pub label: String,
    /// "custom" | "local" | "kestrel" | "path" | "ollama"
    pub source: String,
    pub server: PathBuf,
    /// Working directory to start in (Ollama's backend folders).
    pub workdir: Option<PathBuf>,
    pub version: String,
    /// Backend libraries present (cuda, vulkan, rocm, ..., cpu).
    pub backends: Vec<String>,
    pub devices: Vec<Device>,
    pub probe_error: Option<String>,
    pub fit_tool: Option<PathBuf>,
    /// For Kestrel-managed runtimes: the install folder and its size.
    pub managed_dir: Option<PathBuf>,
    pub size: u64,
}

impl Runtime {
    /// Backend kinds this runtime can actually run on (devices it found, plus CPU).
    pub fn kinds(&self) -> Vec<String> {
        let mut k: Vec<String> = self.devices.iter().map(|d| d.backend.clone()).collect();
        k.sort_by_key(|x| std::cmp::Reverse(rank(x)));
        k.dedup();
        k.push("cpu".into());
        k
    }

    fn best_kind(&self) -> String {
        self.kinds().into_iter().next().unwrap_or_else(|| "cpu".into())
    }

    fn source_rank(&self) -> u32 {
        match self.source.as_str() {
            "custom" => 6,
            "local" => 5,
            "kestrel" => 4,
            "bundled" => 3,
            "path" => 2,
            _ => 1,
        }
    }
}

/// Where Kestrel installs runtimes.
pub fn runtimes_dir() -> PathBuf {
    crate::data_dir().join("runtimes")
}

const LIBS: &[(&str, &str)] = &[
    ("libggml-cuda.so", "cuda"),
    ("libggml-hip.so", "rocm"),
    ("libggml-vulkan.so", "vulkan"),
    ("libggml-sycl.so", "sycl"),
    ("libggml-openvino.so", "openvino"),
];

fn libs_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = LIBS.iter().filter(|(l, _)| dir.join(l).exists()).map(|(_, k)| k.to_string()).collect();
    v.push("cpu".into());
    v
}

fn dir_size(p: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else { return 0 };
    rd.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

struct Candidate {
    id: String,
    label: String,
    source: &'static str,
    server: PathBuf,
    workdir: Option<PathBuf>,
    lib_dir: PathBuf,
    managed_dir: Option<PathBuf>,
}

fn expand(p: &str) -> PathBuf {
    crate::tools::policy::expand_home(p.trim(), &dirs::home_dir().unwrap_or_default())
}

/// Every llama-server Kestrel can find (not probed yet).
fn candidates(s: &AppSettings) -> Vec<Candidate> {
    let mut v: Vec<Candidate> = Vec::new();
    let mut add = |c: Candidate| {
        // Same binary reached twice (/bin -> /usr/bin): keep the first.
        let same = |x: &Candidate| x.id == c.id || (x.workdir == c.workdir && x.server.canonicalize().ok().is_some_and(|p| Some(p) == c.server.canonicalize().ok()));
        if c.server.is_file() && !v.iter().any(same) {
            v.push(c);
        }
    };
    let plain = |server: PathBuf, label: String, source: &'static str| {
        let dir = server.parent().map(Path::to_path_buf).unwrap_or_default();
        Candidate { id: server.display().to_string(), label, source, lib_dir: dir, server, workdir: None, managed_dir: None }
    };
    if !s.llama_server.trim().is_empty() {
        add(plain(expand(&s.llama_server), "Custom llama-server".into(), "custom"));
    }
    // A local build links against the host's libraries, which a Flatpak doesn't have.
    if let Some(h) = dirs::home_dir().filter(|_| !crate::flatpak::is_flatpak()) {
        add(plain(h.join(".local/opt/llama.cpp-kestrel/bin/llama-server"), "Local build (~/.local/opt/llama.cpp-kestrel)".into(), "local"));
    }
    if crate::flatpak::is_flatpak() {
        add(plain(PathBuf::from(crate::flatpak::BUNDLED_LLAMA_SERVER), "Bundled llama.cpp (Vulkan + CPU)".into(), "bundled"));
    }
    if let Ok(rd) = std::fs::read_dir(runtimes_dir()) {
        let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir() && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))).collect();
        dirs.sort();
        dirs.reverse(); // newest tag first
        for d in dirs {
            let name = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let mut c = plain(d.join("llama-server"), format!("llama.cpp {name}"), "kestrel");
            c.managed_dir = Some(d);
            add(c);
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&path) {
            let p = d.join("llama-server");
            let label = format!("llama-server on PATH ({})", d.display());
            add(plain(p, label, "path"));
        }
    }
    // Ollama's copy: the base folder is CPU-only; each backend folder is its own runtime.
    let ollama = PathBuf::from("/usr/lib/ollama");
    let oserver = ollama.join("llama-server");
    if oserver.is_file() {
        add(Candidate {
            id: format!("{}#cpu", oserver.display()),
            label: "Ollama's llama-server (CPU)".into(),
            source: "ollama",
            server: oserver.clone(),
            workdir: Some(ollama.clone()),
            lib_dir: ollama.clone(),
            managed_dir: None,
        });
        if let Ok(rd) = std::fs::read_dir(&ollama) {
            let mut subs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
            subs.sort();
            for sub in subs {
                if libs_in(&sub).len() < 2 {
                    continue; // no GPU backend in there
                }
                let n = sub.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                add(Candidate {
                    id: format!("{}#{n}", oserver.display()),
                    label: format!("Ollama's llama-server ({n})"),
                    source: "ollama",
                    server: oserver.clone(),
                    workdir: Some(sub.clone()),
                    lib_dir: sub,
                    managed_dir: None,
                });
            }
        }
    }
    v
}

#[derive(Clone)]
struct Probe {
    version: String,
    devices: Vec<Device>,
    error: Option<String>,
}

type ProbeKey = (PathBuf, Option<PathBuf>);
static PROBES: Mutex<Option<HashMap<ProbeKey, (SystemTime, Probe)>>> = Mutex::new(None);

async fn run_probe(server: &Path, workdir: Option<&Path>, args: &[&str]) -> Result<String> {
    let mut cmd = tokio::process::Command::new(server);
    cmd.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
    if let Some(d) = workdir.or(server.parent()) {
        cmd.current_dir(d);
        // Ollama's copy and older builds find their libggml next to themselves.
        let mut ld = d.as_os_str().to_owned();
        if let Some(p) = server.parent() {
            ld.push(":");
            ld.push(p);
        }
        cmd.env("LD_LIBRARY_PATH", ld);
    }
    let out = tokio::time::timeout(Duration::from_secs(30), cmd.output()).await.context("timed out")??;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
}

async fn probe(c: &Candidate, refresh: bool) -> Probe {
    let key = (c.server.clone(), c.workdir.clone());
    let mtime = c.server.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
    if !refresh {
        let g = PROBES.lock().unwrap();
        if let Some((t, p)) = g.as_ref().and_then(|m| m.get(&key)) {
            if *t == mtime {
                return p.clone();
            }
        }
    }
    let wd = c.workdir.as_deref();
    let (ver, devs) = tokio::join!(run_probe(&c.server, wd, &["--version"]), run_probe(&c.server, wd, &["--list-devices"]));
    let version = ver
        .as_deref()
        .ok()
        .and_then(|t| t.lines().find(|l| l.starts_with("version:")))
        .map(|l| l.trim_start_matches("version:").trim().to_string())
        .unwrap_or_default();
    let p = match devs {
        Ok(t) if t.contains("Available devices") => Probe { version, devices: parse_devices(&t), error: None },
        Ok(t) => {
            let tail = t.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no output").to_string();
            Probe { version, devices: Vec::new(), error: Some(format!("couldn't list devices: {tail}")) }
        }
        Err(e) => Probe { version, devices: Vec::new(), error: Some(format!("couldn't run it: {e:#}")) },
    };
    PROBES.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, (mtime, p.clone()));
    p
}

/// All runtimes, probed (cached unless `refresh`).
pub async fn list(s: &AppSettings, refresh: bool) -> Vec<Runtime> {
    let cands = candidates(s);
    let probes = futures_util::future::join_all(cands.iter().map(|c| probe(c, refresh))).await;
    cands
        .into_iter()
        .zip(probes)
        .map(|(c, p)| {
            // Ollama's backend folders each see only their own backend.
            let backends = libs_in(&c.lib_dir);
            Runtime {
                fit_tool: Some(c.server.with_file_name("llama-fit-params")).filter(|f| f.is_file()),
                size: c.managed_dir.as_deref().map(dir_size).unwrap_or(0),
                id: c.id,
                label: c.label,
                source: c.source.into(),
                server: c.server,
                workdir: c.workdir,
                version: p.version,
                backends,
                devices: p.devices,
                probe_error: p.error,
                managed_dir: c.managed_dir,
            }
        })
        .collect()
}

/// Build number from `1.0.0-dev (build 12359, commit ...)`, `b12992` or `7123 (abc)`.
fn version_num(v: &str) -> u64 {
    let digits = |s: &str| s.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0);
    match v.find("build ") {
        Some(i) => digits(&v[i + 6..]),
        None => digits(v.trim_start_matches('b')),
    }
}

// ---------- selection ----------

/// What a model load uses.
#[derive(Debug, Clone, Serialize)]
pub struct Selection {
    pub runtime: Runtime,
    /// Resolved backend kind ("cuda", "vulkan", ..., "cpu", or "custom").
    pub compute: String,
    /// The GPUs it will use.
    pub gpus: Vec<Device>,
    /// `--device` value, when the choice is narrower than everything the runtime sees.
    pub device_arg: Option<String>,
}

/// Choose the runtime and devices from the settings (`runtime`, `compute`, `devices`).
pub fn choose(s: &AppSettings, all: &[Runtime]) -> Result<Selection> {
    let compute = if s.compute.trim().is_empty() { "auto" } else { s.compute.trim() };
    let usable: Vec<&Runtime> = all.iter().filter(|r| r.probe_error.is_none() || !r.devices.is_empty()).collect();
    let rt: &Runtime = if !s.runtime.trim().is_empty() {
        all.iter().find(|r| r.id == s.runtime.trim()).with_context(|| format!("the selected runtime is gone ({}); pick another in Settings → General", s.runtime))?
    } else {
        let offers = |r: &Runtime| match compute {
            "auto" | "cpu" => true,
            "custom" => s.devices.iter().any(|d| r.devices.iter().any(|x| &x.name == d)),
            k => r.devices.iter().any(|d| d.backend == k),
        };
        let pick = usable
            .iter()
            .filter(|r| offers(r))
            .max_by_key(|r| {
                let kind_rank = if compute == "auto" { rank(&r.best_kind()) } else { 0 };
                (kind_rank, r.source_rank(), version_num(&r.version))
            })
            .copied();
        match pick {
            Some(r) => r,
            None if all.is_empty() => bail!("no llama-server found. Install a runtime in Settings → General (CPU or Vulkan works on any PC)"),
            None if compute != "auto" && compute != "cpu" => {
                bail!("no installed runtime can use {}. Install one in Settings → General → Runtimes, or switch the compute backend to Auto", backend_label(compute))
            }
            None => all.first().unwrap(),
        }
    };
    let chosen: Vec<Device> = match compute {
        "cpu" => Vec::new(),
        "custom" => rt.devices.iter().filter(|d| s.devices.contains(&d.name)).cloned().collect(),
        "auto" => {
            let k = rt.best_kind();
            rt.devices.iter().filter(|d| d.backend == k).cloned().collect()
        }
        k => rt.devices.iter().filter(|d| d.backend == k).cloned().collect(),
    };
    if compute != "cpu" && compute != "auto" && chosen.is_empty() {
        bail!(
            "{} can't use {}; pick another runtime or compute backend in Settings → General",
            rt.label,
            if compute == "custom" { "the selected devices".to_string() } else { backend_label(compute) }
        );
    }
    let resolved = match compute {
        "auto" => chosen.first().map(|d| d.backend.clone()).unwrap_or_else(|| "cpu".into()),
        k => k.to_string(),
    };
    let everything = chosen.len() == rt.devices.len();
    let device_arg = if compute == "cpu" {
        // No GPU at all (a runtime without devices is CPU-only anyway).
        (!rt.devices.is_empty()).then(|| "none".to_string())
    } else if everything {
        None
    } else {
        Some(chosen.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(","))
    };
    Ok(Selection { runtime: rt.clone(), compute: resolved, gpus: chosen, device_arg })
}

/// [`list`] + [`choose`].
pub async fn select(s: &AppSettings) -> Result<Selection> {
    choose(s, &list(s, false).await)
}

// ---------- official builds (install / remove) ----------

#[derive(Debug, Clone, Serialize)]
pub struct Offer {
    /// cpu, vulkan, cuda-13, cuda-12, rocm, sycl, openvino
    pub variant: String,
    pub label: String,
    pub tag: String,
    /// Main archive, then extra ones (CUDA runtime libraries).
    pub assets: Vec<Asset>,
    pub size: u64,
    pub recommended: bool,
    /// Why it is (not) recommended for this PC.
    pub note: String,
    pub installed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: Option<String>,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

/// What this PC has, to recommend builds.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Hardware {
    pub nvidia: bool,
    /// NVIDIA driver major version (CUDA 13 needs 580+).
    pub nvidia_driver: Option<u32>,
    pub amd: bool,
    pub intel: bool,
}

pub fn hardware() -> Hardware {
    let mut h = Hardware::default();
    if let Ok(t) = std::fs::read_to_string("/proc/driver/nvidia/version") {
        h.nvidia = true;
        h.nvidia_driver = t.split_whitespace().find_map(|w| w.split('.').next().filter(|_| w.contains('.')).and_then(|m| m.parse().ok()).filter(|m: &u32| *m > 200));
    }
    if let Ok(rd) = std::fs::read_dir("/sys/class/drm") {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if !n.starts_with("card") || n.contains('-') {
                continue;
            }
            match std::fs::read_to_string(e.path().join("device/vendor")).unwrap_or_default().trim() {
                "0x1002" => h.amd = true,
                "0x8086" => h.intel = true,
                "0x10de" => h.nvidia = true,
                _ => {}
            }
        }
    }
    h
}

fn arch_suffix() -> &'static str {
    if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" }
}

/// Variant key of an official asset name for this architecture, if it's one we offer.
fn variant_of(name: &str, tag: &str) -> Option<&'static str> {
    let rest = name.strip_prefix(&format!("llama-{tag}-bin-ubuntu-"))?.strip_suffix(&format!("{}.tar.gz", arch_suffix()))?;
    let rest = rest.trim_end_matches('-');
    Some(match rest {
        "" => "cpu",
        "vulkan" => "vulkan",
        r if r.starts_with("cuda-13") => "cuda-13",
        r if r.starts_with("cuda-12") => "cuda-12",
        r if r.starts_with("rocm") => "rocm",
        "sycl-fp16" => "sycl",
        r if r.starts_with("openvino") => "openvino",
        _ => return None,
    })
}

fn offer_meta(variant: &str, hw: &Hardware) -> (String, bool, String) {
    match variant {
        "cpu" => ("CPU only".into(), !hw.nvidia && !hw.amd && !hw.intel, "Runs on any x86-64/ARM64 PC, no GPU needed; picks the best CPU code path at load".into()),
        "vulkan" => (
            "Vulkan (AMD, Intel, NVIDIA)".into(),
            !hw.nvidia,
            if hw.nvidia { "Works on your GPU too, but CUDA is usually faster on NVIDIA".into() } else { "The broadest GPU option: AMD, Intel and NVIDIA through the normal graphics driver".into() },
        ),
        "cuda-13" => (
            "CUDA 13 (NVIDIA)".into(),
            hw.nvidia && hw.nvidia_driver.is_none_or(|d| d >= 580),
            match hw.nvidia_driver {
                Some(d) if d < 580 => format!("Needs NVIDIA driver 580+ (you have {d}); use CUDA 12"),
                _ if hw.nvidia => "Fastest on NVIDIA; the CUDA runtime libraries are included".into(),
                _ => "For NVIDIA GPUs (none found)".into(),
            },
        ),
        "cuda-12" => ("CUDA 12 (NVIDIA, older drivers)".into(), hw.nvidia && hw.nvidia_driver.is_some_and(|d| d < 580), "For NVIDIA drivers older than 580".into()),
        "rocm" => ("ROCm (AMD)".into(), false, if hw.amd { "Needs the ROCm libraries installed; Vulkan is the easier choice on AMD".into() } else { "For AMD GPUs (none found)".into() }),
        "sycl" => ("SYCL (Intel)".into(), false, if hw.intel { "Needs Intel's oneAPI runtime installed; Vulkan is the easier choice".into() } else { "For Intel GPUs (none found)".into() }),
        "openvino" => ("OpenVINO (Intel)".into(), false, "Needs Intel's OpenVINO runtime installed".into()),
        _ => (variant.into(), false, String::new()),
    }
}

/// Official builds of the newest llama.cpp release that has them, for this PC.
pub async fn offers(http: &reqwest::Client) -> Result<Vec<Offer>> {
    let rels: Vec<GhRelease> = http
        .get("https://api.github.com/repos/ggml-org/llama.cpp/releases")
        .query(&[("per_page", "10")])
        .header("Accept", "application/vnd.github+json")
        .send()
        .await?
        .error_for_status()
        .context("GitHub releases")?
        .json()
        .await?;
    let rel = rels
        .into_iter()
        .find(|r| r.tag_name.starts_with('b') && r.assets.iter().any(|a| variant_of(&a.name, &r.tag_name) == Some("cpu")))
        .context("no llama.cpp release with Linux builds found")?;
    let hw = hardware();
    let order = ["cuda-13", "vulkan", "cpu", "cuda-12", "rocm", "sycl", "openvino"];
    let mut out = Vec::new();
    for v in order {
        let Some(a) = rel.assets.iter().find(|a| variant_of(&a.name, &rel.tag_name) == Some(v)) else { continue };
        let mut assets = vec![to_asset(a)];
        if v.starts_with("cuda") {
            // CUDA builds need the matching cudart bundle unless the toolkit is installed.
            let want = format!("cudart-{}", a.name);
            if let Some(c) = rel.assets.iter().find(|x| x.name == want) {
                assets.push(to_asset(c));
            }
        }
        let (label, recommended, note) = offer_meta(v, &hw);
        out.push(Offer {
            installed: runtimes_dir().join(format!("{}-{v}", rel.tag_name)).join("llama-server").is_file(),
            size: assets.iter().map(|a| a.size).sum(),
            variant: v.into(),
            label,
            tag: rel.tag_name.clone(),
            assets,
            recommended,
            note,
        });
    }
    Ok(out)
}

fn to_asset(a: &GhAsset) -> Asset {
    Asset {
        name: a.name.clone(),
        url: a.browser_download_url.clone(),
        size: a.size,
        sha256: a.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).map(str::to_lowercase),
    }
}

fn safe_name(s: &str) -> bool {
    !s.is_empty() && s.len() < 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) && !s.starts_with('.')
}

/// Unpack a `.tar.gz` into `dest`, dropping the archive's top folder. Refuses
/// paths that escape `dest` (absolute, `..`), links pointing outside it, and
/// anything but files, folders and links.
pub fn extract(archive: &Path, dest: &Path) -> Result<()> {
    let f = std::fs::File::open(archive)?;
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(f));
    ar.set_preserve_permissions(false);
    ar.set_overwrite(true);
    std::fs::create_dir_all(dest)?;
    for e in ar.entries()? {
        let mut e = e?;
        let path = e.path()?.into_owned();
        let mut comps = path.components();
        comps.next(); // top folder (llama-b12992/)
        let rel: PathBuf = comps.as_path().to_path_buf();
        if rel.as_os_str().is_empty() {
            continue;
        }
        if rel.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
            bail!("unsafe path in archive: {}", path.display());
        }
        let kind = e.header().entry_type();
        if kind.is_symlink() || kind.is_hard_link() {
            let target = e.link_name()?.context("link without target")?.into_owned();
            if target.is_absolute() || target.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                bail!("unsafe link in archive: {} -> {}", path.display(), target.display());
            }
        } else if !(kind.is_file() || kind.is_dir()) {
            continue;
        }
        let out = dest.join(&rel);
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p)?;
        }
        if kind.is_hard_link() {
            let target = e.link_name()?.unwrap().into_owned();
            let mut t = target.components();
            t.next();
            std::fs::hard_link(dest.join(t.as_path()), &out).or_else(|_| std::fs::copy(dest.join(t.as_path()), &out).map(|_| ()))?;
            continue;
        }
        e.unpack(&out)?;
        if kind.is_file() {
            use std::os::unix::fs::PermissionsExt;
            let exec = e.header().mode().unwrap_or(0o644) & 0o111 != 0;
            std::fs::set_permissions(&out, std::fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 }))?;
        }
    }
    Ok(())
}

/// Download (sha256-checked, resumable) and install an official build.
/// `progress(done, total)`. Returns the install folder.
pub async fn install(
    http: &reqwest::Client,
    offer: &Offer,
    cancel: &tokio_util::sync::CancellationToken,
    progress: impl Fn(u64, u64) + Send + Sync + Clone + 'static,
) -> Result<PathBuf> {
    anyhow::ensure!(safe_name(&offer.tag) && safe_name(&offer.variant), "bad release name");
    let root = runtimes_dir();
    let dl = root.join(".downloads");
    std::fs::create_dir_all(&dl)?;
    let total: u64 = offer.assets.iter().map(|a| a.size).sum();
    let mut before = 0;
    let mut files = Vec::new();
    for a in &offer.assets {
        anyhow::ensure!(safe_name(&a.name), "bad asset name");
        anyhow::ensure!(a.url.starts_with("https://github.com/ggml-org/llama.cpp/releases/download/"), "unexpected download URL");
        let sha = a.sha256.clone().context("GitHub published no checksum for this build; not installing it")?;
        let job = crate::fetch::Job { url: a.url.clone(), dest: dl.join(&a.name), size: a.size, sha256: Some(sha), headers: Vec::new() };
        let p = progress.clone();
        let base = before;
        crate::fetch::download(http, &job, 4, cancel, move |d| p(base + d, total)).await?;
        before += a.size;
        files.push(job.dest);
    }
    let name = format!("{}-{}", offer.tag, offer.variant);
    let staging = root.join(format!(".{name}.partial"));
    let _ = std::fs::remove_dir_all(&staging);
    let staged = files.clone();
    let st = staging.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        for f in &staged {
            extract(f, &st)?;
        }
        anyhow::ensure!(st.join("llama-server").is_file(), "the archive has no llama-server");
        Ok(())
    })
    .await??;
    let dest = root.join(&name);
    if dest.exists() {
        std::fs::remove_dir_all(&dest)?;
    }
    std::fs::rename(&staging, &dest)?;
    for f in files {
        let _ = std::fs::remove_file(f);
    }
    Ok(dest)
}

/// Remove a Kestrel-managed runtime (only folders inside the runtimes dir).
pub fn remove(id_or_dir: &Path) -> Result<u64> {
    let root = runtimes_dir().canonicalize().context("no runtimes installed")?;
    let dir = id_or_dir.canonicalize().context("runtime not found")?;
    let dir = if dir.is_file() { dir.parent().map(Path::to_path_buf).context("bad path")? } else { dir };
    anyhow::ensure!(dir.parent() == Some(root.as_path()), "only runtimes Kestrel installed can be removed here");
    let size = dir_size(&dir);
    std::fs::remove_dir_all(&dir)?;
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "ggml_cuda_init: found 1 CUDA devices\nload_backend: loaded CUDA backend from /x/libggml-cuda.so\nAvailable devices:\n  CUDA0: NVIDIA GeForce RTX 5070 Ti (15898 MiB, 14611 MiB free)\n  Vulkan0: NVIDIA GeForce RTX 5070 Ti (16303 MiB, 15000 MiB free)\n  Vulkan1: AMD Radeon Graphics (RADV RAPHAEL_MENDOCINO) (2048 MiB, 1900 MiB free)\n";

    #[test]
    fn parses_devices() {
        let d = parse_devices(OUT);
        assert_eq!(d.len(), 3);
        assert_eq!((d[0].name.as_str(), d[0].backend.as_str(), d[0].total_mib, d[0].free_mib), ("CUDA0", "cuda", 15898, 14611));
        assert_eq!(d[2].backend, "vulkan");
        assert_eq!(d[2].description, "AMD Radeon Graphics (RADV RAPHAEL_MENDOCINO)");
        assert!(parse_devices("Available devices:\n").is_empty());
        assert_eq!(kind_of("ROCm0"), "rocm");
        assert_eq!(kind_of("HIP1"), "rocm");
    }

    fn rt(id: &str, source: &str, version: &str, devs: &[(&str, &str)]) -> Runtime {
        Runtime {
            id: id.into(),
            label: id.into(),
            source: source.into(),
            server: PathBuf::from(id),
            workdir: None,
            version: version.into(),
            backends: vec![],
            devices: devs
                .iter()
                .map(|(n, desc)| Device { name: n.to_string(), backend: kind_of(n), description: desc.to_string(), total_mib: 8000, free_mib: 7000 })
                .collect(),
            probe_error: None,
            fit_tool: None,
            managed_dir: None,
            size: 0,
        }
    }

    fn settings(runtime: &str, compute: &str, devices: &[&str]) -> AppSettings {
        AppSettings { runtime: runtime.into(), compute: compute.into(), devices: devices.iter().map(|s| s.to_string()).collect(), ..Default::default() }
    }

    #[test]
    fn auto_picks_cuda_and_narrows_devices() {
        let all = vec![
            rt("ollama#vulkan", "ollama", "", &[("Vulkan0", "rtx")]),
            rt("dl", "local", "7000", &[("CUDA0", "rtx"), ("Vulkan0", "rtx")]),
            rt("cpu", "kestrel", "b12992", &[]),
        ];
        let s = choose(&settings("", "auto", &[]), &all).unwrap();
        assert_eq!((s.runtime.id.as_str(), s.compute.as_str()), ("dl", "cuda"));
        // The same GPU must not be used twice (CUDA0 + Vulkan0).
        assert_eq!(s.device_arg.as_deref(), Some("CUDA0"));
    }

    #[test]
    fn explicit_backend_and_cpu() {
        let all = vec![rt("dl", "local", "7000", &[("CUDA0", "rtx"), ("Vulkan0", "rtx")]), rt("vk", "kestrel", "b12992", &[("Vulkan0", "rtx")])];
        let s = choose(&settings("", "vulkan", &[]), &all).unwrap();
        // Local build ranks above managed, and it has Vulkan too.
        assert_eq!((s.runtime.id.as_str(), s.device_arg.as_deref()), ("dl", Some("Vulkan0")));
        let s = choose(&settings("vk", "vulkan", &[]), &all).unwrap();
        assert_eq!((s.runtime.id.as_str(), s.device_arg), ("vk", None)); // everything it sees: no flag needed
        let s = choose(&settings("", "cpu", &[]), &all).unwrap();
        assert_eq!((s.compute.as_str(), s.device_arg.as_deref(), s.gpus.len()), ("cpu", Some("none"), 0));
        let e = choose(&settings("", "rocm", &[]), &all).unwrap_err().to_string();
        assert!(e.contains("ROCm"), "{e}");
        let e = choose(&settings("gone", "auto", &[]), &all).unwrap_err().to_string();
        assert!(e.contains("gone"), "{e}");
    }

    #[test]
    fn custom_devices() {
        let all = vec![rt("dl", "local", "7000", &[("Vulkan0", "rtx"), ("Vulkan1", "igpu"), ("CUDA0", "rtx")])];
        let s = choose(&settings("", "custom", &["Vulkan1"]), &all).unwrap();
        assert_eq!(s.device_arg.as_deref(), Some("Vulkan1"));
        assert!(choose(&settings("", "custom", &["Vulkan9"]), &all).is_err());
    }

    #[test]
    fn version_numbers() {
        assert_eq!(version_num("1.0.0-dev (build 12359, commit b1b770d90d)"), 12359);
        assert_eq!(version_num("b12992"), 12992);
        assert_eq!(version_num("7123 (af5c5834)"), 7123);
        assert_eq!(version_num(""), 0);
    }

    #[test]
    fn no_runtime_message() {
        let e = choose(&settings("", "auto", &[]), &[]).unwrap_err().to_string();
        assert!(e.contains("Install a runtime"), "{e}");
    }

    #[test]
    fn official_asset_names() {
        if arch_suffix() != "x64" {
            return;
        }
        let t = "b12992";
        assert_eq!(variant_of("llama-b12992-bin-ubuntu-x64.tar.gz", t), Some("cpu"));
        assert_eq!(variant_of("llama-b12992-bin-ubuntu-vulkan-x64.tar.gz", t), Some("vulkan"));
        assert_eq!(variant_of("llama-b12992-bin-ubuntu-cuda-13.5-x64.tar.gz", t), Some("cuda-13"));
        assert_eq!(variant_of("llama-b12992-bin-ubuntu-cuda-12.8-x64.tar.gz", t), Some("cuda-12"));
        assert_eq!(variant_of("llama-b12992-bin-ubuntu-rocm-10.0-x64.tar.gz", t), Some("rocm"));
        assert_eq!(variant_of("llama-b12992-bin-ubuntu-sycl-fp16-x64.tar.gz", t), Some("sycl"));
        assert_eq!(variant_of("llama-b12992-bin-ubuntu-sycl-fp32-x64.tar.gz", t), None);
        assert_eq!(variant_of("llama-b12992-bin-ubuntu-arm64.tar.gz", t), None);
        assert_eq!(variant_of("cudart-llama-b12992-bin-ubuntu-cuda-13.5-x64.tar.gz", t), None);
        assert_eq!(variant_of("llama-b12992-bin-win-cpu-x64.zip", t), None);
    }

    fn tgz(entries: impl FnOnce(&mut tar::Builder<flate2::write::GzEncoder<std::fs::File>>)) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let f = std::fs::File::create(d.path().join("a.tar.gz")).unwrap();
        let mut b = tar::Builder::new(flate2::write::GzEncoder::new(f, flate2::Compression::fast()));
        entries(&mut b);
        b.into_inner().unwrap().finish().unwrap();
        d
    }

    fn file(b: &mut tar::Builder<flate2::write::GzEncoder<std::fs::File>>, path: &str, mode: u32, data: &[u8]) {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(mode);
        h.set_entry_type(tar::EntryType::Regular);
        h.set_path(path).unwrap();
        h.set_cksum();
        b.append(&h, data).unwrap();
    }

    #[test]
    fn extracts_and_strips_top_folder() {
        use std::os::unix::fs::PermissionsExt;
        let d = tgz(|b| {
            file(b, "llama-b1/llama-server", 0o755, b"#!bin");
            file(b, "llama-b1/libggml-cpu-x64.so", 0o644, b"lib");
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            h.set_mode(0o777);
            b.append_link(&mut h, "llama-b1/libggml.so", "libggml-cpu-x64.so").unwrap();
        });
        let out = d.path().join("out");
        extract(&d.path().join("a.tar.gz"), &out).unwrap();
        assert_eq!(std::fs::read(out.join("llama-server")).unwrap(), b"#!bin");
        assert_eq!(out.join("llama-server").metadata().unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(std::fs::read(out.join("libggml.so")).unwrap(), b"lib");
    }

    #[test]
    fn refuses_escaping_links() {
        let d = tgz(|b| {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            b.append_link(&mut h, "llama-b1/evil", "/etc/passwd").unwrap();
        });
        assert!(extract(&d.path().join("a.tar.gz"), &d.path().join("out")).unwrap_err().to_string().contains("unsafe link"));
        let d = tgz(|b| {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            b.append_link(&mut h, "llama-b1/evil", "../../x").unwrap();
        });
        assert!(extract(&d.path().join("a.tar.gz"), &d.path().join("out")).is_err());
    }

    #[test]
    fn remove_only_inside_runtimes_dir() {
        let d = tempfile::tempdir().unwrap();
        assert!(remove(d.path()).is_err());
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// `cargo test -p kestrel-core --lib runtime::live -- --ignored --nocapture --test-threads=1`
    #[tokio::test]
    #[ignore]
    async fn probe_this_pc() {
        let s = AppSettings::default();
        for r in list(&s, true).await {
            println!("{:<60} {:<8} v{:<20} libs={:?} devs={:?} err={:?}", r.label, r.source, r.version, r.backends, r.devices.iter().map(|d| &d.name).collect::<Vec<_>>(), r.probe_error);
        }
        let sel = select(&s).await.unwrap();
        println!("auto -> {} / {} / --device {:?}", sel.runtime.label, sel.compute, sel.device_arg);
        println!("hardware {:?}", hardware());
    }

    /// Installs the official CPU build into a temp data dir, then probes it.
    #[tokio::test]
    #[ignore]
    async fn install_official_cpu() {
        let tmp = tempfile::tempdir().unwrap();
        crate::set_data_dir(tmp.path());
        let http = crate::fetch::client();
        let offers = offers(&http).await.unwrap();
        for o in &offers {
            println!("offer {:<9} {:<34} {:>6.0} MB rec={} {}", o.variant, o.label, o.size as f64 / 1e6, o.recommended, o.note);
        }
        let cpu = offers.iter().find(|o| o.variant == "cpu").unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        let dir = install(&http, cpu, &cancel, |_, _| {}).await.unwrap();
        assert!(dir.join("llama-server").is_file() && dir.join("llama-fit-params").is_file());
        let all = list(&AppSettings::default(), true).await;
        let r = all.iter().find(|r| r.source == "kestrel").expect("installed runtime listed");
        println!("installed: {} v{} devices={:?} err={:?} size={} MB", r.label, r.version, r.devices, r.probe_error, r.size / 1_000_000);
        assert!(r.probe_error.is_none(), "{:?}", r.probe_error);
        assert!(!r.version.is_empty());
        let freed = remove(&r.server).unwrap();
        assert!(freed > 0 && !dir.exists());
    }
}
