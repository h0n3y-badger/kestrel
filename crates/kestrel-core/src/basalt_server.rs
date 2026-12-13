//! Kestrel's bundled basalt: the runtime `packaging/install-basalt.sh` installs
//! (`~/.local/opt/basalt-kestrel`), the `.basalt` packs Kestrel finds, the
//! server config it writes for them, and the `basalt serve` process it runs.
//!
//! - **Runtime:** the Basalt settings folder, else `~/.local/opt/basalt-kestrel`,
//!   else a `basalt` on `PATH` (its folder's parent). A folder holds `bin/basalt`,
//!   `serve/` and the `.venv` its `uv sync` made.
//! - **Packs:** `*.basalt` under Kestrel's models folder and in the Hugging Face
//!   cache (`hf download` puts them in `hub/models--*/snapshots/<rev>/`), plus
//!   imported files that end in `.basalt`. Each one's alias is its file name
//!   without `.basalt`, lowercased.
//! - **Config:** one entry per pack. The model's Kestrel settings give its
//!   context (`num_ctx`, else 131072) and KV format (`kv_type`, else `int8` on
//!   the `qwen4exp` engine, which Basalt recommends there). `vision: dynamic`
//!   when the pack has a vision projector, `fit-max-tokens` (Kestrel's reply
//!   budget can exceed the room a prompt leaves; basalt would refuse it), and
//!   "Keep models loaded for" as `idle-unload`. The server starts `lazy`.
//! - **Process:** `basalt serve --config <data>/basalt/basalt_config.json` on a
//!   free 127.0.0.1 port with a random API key (`--api-key-file`, 0600), in its
//!   own process group, dying with the app (`PR_SET_PDEATHSIG`). A changed
//!   config restarts it, but never under a running reply.

use crate::settings::{AppSettings, ModelSettings};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

/// Where `packaging/install-basalt.sh` installs the runtime, under `$HOME`.
pub const INSTALL_DIR: &str = ".local/opt/basalt-kestrel";
/// Context for a pack whose Kestrel settings leave it on Auto (basalt's own
/// default, 8192, is too short for tool use).
pub const DEFAULT_CTX: u64 = 131072;
/// How long `basalt serve` may take to register its models (not to load them:
/// the server starts lazy).
const START_TIMEOUT: Duration = Duration::from_secs(180);
const LOG_LINES: usize = 400;
const LOG_HEAD: usize = 120;

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_default()
}

/// The runtime folder (holding `bin/basalt`). A configured folder (or a path to
/// its `bin/basalt`) is the only candidate when given, so a typo is an error,
/// not a silent fallback.
pub fn find_install(configured: &str) -> Option<PathBuf> {
    let configured = configured.trim();
    let candidates: Vec<PathBuf> = if !configured.is_empty() {
        let p = PathBuf::from(crate::tools::policy::expand_home(configured, &home()));
        let dir = if p.is_file() { p.parent().and_then(Path::parent).map(Path::to_path_buf).unwrap_or(p) } else { p };
        vec![dir]
    } else {
        let mut v = vec![home().join(INSTALL_DIR)];
        v.extend(crate::llamacpp::path_dirs().into_iter().filter(|d| d.join("basalt").is_file()).filter_map(|d| d.parent().map(Path::to_path_buf)));
        v
    };
    candidates.into_iter().find(|d| d.join("bin/basalt").is_file() && d.join("serve").is_dir())
}

// ---------- packs ----------

/// A `.basalt` model file.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Pack {
    /// The name the server reports and chats use.
    pub alias: String,
    /// The model's own name (`meta.name`).
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    /// `general.architecture` (the engine: `qwen4exp`, ...).
    pub arch: String,
    /// It has a vision projector (`vision/mmproj`).
    pub vision: bool,
}

const MAGIC: &[u8; 8] = b"BASALTMF";
const HEADER_BYTES: usize = 64 << 10;
const SECTION_BYTES: usize = 128;
/// `meta` is JSON (12 MB on Qwen4, most of it the tensor list); more than this
/// is not a meta section we want to parse.
const META_MAX: u64 = 256 << 20;

/// Reads a pack's header (version 2: 64-byte file header, then 128-byte entries
/// of a NUL-padded 64-byte name, offset, size and SHA-256) and its `meta`.
pub fn read_pack(path: &Path) -> Result<Pack> {
    let md = std::fs::metadata(path)?;
    let key = (md.len(), md.modified().unwrap_or(SystemTime::UNIX_EPOCH));
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, ((u64, SystemTime), Pack)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some((k, p)) = cache.lock().unwrap().get(path) {
        if *k == key {
            return Ok(p.clone());
        }
    }
    let mut f = std::fs::File::open(path)?;
    let mut h = vec![0u8; HEADER_BYTES];
    f.read_exact(&mut h).context("reading the header")?;
    if &h[..8] != MAGIC {
        bail!("not a .basalt file");
    }
    let u32_at = |o: usize| u32::from_le_bytes(h[o..o + 4].try_into().unwrap());
    let u64_at = |o: usize| u64::from_le_bytes(h[o..o + 8].try_into().unwrap());
    let version = u32_at(8);
    if version != 2 {
        bail!("file version {version} (basalt reads 2; convert it with basalt's tools/migrations)");
    }
    let n = (u32_at(12) as usize).min((HEADER_BYTES - 64) / SECTION_BYTES);
    let mut sections = HashMap::new();
    for i in 0..n {
        let o = 64 + i * SECTION_BYTES;
        let name = &h[o..o + 64];
        let name = String::from_utf8_lossy(&name[..name.iter().position(|b| *b == 0).unwrap_or(64)]).into_owned();
        sections.insert(name, (u64_at(o + 64), u64_at(o + 72)));
    }
    let (mut name, mut arch) = (String::new(), String::new());
    if let Some(&(off, bytes)) = sections.get("meta").filter(|(_, b)| *b <= META_MAX) {
        use std::io::{Seek, SeekFrom};
        f.seek(SeekFrom::Start(off))?;
        let mut buf = vec![0u8; bytes as usize];
        f.read_exact(&mut buf).context("reading meta")?;
        if let Ok(m) = serde_json::from_slice::<Value>(&buf) {
            name = m["name"].as_str().unwrap_or_default().to_string();
            arch = m["gguf_kv"]["general.architecture"].as_str().unwrap_or_default().to_string();
        }
    }
    let pack = Pack {
        alias: alias_of(path),
        name,
        path: path.to_path_buf(),
        size: md.len(),
        arch,
        vision: sections.contains_key("vision/mmproj"),
    };
    cache.lock().unwrap().insert(path.to_path_buf(), (key, pack.clone()));
    Ok(pack)
}

/// `Qwen4-35B-A3B-NVFP4.basalt` → `qwen4-35b-a3b-nvfp4`.
pub fn alias_of(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn is_pack(p: &Path) -> bool {
    p.extension().is_some_and(|e| e == "basalt")
}

/// `*.basalt` up to `depth` folders down, skipping hidden folders.
fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let hidden = e.file_name().to_string_lossy().starts_with('.');
        // Follow links: the HF cache's snapshot files are links into blobs/.
        let Ok(md) = std::fs::metadata(&p) else { continue };
        if md.is_dir() {
            if depth > 0 && !hidden {
                walk(&p, depth - 1, out);
            }
        } else if md.is_file() && is_pack(&p) {
            out.push(p);
        }
    }
}

/// The snapshot folders of each cached repo: the one `refs/main` names, else all.
fn hf_snapshots(hub: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    let Ok(rd) = std::fs::read_dir(hub) else { return v };
    for e in rd.flatten() {
        let repo = e.path();
        if !e.file_name().to_string_lossy().starts_with("models--") {
            continue;
        }
        let snaps = repo.join("snapshots");
        let main = std::fs::read_to_string(repo.join("refs/main")).ok().map(|s| snaps.join(s.trim()));
        match main.filter(|m| m.is_dir()) {
            Some(m) => v.push(m),
            None => v.extend(std::fs::read_dir(&snaps).into_iter().flatten().flatten().map(|e| e.path())),
        }
    }
    v
}

/// Every pack Kestrel offers: its models folder, the Hugging Face cache, and
/// imported files. An alias already taken (the same file name twice) keeps the
/// first; files that aren't readable packs are skipped.
pub fn scan_packs(s: &AppSettings) -> Vec<Pack> {
    let mut files = Vec::new();
    walk(&crate::backend::models_dir(s), 4, &mut files);
    if let Some(hf) = crate::hf_auth::hf_home() {
        let hub = std::env::var_os("HF_HUB_CACHE").filter(|p| !p.is_empty()).map(PathBuf::from).unwrap_or_else(|| hf.join("hub"));
        for snap in hf_snapshots(&hub) {
            walk(&snap, 2, &mut files);
        }
    }
    files.extend(s.imported_files.iter().map(PathBuf::from).filter(|p| is_pack(p) && p.is_file()));
    let mut seen_alias = std::collections::HashSet::new();
    let mut seen_file = std::collections::HashSet::new();
    let mut packs = Vec::new();
    for f in files {
        let real = std::fs::canonicalize(&f).unwrap_or_else(|_| f.clone());
        if !seen_file.insert(real) {
            continue;
        }
        if let Ok(p) = read_pack(&f) {
            if seen_alias.insert(p.alias.clone()) {
                packs.push(p);
            }
        }
    }
    packs
}

// ---------- config ----------

/// KV formats basalt takes (each model accepts its own subset; basalt names
/// the right ones when it refuses one).
pub const KV_FORMATS: &[&str] = &["fp16", "int8", "nvfp4", "k8v4", "k8v5", "fp8", "f32"];

/// The server config for `packs`, without the port (it changes per start, and
/// the rest decides whether a running server is still current).
pub fn config(packs: &[Pack], settings_of: impl Fn(&str) -> ModelSettings, s: &AppSettings) -> Value {
    let idle = crate::llamacpp::parse_keep(&s.keep_alive).map(|d| d.as_secs().max(1));
    let models: Vec<Value> = packs
        .iter()
        .map(|p| {
            let ms = settings_of(&p.alias);
            let mut e = Map::new();
            e.insert("model".into(), json!(p.path));
            e.insert("alias".into(), json!(p.alias));
            e.insert("max-context".into(), json!(ms.num_ctx.filter(|c| *c > 0).unwrap_or(DEFAULT_CTX)));
            let kv = ms.kv_type.filter(|k| KV_FORMATS.contains(&k.as_str())).or_else(|| (p.arch == "qwen4exp").then(|| "int8".to_string()));
            if let Some(kv) = kv {
                e.insert("kv".into(), json!(kv));
            }
            if p.vision {
                e.insert("vision".into(), json!("dynamic"));
            }
            e.insert("fit-max-tokens".into(), json!(true));
            if let Some(secs) = idle {
                e.insert("idle-unload".into(), json!(secs));
            }
            Value::Object(e)
        })
        .collect();
    json!({
        "version": 2,
        "models": models,
        "server": { "host": "127.0.0.1", "lazy": true },
    })
}

/// Kestrel's basalt folder: config, key file, totals.
pub fn state_dir() -> PathBuf {
    crate::hf_auth::data_dir().join("basalt")
}

pub fn config_path() -> PathBuf {
    state_dir().join("basalt_config.json")
}

// ---------- process ----------

/// A `basalt serve` Kestrel started.
pub struct Running {
    child: tokio::sync::Mutex<Child>,
    pub pid: Option<u32>,
    pub url: String,
    pub key: String,
    pub install: PathBuf,
    /// The config it runs, without the port.
    config: String,
    pub started: Instant,
}

impl Running {
    pub fn alive(&self) -> bool {
        match self.child.try_lock() {
            Ok(mut c) => matches!(c.try_wait(), Ok(None)),
            Err(_) => true, // being stopped or waited on right now
        }
    }

    /// SIGTERM to the group (the server sends QUIT to its engine), then SIGKILL.
    async fn stop(&self) {
        let mut c = self.child.lock().await;
        if let Some(pid) = self.pid {
            unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
            if tokio::time::timeout(Duration::from_secs(20), c.wait()).await.is_ok() {
                return;
            }
            unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
        }
        let _ = c.kill().await;
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub install: Option<String>,
    pub running: bool,
    pub url: Option<String>,
    pub pid: Option<u32>,
    pub uptime_secs: u64,
    pub config_path: String,
    /// The last start's error, if it failed.
    pub error: Option<String>,
    pub packs: Vec<Pack>,
}

/// Owns the managed server: at most one, restarted when its config changes.
#[derive(Default)]
pub struct Supervisor {
    current: Mutex<Option<Arc<Running>>>,
    starting: tokio::sync::Mutex<()>,
    log: Arc<Mutex<VecDeque<String>>>,
    log_head: Arc<Mutex<Vec<String>>>,
    error: Mutex<Option<String>>,
}

impl Supervisor {
    /// The server if it is up.
    pub fn current(&self) -> Option<Arc<Running>> {
        self.current.lock().unwrap().clone().filter(|r| r.alive())
    }

    pub fn last_error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }

    /// What it printed: the start (always kept) and the last `n` lines.
    pub fn log_tail(&self, n: usize) -> Vec<String> {
        let mut out = self.log_head.lock().unwrap().clone();
        let l = self.log.lock().unwrap();
        if !l.is_empty() {
            out.push(format!("… (last {} lines)", l.len().min(n)));
            out.extend(l.iter().skip(l.len().saturating_sub(n)).cloned());
        }
        out
    }

    /// The server for `config`: the running one when it is current (or when
    /// `busy`, a reply is streaming from it), else a fresh start.
    pub async fn ensure(&self, install: &Path, config: &Value, busy: bool) -> Result<Arc<Running>> {
        let _g = self.starting.lock().await;
        let text = config.to_string();
        if let Some(r) = self.current() {
            if (r.config == text && r.install == install) || busy {
                return Ok(r);
            }
        }
        self.stop_locked().await;
        match self.start(install, config, text).await {
            Ok(r) => {
                *self.error.lock().unwrap() = None;
                *self.current.lock().unwrap() = Some(r.clone());
                Ok(r)
            }
            Err(e) => {
                *self.error.lock().unwrap() = Some(format!("{e:#}"));
                Err(e)
            }
        }
    }

    pub async fn stop(&self) {
        let _g = self.starting.lock().await;
        self.stop_locked().await;
    }

    async fn stop_locked(&self) {
        let r = self.current.lock().unwrap().take();
        if let Some(r) = r {
            r.stop().await;
        }
    }

    async fn start(&self, install: &Path, config: &Value, text: String) -> Result<Arc<Running>> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
        let dir = state_dir();
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let key = uuid::Uuid::new_v4().simple().to_string() + &uuid::Uuid::new_v4().simple().to_string();
        let write = |path: &Path, data: &[u8]| -> Result<()> {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            f.write_all(data)?;
            Ok(())
        };
        let key_file = dir.join("api-key");
        write(&key_file, key.as_bytes())?;
        let mut full = config.clone();
        full["server"]["port"] = json!(port);
        let cfg = config_path();
        write(&cfg, serde_json::to_string_pretty(&full)?.as_bytes())?;

        let bin = install.join("bin/basalt");
        let mut cmd = Command::new(&bin);
        cmd.arg("serve")
            .arg("--config")
            .arg(&cfg)
            .arg("--api-key-file")
            .arg(&key_file)
            .current_dir(install)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("PYTHONUNBUFFERED", "1")
            .process_group(0)
            .kill_on_drop(true);
        #[cfg(target_os = "linux")]
        unsafe {
            // Die with the app (SIGTERM: the server stops its engine on the way out).
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        self.log.lock().unwrap().clear();
        self.log_head.lock().unwrap().clear();
        let mut child = cmd.spawn().with_context(|| format!("starting {}", bin.display()))?;
        for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn tokio::io::AsyncRead + Unpin + Send>), child.stderr.take().map(|p| Box::new(p) as _)]
            .into_iter()
            .flatten()
        {
            let (log, head) = (self.log.clone(), self.log_head.clone());
            tokio::spawn(async move {
                let mut lines = BufReader::new(pipe).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    {
                        let mut h = head.lock().unwrap();
                        if h.len() < LOG_HEAD {
                            h.push(l);
                            continue;
                        }
                    }
                    let mut g = log.lock().unwrap();
                    if g.len() >= LOG_LINES {
                        g.pop_front();
                    }
                    g.push_back(l);
                }
            });
        }
        let r = Arc::new(Running {
            pid: child.id(),
            child: tokio::sync::Mutex::new(child),
            url: format!("http://127.0.0.1:{port}"),
            key,
            install: install.to_path_buf(),
            config: text,
            started: Instant::now(),
        });
        if let Err(e) = self.wait_ready(&r).await {
            r.stop().await;
            return Err(e);
        }
        Ok(r)
    }

    /// Until `/health` answers 200 (it answers 503 while the models register).
    async fn wait_ready(&self, r: &Running) -> Result<()> {
        let http = reqwest::Client::builder().no_proxy().connect_timeout(Duration::from_secs(2)).timeout(Duration::from_secs(5)).build()?;
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Some(status) = r.child.lock().await.try_wait()? {
                bail!("basalt exited ({status}) while starting:\n{}", self.explain());
            }
            if let Ok(resp) = http.get(format!("{}/health", r.url)).bearer_auth(&r.key).send().await {
                if resp.status().is_success() {
                    return Ok(());
                }
            }
            if Instant::now() > deadline {
                bail!("basalt did not start in {} s:\n{}", START_TIMEOUT.as_secs(), self.explain());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// The lines that say why a start failed: errors first, else the last few.
    fn explain(&self) -> String {
        let all = self.log_tail(LOG_LINES);
        let errors: Vec<&String> = all.iter().filter(|l| l.contains("error") || l.contains("Error")).collect();
        if !errors.is_empty() {
            return errors.iter().rev().take(6).rev().map(|s| s.as_str()).collect::<Vec<_>>().join("\n");
        }
        all.iter().rev().take(10).rev().cloned().collect::<Vec<_>>().join("\n")
    }

    pub fn status(&self, s: &AppSettings) -> Status {
        let r = self.current();
        Status {
            install: find_install(&s.basalt_dir).map(|p| p.display().to_string()),
            running: r.is_some(),
            url: r.as_ref().map(|r| r.url.clone()),
            pid: r.as_ref().and_then(|r| r.pid),
            uptime_secs: r.as_ref().map(|r| r.started.elapsed().as_secs()).unwrap_or(0),
            config_path: config_path().display().to_string(),
            error: self.last_error(),
            packs: scan_packs(s),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_file(dir: &Path, name: &str, sections: &[(&str, &[u8])]) -> PathBuf {
        // Header, then each section right after it (real packs align to 2 MiB;
        // the reader only follows offsets).
        let mut h = vec![0u8; HEADER_BYTES];
        h[..8].copy_from_slice(MAGIC);
        h[8..12].copy_from_slice(&2u32.to_le_bytes());
        h[12..16].copy_from_slice(&(sections.len() as u32).to_le_bytes());
        let mut body = Vec::new();
        for (i, (n, data)) in sections.iter().enumerate() {
            let o = 64 + i * SECTION_BYTES;
            h[o..o + n.len()].copy_from_slice(n.as_bytes());
            h[o + 64..o + 72].copy_from_slice(&((HEADER_BYTES + body.len()) as u64).to_le_bytes());
            h[o + 72..o + 80].copy_from_slice(&(data.len() as u64).to_le_bytes());
            body.extend_from_slice(data);
        }
        let p = dir.join(name);
        std::fs::write(&p, [h, body].concat()).unwrap();
        p
    }

    #[test]
    fn reads_a_pack_header_and_meta() {
        let d = tempfile::tempdir().unwrap();
        let meta = br#"{"name":"Qwen4-35B-A3B","gguf_kv":{"general.architecture":"qwen4exp"}}"#;
        let p = pack_file(d.path(), "Qwen4-35B-A3B-NVFP4.basalt", &[("experts", b"xx"), ("vision/mmproj", b"v"), ("meta", meta)]);
        let pack = read_pack(&p).unwrap();
        assert_eq!(pack.alias, "qwen4-35b-a3b-nvfp4");
        assert_eq!((pack.name.as_str(), pack.arch.as_str(), pack.vision), ("Qwen4-35B-A3B", "qwen4exp", true));
        let no_vision = pack_file(d.path(), "Text.basalt", &[("meta", br#"{"name":"T"}"#)]);
        let t = read_pack(&no_vision).unwrap();
        assert!(!t.vision && t.arch.is_empty());
        std::fs::write(d.path().join("junk.basalt"), vec![0u8; HEADER_BYTES]).unwrap();
        assert!(read_pack(&d.path().join("junk.basalt")).is_err());
    }

    #[test]
    fn scans_models_dir_and_hf_snapshots() {
        let d = tempfile::tempdir().unwrap();
        let models = d.path().join("models/sub");
        std::fs::create_dir_all(&models).unwrap();
        pack_file(&models, "A.basalt", &[("meta", b"{}")]);
        // A second copy of the same name elsewhere: the first one wins.
        let hub = d.path().join("hf/hub/models--org--repo");
        let snap = hub.join("snapshots/abc");
        std::fs::create_dir_all(&snap).unwrap();
        std::fs::create_dir_all(hub.join("refs")).unwrap();
        std::fs::write(hub.join("refs/main"), "abc\n").unwrap();
        pack_file(&snap, "B.basalt", &[("meta", b"{}")]);
        pack_file(&snap, "a.basalt", &[("meta", b"{}")]);
        // An older snapshot refs/main no longer names is skipped.
        let old = hub.join("snapshots/old");
        std::fs::create_dir_all(&old).unwrap();
        pack_file(&old, "Old.basalt", &[("meta", b"{}")]);
        let mut files = Vec::new();
        walk(&d.path().join("models"), 4, &mut files);
        for s in hf_snapshots(&d.path().join("hf/hub")) {
            walk(&s, 2, &mut files);
        }
        let names: Vec<String> = files.iter().map(|f| alias_of(f)).collect();
        assert!(names.contains(&"a".to_string()) && names.contains(&"b".to_string()));
        assert!(!names.contains(&"old".to_string()));
    }

    /// Live: the installed runtime and the first pack found, the way Kestrel
    /// runs them, with a reply cap far past the context (Kestrel's 256K budget
    /// on a 128K context was a 400). Loads a model: run by hand.
    ///   cargo test -p kestrel-core --lib basalt_server::tests::live -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn live_managed_server() {
        use futures_util::StreamExt;
        let s = AppSettings::default();
        let install = find_install("").expect("run packaging/install-basalt.sh");
        let packs = scan_packs(&s);
        let pack = packs.first().expect("no .basalt pack found").clone();
        eprintln!("packs: {:?}", packs.iter().map(|p| &p.alias).collect::<Vec<_>>());
        let cfg = config(&packs, |_| ModelSettings::default(), &s);
        let sup = Supervisor::default();
        let r = sup.ensure(&install, &cfg, false).await.unwrap_or_else(|e| panic!("{e:#}\n{}", sup.log_tail(40).join("\n")));
        // Same config: the same server.
        assert!(Arc::ptr_eq(&r, &sup.ensure(&install, &cfg, false).await.unwrap()));
        let b = crate::basalt::Basalt::new(&r.url, &r.key);
        // The key is required.
        let anon = crate::basalt::Basalt::new(&r.url, "");
        assert!(anon.models().await.is_err());
        let models = b.models().await.unwrap();
        assert!(models.iter().any(|m| m.id == pack.alias));
        b.load(&pack.alias).await.unwrap();
        let mut opts = Map::new();
        opts.insert("num_predict".into(), json!(256_000));
        opts.insert("temperature".into(), json!(0));
        let req = crate::ollama::ChatRequest {
            model: pack.alias.clone(),
            messages: vec![crate::ollama::Message::new("user", "Reply with the single word: ready")],
            tools: None,
            think: Some(json!(false)),
            options: opts,
            keep_alive: None,
            stream: true,
            tool_choice: None,
        };
        let mut st = b.chat_stream(&req).await.unwrap();
        let mut text = String::new();
        while let Some(c) = st.next().await {
            let c = c.unwrap();
            if let Some(m) = &c.message {
                text.push_str(&m.content);
            }
            if c.done {
                break;
            }
        }
        eprintln!("reply: {text:?}");
        assert!(text.to_lowercase().contains("ready"));
        drop(st);
        assert!(!b.busy());
        // A changed config restarts it on another port.
        let mut s2 = s.clone();
        s2.keep_alive = "5m".into();
        let r2 = sup.ensure(&install, &config(&packs, |_| ModelSettings::default(), &s2), false).await.unwrap();
        assert!(!Arc::ptr_eq(&r, &r2) && !r.alive());
        sup.stop().await;
        assert!(sup.current().is_none() && !r2.alive());
    }

    /// Live: a server without fit-max-tokens (an external one) refuses the
    /// oversized cap; the client retries with the room basalt names.
    #[tokio::test]
    #[ignore]
    async fn live_overflow_retry() {
        use futures_util::StreamExt;
        let s = AppSettings::default();
        let install = find_install("").expect("run packaging/install-basalt.sh");
        let packs: Vec<Pack> = scan_packs(&s).into_iter().take(1).collect();
        let mut cfg = config(&packs, |_| ModelSettings::default(), &s);
        cfg["models"][0].as_object_mut().unwrap().remove("fit-max-tokens");
        let sup = Supervisor::default();
        let r = sup.ensure(&install, &cfg, false).await.unwrap_or_else(|e| panic!("{e:#}"));
        let b = crate::basalt::Basalt::new(&r.url, &r.key);
        let mut opts = Map::new();
        opts.insert("num_predict".into(), json!(256_000));
        opts.insert("temperature".into(), json!(0));
        let req = crate::ollama::ChatRequest {
            model: packs[0].alias.clone(),
            messages: vec![crate::ollama::Message::new("user", "Reply with the single word: ready")],
            tools: None,
            think: Some(json!(false)),
            options: opts,
            keep_alive: None,
            stream: true,
            tool_choice: None,
        };
        let mut st = b.chat_stream(&req).await.unwrap_or_else(|e| panic!("{e:#}"));
        let mut text = String::new();
        while let Some(c) = st.next().await {
            let c = c.unwrap();
            if let Some(m) = &c.message {
                text.push_str(&m.content);
            }
            if c.done {
                break;
            }
        }
        drop(st);
        sup.stop().await;
        assert!(text.to_lowercase().contains("ready"), "{text:?}");
    }

    #[test]
    fn config_from_packs_and_settings() {
        let qwen = Pack { alias: "q".into(), name: "Q".into(), path: "/m/q.basalt".into(), size: 1, arch: "qwen4exp".into(), vision: true };
        let other = Pack { alias: "d".into(), name: "D".into(), path: "/m/d.basalt".into(), size: 1, arch: "deepseek4".into(), vision: false };
        let mut s = AppSettings::default();
        s.keep_alive = "30m".into();
        let cfg = config(&[qwen.clone(), other.clone()], |a| if a == "d" { ModelSettings { num_ctx: Some(65536), kv_type: Some("fp8".into()), ..Default::default() } } else { ModelSettings::default() }, &s);
        let q = &cfg["models"][0];
        assert_eq!((q["alias"].as_str(), q["max-context"].as_u64(), q["kv"].as_str(), q["vision"].as_str()), (Some("q"), Some(DEFAULT_CTX), Some("int8"), Some("dynamic")));
        assert_eq!((q["fit-max-tokens"].as_bool(), q["idle-unload"].as_u64()), (Some(true), Some(1800)));
        let d = &cfg["models"][1];
        assert_eq!((d["max-context"].as_u64(), d["kv"].as_str()), (Some(65536), Some("fp8")));
        assert!(d.get("vision").is_none());
        assert_eq!(cfg["server"]["lazy"], true);
        assert!(cfg["server"].get("port").is_none());
        // A llama.cpp KV name is not a basalt one: left to basalt's default.
        let cfg = config(&[other], |_| ModelSettings { kv_type: Some("q8_0".into()), ..Default::default() }, &s);
        assert!(cfg["models"][0].get("kv").is_none());
        // "Keep loaded forever" = no idle unload.
        s.keep_alive = "-1".into();
        let cfg = config(&[qwen], |_| ModelSettings::default(), &s);
        assert!(cfg["models"][0].get("idle-unload").is_none());
    }
}
