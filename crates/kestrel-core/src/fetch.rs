//! Fast, resumable file downloads (Hugging Face GGUFs, Ollama registry blobs).
//!
//! A file is fetched as 64 MiB chunks by several parallel ranged requests
//! (like Ollama's 16-part pulls), written in place into `<dest>.part`. Finished
//! chunks are recorded in `<dest>.part.json`, so pausing, quitting or a network
//! drop loses at most the chunks in flight. When all chunks are in, the sha256
//! is checked (when the source publishes one) and the file is renamed into place.
//! Redirect targets (signed CDN URLs) are resolved again on every resume.

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio_util::sync::CancellationToken;

pub const CHUNK: u64 = 64 << 20;

#[derive(Debug, Clone)]
pub struct Job {
    pub url: String,
    pub dest: PathBuf,
    pub size: u64,
    /// Lowercase hex sha256, if known.
    pub sha256: Option<String>,
    pub headers: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize, Default)]
struct PartState {
    url: String,
    size: u64,
    done: Vec<u64>,
}

fn state_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part.json");
    PathBuf::from(s)
}

pub fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// Bytes already on disk for a job (for showing progress before resuming).
pub fn already_have(dest: &Path) -> u64 {
    if dest.exists() {
        return dest.metadata().map(|m| m.len()).unwrap_or(0);
    }
    std::fs::read_to_string(state_path(dest))
        .ok()
        .and_then(|t| serde_json::from_str::<PartState>(&t).ok())
        .map(|s| s.done.iter().map(|&c| CHUNK.min(s.size.saturating_sub(c * CHUNK))).sum())
        .unwrap_or(0)
}

pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("kestrel/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()
        .expect("http client")
}

/// Download `job`, calling `progress(bytes_done)` as data arrives.
pub async fn download(
    http: &reqwest::Client,
    job: &Job,
    parallel: usize,
    cancel: &CancellationToken,
    progress: impl Fn(u64) + Send + Sync + 'static,
) -> Result<()> {
    if job.dest.exists() && job.dest.metadata()?.len() == job.size {
        // The right size isn't enough: check the hash when the source gave one,
        // and download again (replacing the file at the end) if it differs.
        let same = match &job.sha256 {
            Some(want) => sha256_file(&job.dest, cancel).await?.eq_ignore_ascii_case(want),
            None => true,
        };
        if same {
            progress(job.size);
            return Ok(());
        }
    }
    if let Some(d) = job.dest.parent() {
        std::fs::create_dir_all(d)?;
    }
    // Resolve redirects once (HF → CDN), so every chunk request goes straight there.
    // Anonymous first; the HF token is added only if huggingface.co answers 401/403,
    // reqwest drops it on the cross-host redirect, and CDN chunk requests never get it.
    let probe = crate::hf_auth::send(&job.url, || {
        let mut req = http.get(&job.url).header("Range", "bytes=0-0");
        for (k, v) in &job.headers {
            req = req.header(k, v);
        }
        req
    })
    .await?;
    // Only huggingface.co's own answer is explained (a CDN 403 is something else).
    if crate::hf_auth::is_hf_url(probe.url().as_str())
        && let Some(repo) = hf_repo_of(&job.url)
        && let Some(msg) = crate::hf_auth::explain(probe.status(), &repo)
    {
        bail!(msg);
    }
    let probe = probe.error_for_status().with_context(|| format!("GET {}", job.url))?;
    let final_url = probe.url().to_string();
    let ranged = probe.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    drop(probe);

    let sp = state_path(&job.dest);
    let pp = part_path(&job.dest);
    let mut state: PartState = std::fs::read_to_string(&sp).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    if state.size != job.size || !pp.exists() || !ranged {
        state = PartState { url: job.url.clone(), size: job.size, done: Vec::new() };
    }
    let file = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&pp)?;
    file.set_len(job.size)?;
    let file = Arc::new(file);
    let n_chunks = job.size.div_ceil(CHUNK).max(1);
    let todo: Vec<u64> = (0..n_chunks).filter(|c| !state.done.contains(c)).collect();
    let have = AtomicU64::new(state.done.iter().map(|&c| CHUNK.min(job.size - c * CHUNK)).sum());
    let have = Arc::new(have);
    let progress = Arc::new(progress);
    progress(have.load(Ordering::Relaxed));
    let state = Arc::new(std::sync::Mutex::new(state));

    if !ranged {
        // No range support: one plain stream.
        fetch_range(http, &final_url, &job.headers, 0, job.size, &file, &have, &*progress, cancel, false).await?;
    } else {
        let queue = Arc::new(std::sync::Mutex::new(todo.into_iter()));
        let workers = (0..parallel.max(1)).map(|_| {
            let (queue, file, have, progress, state, sp) = (queue.clone(), file.clone(), have.clone(), progress.clone(), state.clone(), sp.clone());
            let (url, headers, size) = (final_url.clone(), job.headers.clone(), job.size);
            async move {
                loop {
                    let next = queue.lock().unwrap().next();
                    let Some(c) = next else { return Ok::<(), anyhow::Error>(()) };
                    let start = c * CHUNK;
                    let len = CHUNK.min(size - start);
                    let mut tries = 0;
                    loop {
                        let before = have.load(Ordering::Relaxed);
                        match fetch_range(http, &url, &headers, start, len, &file, &have, &*progress, cancel, true).await {
                            Ok(()) => break,
                            Err(e) if cancel.is_cancelled() => return Err(e),
                            Err(e) => {
                                // Undo this chunk's partial count and retry.
                                let got = have.load(Ordering::Relaxed).saturating_sub(before);
                                have.fetch_sub(got.min(len), Ordering::Relaxed);
                                tries += 1;
                                if tries >= 5 {
                                    return Err(e);
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(500 * tries)).await;
                            }
                        }
                    }
                    let mut st = state.lock().unwrap();
                    st.done.push(c);
                    let _ = std::fs::write(&sp, serde_json::to_vec(&*st).unwrap_or_default());
                }
            }
        });
        let results = futures_util::future::join_all(workers).await;
        for r in results {
            r?;
        }
    }
    if cancel.is_cancelled() {
        bail!("paused");
    }
    file.sync_all()?;
    drop(file);
    if let Some(want) = &job.sha256 {
        let got = sha256_file(&pp, cancel).await?;
        if !got.eq_ignore_ascii_case(want) {
            let _ = std::fs::remove_file(&sp);
            let _ = std::fs::remove_file(&pp);
            bail!("checksum mismatch for {} (expected {want}, got {got}); the partial file was removed", job.dest.display());
        }
    }
    std::fs::rename(&pp, &job.dest)?;
    let _ = std::fs::remove_file(&sp);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn fetch_range(
    http: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    start: u64,
    len: u64,
    file: &std::fs::File,
    have: &AtomicU64,
    progress: &(dyn Fn(u64) + Send + Sync),
    cancel: &CancellationToken,
    ranged: bool,
) -> Result<()> {
    // Normally the CDN URL (never a token); huggingface.co itself only if it served
    // the file without redirecting, and then the token only after a 401/403.
    let resp = crate::hf_auth::send(url, || {
        let mut req = http.get(url);
        if ranged {
            req = req.header("Range", format!("bytes={}-{}", start, start + len - 1));
        }
        for (k, v) in headers {
            req = req.header(k, v);
        }
        req
    })
    .await?
    .error_for_status()?;
    if ranged && resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        bail!("server ignored the byte range");
    }
    let mut off = start;
    let mut body = resp.bytes_stream();
    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => bail!("paused"),
            n = body.next() => n,
        };
        let Some(chunk) = next else { break };
        let chunk = chunk?;
        // Never write past the range (or, unranged, the expected size): a
        // server sending more would overwrite other chunks or fill the disk.
        if off - start + chunk.len() as u64 > len {
            bail!("the server sent more than the expected {len} bytes");
        }
        file.write_all_at(&chunk, off)?;
        off += chunk.len() as u64;
        progress(have.fetch_add(chunk.len() as u64, Ordering::Relaxed) + chunk.len() as u64);
    }
    if off - start != len {
        bail!("short read ({} of {} bytes)", off - start, len);
    }
    Ok(())
}

pub async fn sha256_file(p: &Path, cancel: &CancellationToken) -> Result<String> {
    let p = p.to_path_buf();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut f = std::fs::File::open(&p)?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 4 << 20];
        loop {
            if cancel.is_cancelled() {
                bail!("paused");
            }
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
    })
    .await?
}

// ---------- names from users, models and registries ----------

/// One component of a repo name, or a tag: `[A-Za-z0-9][A-Za-z0-9._-]{0,127}`.
/// Names end up in paths under the models dir, so no `/`, `..` or leading dot.
pub fn valid_component(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=128).contains(&b.len()) && b[0].is_ascii_alphanumeric() && b.iter().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(c))
}

/// `org/name` on Hugging Face.
pub fn valid_hf_repo(repo: &str) -> bool {
    let parts: Vec<&str> = repo.split('/').collect();
    parts.len() == 2 && parts.iter().all(|p| valid_component(p))
}

/// `name` or `user/name` in the Ollama library.
pub fn valid_ollama_repo(repo: &str) -> bool {
    let parts: Vec<&str> = repo.split('/').collect();
    (1..=2).contains(&parts.len()) && parts.iter().all(|p| valid_component(p))
}

/// The hex of a `sha256:<64 lowercase hex>` digest.
pub fn sha256_digest(d: &str) -> Option<&str> {
    let hex = d.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))).then_some(hex)
}

// ---------- sources ----------

/// Files to fetch for a model, and where they go under the models dir.
#[derive(Debug, Clone)]
pub struct Plan {
    pub id: String,
    pub jobs: Vec<Job>,
    /// Sampling defaults to save beside the model (Ollama params layer).
    pub defaults: Option<serde_json::Value>,
}

impl Plan {
    pub fn total(&self) -> u64 {
        self.jobs.iter().map(|j| j.size).sum()
    }
}

#[derive(Deserialize)]
struct HfFile {
    path: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    lfs: Option<HfLfs>,
}
#[derive(Deserialize)]
struct HfLfs {
    size: u64,
    oid: String,
}

/// `hf.co/<org>/<repo>:<QUANT>`: that quant's GGUF (all split parts) plus the
/// repo's vision projector, if it has one (the smallest-precision F16 one).
pub async fn plan_hf(http: &reqwest::Client, models_dir: &Path, repo: &str, quant: &str) -> Result<Plan> {
    anyhow::ensure!(valid_hf_repo(repo), "repo must be org/name");
    let url = format!("https://huggingface.co/api/models/{repo}/tree/main");
    let resp = crate::hf_auth::send(&url, || http.get(&url).query(&[("recursive", "true")])).await?;
    let files: Vec<HfFile> = crate::hf_auth::check(resp, repo)?.json().await?;
    let listing: Vec<(String, u64)> = files.iter().map(|f| (f.path.clone(), f.lfs.as_ref().map(|l| l.size).unwrap_or(f.size))).collect();
    let g = crate::hub::group_quants(repo, &listing);
    let q = g.quants.iter().find(|q| q.quant.eq_ignore_ascii_case(quant)).with_context(|| format!("{repo} has no {quant} file"))?;
    let mut wanted: Vec<String> = q.files.clone();
    wanted.sort();
    // Prefer an F16 projector, else the first one.
    if let Some(mm) = g.mmproj.iter().find(|m| m.to_lowercase().contains("f16")).or(g.mmproj.first()) {
        wanted.push(mm.clone());
    }
    let dir = models_dir.join(repo);
    let mut jobs = Vec::new();
    for path in &wanted {
        let f = files.iter().find(|f| &f.path == path).context("file vanished from listing")?;
        anyhow::ensure!(!path.contains(".."), "bad path in repo");
        // Only the last component is used, and it must be a plain .gguf name.
        let base = path.rsplit('/').next().unwrap_or(path);
        anyhow::ensure!(valid_component(base) && base.to_ascii_lowercase().ends_with(".gguf"), "bad file name {base:?} in repo");
        let sha256 = match &f.lfs {
            Some(l) => Some(sha256_digest(&format!("sha256:{}", l.oid)).with_context(|| format!("bad checksum {:?} for {base}", l.oid))?.to_string()),
            None => None,
        };
        let size = f.lfs.as_ref().map(|l| l.size).unwrap_or(f.size);
        anyhow::ensure!(size > 0, "{base} has no size in the listing");
        jobs.push(Job { url: format!("https://huggingface.co/{repo}/resolve/main/{}", urlencode_path(path)), dest: dir.join(base), size, sha256, headers: Vec::new() });
    }
    let first = q.files.iter().min().unwrap();
    let stem = first.rsplit('/').next().unwrap().trim_end_matches(".gguf");
    let stem = regex::Regex::new(r"-\d{5}-of-\d{5}$").unwrap().replace(stem, "").into_owned();
    Ok(Plan { id: format!("{repo}/{stem}"), jobs, defaults: None })
}

/// `org/repo` from `https://huggingface.co/org/repo/resolve/...`.
fn hf_repo_of(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    let mut seg = u.path_segments()?;
    let (org, name) = (seg.next()?, seg.next()?);
    (!org.is_empty() && !name.is_empty()).then(|| format!("{org}/{name}"))
}

fn urlencode_path(p: &str) -> String {
    p.split('/')
        .map(|seg| {
            seg.bytes()
                .map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
                    _ => format!("%{b:02X}"),
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// An Ollama library model (`qwen3:8b`, `user/model:tag`) straight from the
/// registry, without Ollama: the GGUF layer, the projector, and the params.
pub async fn plan_ollama(http: &reqwest::Client, models_dir: &Path, name: &str) -> Result<Plan> {
    plan_ollama_at(http, "https://registry.ollama.ai/v2", models_dir, name).await
}

async fn plan_ollama_at(http: &reqwest::Client, base: &str, models_dir: &Path, name: &str) -> Result<Plan> {
    let (repo, tag) = name.split_once(':').unwrap_or((name, "latest"));
    // Both end up in paths under the models dir (`qwen3:x/../../..` must not).
    anyhow::ensure!(valid_ollama_repo(repo) && valid_component(tag), "bad model name {name:?}");
    let repo_path = if repo.contains('/') { repo.to_string() } else { format!("library/{repo}") };
    let m: serde_json::Value = http
        .get(format!("{base}/{repo_path}/manifests/{tag}"))
        .header("Accept", "application/vnd.docker.distribution.manifest.v2+json")
        .send()
        .await?
        .error_for_status()
        .with_context(|| format!("{name} not found in the Ollama library"))?
        .json()
        .await?;
    let layers = m["layers"].as_array().context("bad manifest")?;
    let short = repo.rsplit('/').next().unwrap();
    let dir = models_dir.join("ollama").join(repo);
    let mut jobs = Vec::new();
    let mut defaults = None;
    for l in layers {
        let media = l["mediaType"].as_str().unwrap_or_default();
        let digest = l["digest"].as_str().unwrap_or_default();
        let size = l["size"].as_u64().unwrap_or(0);
        let wanted = matches!(media, "application/vnd.ollama.image.model" | "application/vnd.ollama.image.projector" | "application/vnd.ollama.image.params");
        if !wanted {
            continue;
        }
        // Every blob we fetch is checked against its digest, so it must be one.
        let sha = sha256_digest(digest).with_context(|| format!("bad layer digest {digest:?} in the manifest"))?.to_string();
        let url = format!("{base}/{repo_path}/blobs/{digest}");
        match media {
            "application/vnd.ollama.image.model" | "application/vnd.ollama.image.projector" => {
                anyhow::ensure!(size > 0, "layer {digest} has no size in the manifest");
                let file = if media.ends_with(".model") { format!("{short}-{tag}.gguf") } else { format!("mmproj-{short}-{tag}.gguf") };
                jobs.push(Job { url, dest: dir.join(file), size, sha256: Some(sha), headers: vec![] })
            }
            "application/vnd.ollama.image.params" => {
                defaults = small_verified_json(http, &url, &sha).await;
            }
            _ => {}
        }
    }
    anyhow::ensure!(!jobs.is_empty(), "{name} has no GGUF weights (not a llama.cpp model)");
    Ok(Plan { id: format!("ollama/{repo}/{short}-{tag}"), jobs, defaults })
}

/// A small JSON blob (≤ 1 MiB) whose sha256 must be `sha`; `None` on any failure.
async fn small_verified_json(http: &reqwest::Client, url: &str, sha: &str) -> Option<serde_json::Value> {
    let r = http.get(url).send().await.ok()?.error_for_status().ok()?;
    if r.content_length().is_some_and(|n| n > 1 << 20) {
        return None;
    }
    let mut body = Vec::new();
    let mut s = r.bytes_stream();
    while let Some(c) = s.next().await {
        body.extend_from_slice(&c.ok()?);
        if body.len() > 1 << 20 {
            return None;
        }
    }
    let got: String = Sha256::digest(&body).iter().map(|b| format!("{b:02x}")).collect();
    (got == sha).then(|| serde_json::from_slice(&body).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_paths() {
        assert_eq!(urlencode_path("a b/Q4_K_M.gguf"), "a%20b/Q4_K_M.gguf");
    }

    #[test]
    fn names_and_digests() {
        for ok in ["qwen3", "8b", "q4_K_M", "Qwen3-8B-GGUF", "v1.5"] {
            assert!(valid_component(ok), "{ok}");
        }
        for bad in ["", ".", "..", ".hidden", "t/../../..", "a b", "x\0", "-rf", &"a".repeat(129)] {
            assert!(!valid_component(bad), "{bad:?}");
        }
        assert!(valid_hf_repo("unsloth/Qwen3-8B-GGUF"));
        for bad in ["/etc", "a/b/c", "a/..", "a", "a/b?x=1", "a/b#x"] {
            assert!(!valid_hf_repo(bad), "{bad}");
        }
        assert!(valid_ollama_repo("qwen3") && valid_ollama_repo("user/model"));
        assert!(!valid_ollama_repo("/x") && !valid_ollama_repo("a/b/c"));
        let hex = "0123456789abcdef".repeat(4);
        assert_eq!(sha256_digest(&format!("sha256:{hex}")), Some(hex.as_str()));
        for bad in ["", "sha256:", "sha256:abc", "md5:aa", &format!("sha256:{}", hex.to_uppercase()), "sha256:../../etc/passwd"] {
            assert!(sha256_digest(bad).is_none(), "{bad}");
        }
    }

    #[tokio::test]
    async fn ollama_names_cannot_escape_the_models_dir() {
        let dir = tempfile::tempdir().unwrap();
        // Rejected before any request (the base URL is unreachable on purpose).
        for name in ["qwen3:t/../../..", "../x:latest", "/abs:1", "a/b/c:1", "qwen3:", "qwen3:..", "qwen3:.x"] {
            let e = plan_ollama_at(&client(), "http://127.0.0.1:9/v2", dir.path(), name).await.unwrap_err();
            assert!(e.to_string().contains("bad model name"), "{name}: {e}");
        }
    }

    /// Answers every request with `status` and `body`.
    async fn fixed_server(status: &'static str, ctype: &'static str, body: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    let head = format!("HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(&body).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn ollama_layers_need_sha256_digests() {
        let dir = tempfile::tempdir().unwrap();
        for digest in [None, Some("sha256:abc"), Some("sha256:../../../../tmp/x"), Some("md5:00")] {
            let mut layer = serde_json::json!({"mediaType": "application/vnd.ollama.image.model", "size": 10});
            if let Some(d) = digest {
                layer["digest"] = d.into();
            }
            let manifest = serde_json::to_vec(&serde_json::json!({"layers": [layer]})).unwrap();
            let base = fixed_server("200 OK", "application/json", manifest).await;
            let e = plan_ollama_at(&client(), &base, dir.path(), "qwen3:8b").await.unwrap_err();
            assert!(e.to_string().contains("bad layer digest"), "{digest:?}: {e}");
        }
        let hex = "ab".repeat(32);
        let manifest = serde_json::to_vec(&serde_json::json!({"layers": [{"mediaType": "application/vnd.ollama.image.model", "size": 10, "digest": format!("sha256:{hex}")}]})).unwrap();
        let base = fixed_server("200 OK", "application/json", manifest).await;
        let p = plan_ollama_at(&client(), &base, dir.path(), "qwen3:8b").await.unwrap();
        assert_eq!(p.jobs[0].sha256.as_deref(), Some(hex.as_str()));
        assert!(p.jobs[0].dest.starts_with(dir.path().join("ollama/qwen3")));
    }

    #[tokio::test]
    async fn existing_file_of_right_size_is_verified() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        let sha: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
        let url = range_server(Arc::new(data.clone())).await;
        let dir = tempfile::tempdir().unwrap();
        let job = Job { url, dest: dir.path().join("m.gguf"), size: 5000, sha256: Some(sha), headers: vec![] };
        std::fs::write(&job.dest, vec![0u8; 5000]).unwrap(); // right size, wrong bytes
        download(&client(), &job, 2, &CancellationToken::new(), |_| {}).await.unwrap();
        assert_eq!(std::fs::read(&job.dest).unwrap(), data);
    }

    #[tokio::test]
    async fn unranged_stream_stops_at_the_expected_size() {
        // Ignores Range, answers 200 with more than the manifest said.
        let url = fixed_server("200 OK", "application/octet-stream", vec![1u8; 100_000]).await;
        let dir = tempfile::tempdir().unwrap();
        let job = Job { url: format!("{url}/f"), dest: dir.path().join("m.gguf"), size: 1000, sha256: None, headers: vec![] };
        let e = download(&client(), &job, 2, &CancellationToken::new(), |_| {}).await.unwrap_err();
        assert!(e.to_string().contains("more than the expected"), "{e}");
        assert!(!job.dest.exists());
        assert_eq!(std::fs::metadata(part_path(&job.dest)).unwrap().len(), 1000);
    }

    /// Serves a file with Range support; drops the connection mid-way on the
    /// first request for each range, so the retry path runs.
    async fn range_server(data: Arc<Vec<u8>>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let data = data.clone();
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let range = req.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=").map(str::to_string));
                    let (a, b) = match &range {
                        Some(r) => {
                            let (a, b) = r.trim().split_once('-').unwrap();
                            (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap())
                        }
                        None => (0, data.len() - 1),
                    };
                    let body = &data[a..=b];
                    let first = seen.lock().unwrap().insert((a, b));
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {a}-{b}/{}\r\nConnection: close\r\n\r\n",
                        body.len(),
                        data.len()
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let cut = if first && body.len() > 1000 { body.len() / 2 } else { body.len() };
                    let _ = s.write_all(&body[..cut]).await;
                });
            }
        });
        format!("http://{addr}/f")
    }

    #[tokio::test]
    async fn parallel_resumable_verified() {
        let data: Vec<u8> = (0..(CHUNK as usize * 2 + 12345)).map(|i| (i * 31 % 251) as u8).collect();
        let sha: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
        let url = range_server(Arc::new(data.clone())).await;
        let dir = tempfile::tempdir().unwrap();
        let job = Job { url, dest: dir.path().join("m.gguf"), size: data.len() as u64, sha256: Some(sha), headers: vec![] };
        let last = Arc::new(AtomicU64::new(0));
        let l2 = last.clone();
        download(&client(), &job, 3, &CancellationToken::new(), move |n| {
            l2.store(n, Ordering::Relaxed);
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(&job.dest).unwrap(), data);
        assert_eq!(last.load(Ordering::Relaxed), data.len() as u64);
        assert!(!part_path(&job.dest).exists());
    }

    #[tokio::test]
    async fn bad_checksum_is_rejected() {
        let data: Vec<u8> = vec![7u8; 5000];
        let url = range_server(Arc::new(data.clone())).await;
        let dir = tempfile::tempdir().unwrap();
        let job = Job { url, dest: dir.path().join("m.gguf"), size: 5000, sha256: Some("00".repeat(32)), headers: vec![] };
        let e = download(&client(), &job, 2, &CancellationToken::new(), |_| {}).await.unwrap_err();
        assert!(e.to_string().contains("checksum mismatch"), "{e}");
        assert!(!job.dest.exists());
    }
}

#[cfg(test)]
mod hf_live {
    /// Live: a gated repo without a token gives the actionable message, not a bare 401.
    /// `cargo test -p kestrel-core --lib hf_live -- --ignored` (needs no HF token set).
    #[tokio::test]
    #[ignore]
    async fn gated_repo_without_token_explains() {
        if crate::hf_auth::token().is_some() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let http = super::client();
        let plan = super::plan_hf(&http, dir.path(), "Lord-H4D3ZS/qwen4-neon-abliterated", "Q2_K").await.unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        let e = super::download(&http, &plan.jobs[0], 2, &cancel, |_| {}).await.unwrap_err().to_string();
        assert!(e.contains("gated or private") && e.contains("Settings"), "{e}");
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none() || !super::part_path(&plan.jobs[0].dest).exists());
    }

    #[test]
    fn repo_of_url() {
        assert_eq!(super::hf_repo_of("https://huggingface.co/a/b/resolve/main/x.gguf").as_deref(), Some("a/b"));
        assert_eq!(super::hf_repo_of("https://huggingface.co/a").as_deref(), None);
    }
}
