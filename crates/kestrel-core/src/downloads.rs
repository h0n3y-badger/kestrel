//! Download manager: direct (llama.cpp backend, see `fetch`) or through
//! Ollama's `/api/pull` (Ollama backend).
//!
//! Both fetch in parallel ranged parts and keep partial files, so this layer
//! adds a queue, smoothed speed/ETA and pause/resume: pause cancels (what has
//! arrived stays on disk), resume starts the same name again and continues.

use crate::fetch;
use crate::ollama::Ollama;
use futures_util::StreamExt;
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio_util::sync::CancellationToken;

/// Where a download comes from.
#[derive(Clone)]
pub enum Source {
    /// Through Ollama (`qwen3:8b`, `hf.co/org/repo:Q4_K_M`).
    Ollama(Ollama),
    /// Straight to Kestrel's models dir: `hf.co/org/repo:QUANT` from Hugging
    /// Face, anything else from the Ollama registry.
    Direct { models_dir: PathBuf },
}

/// Parallel connections per file for direct downloads.
const PARALLEL: usize = 8;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    Paused,
    Done,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct Download {
    pub name: String,
    pub state: State,
    pub status: String,
    pub completed: u64,
    pub total: u64,
    /// Bytes per second, smoothed.
    pub speed: f64,
    pub eta_secs: Option<u64>,
    pub error: Option<String>,
    /// Library id of the finished model (direct downloads).
    pub model_id: Option<String>,
}

type Listener = Arc<dyn Fn(&Download) + Send + Sync>;

#[derive(Clone)]
pub struct Downloads {
    inner: Arc<Mutex<HashMap<String, (Download, CancellationToken)>>>,
    listener: Listener,
}

impl Downloads {
    pub fn new(listener: impl Fn(&Download) + Send + Sync + 'static) -> Self {
        Self { inner: Default::default(), listener: Arc::new(listener) }
    }

    pub fn list(&self) -> Vec<Download> {
        let mut v: Vec<Download> = self.inner.lock().unwrap().values().map(|(d, _)| d.clone()).collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    fn update(&self, name: &str, f: impl FnOnce(&mut Download)) {
        let snapshot = {
            let mut g = self.inner.lock().unwrap();
            let Some((d, _)) = g.get_mut(name) else { return };
            f(d);
            d.clone()
        };
        (self.listener)(&snapshot);
    }

    /// Start or resume pulling `name`.
    pub fn start(&self, source: Source, name: String) {
        let token = CancellationToken::new();
        {
            let mut g = self.inner.lock().unwrap();
            if let Some((d, _)) = g.get(&name) {
                if d.state == State::Running {
                    return;
                }
            }
            let prev = g.get(&name).map(|(d, _)| (d.completed, d.total)).unwrap_or((0, 0));
            g.insert(
                name.clone(),
                (
                    Download {
                        name: name.clone(),
                        state: State::Running,
                        status: "starting".into(),
                        completed: prev.0,
                        total: prev.1,
                        speed: 0.0,
                        eta_secs: None,
                        error: None,
                        model_id: None,
                    },
                    token.clone(),
                ),
            );
        }
        let me = self.clone();
        tokio::spawn(async move {
            let res = match &source {
                Source::Ollama(ollama) => me.run(ollama, &name, &token).await,
                Source::Direct { models_dir } => me.run_direct(models_dir, &name, &token).await,
            };
            let res = match res {
                Err(e) if token.is_cancelled() => {
                    let _ = e;
                    Ok(())
                }
                r => r,
            };
            me.update(&name, |d| match res {
                Ok(()) if token.is_cancelled() => {
                    d.state = State::Paused;
                    d.status = "paused".into();
                    d.speed = 0.0;
                    d.eta_secs = None;
                }
                Ok(()) => {
                    d.state = State::Done;
                    d.status = "done".into();
                    d.completed = d.total;
                    d.speed = 0.0;
                    d.eta_secs = None;
                }
                Err(e) => {
                    d.state = State::Failed;
                    d.error = Some(format!("{e:#}"));
                    d.speed = 0.0;
                }
            });
        });
    }

    async fn run(&self, ollama: &Ollama, name: &str, token: &CancellationToken) -> anyhow::Result<()> {
        let mut stream = tokio::select! {
            s = ollama.pull_stream(name) => s?,
            _ = token.cancelled() => return Ok(()),
        };
        // Per-blob totals; the overall figure is their sum.
        let mut blobs: HashMap<String, (u64, u64)> = HashMap::new();
        let mut last = (Instant::now(), 0u64);
        let mut speed = 0.0f64;
        let mut success = false;
        loop {
            let p = tokio::select! {
                p = stream.next() => p,
                _ = token.cancelled() => return Ok(()), // dropping the stream stops the pull
            };
            let Some(p) = p else { break };
            let p = p?;
            if let (Some(dg), Some(t)) = (&p.digest, p.total) {
                blobs.insert(dg.clone(), (p.completed.unwrap_or(0), t));
            }
            let completed: u64 = blobs.values().map(|b| b.0).sum();
            let total: u64 = blobs.values().map(|b| b.1).sum();
            let dt = last.0.elapsed().as_secs_f64();
            if dt >= 0.5 {
                let inst = completed.saturating_sub(last.1) as f64 / dt;
                speed = if speed == 0.0 { inst } else { 0.7 * speed + 0.3 * inst };
                last = (Instant::now(), completed);
            }
            success |= p.status == "success";
            let status = p.status.clone();
            self.update(name, |d| {
                d.status = status;
                d.completed = completed;
                d.total = total;
                d.speed = speed;
                d.eta_secs = (speed > 1.0).then(|| (total.saturating_sub(completed) as f64 / speed) as u64);
            });
        }
        anyhow::ensure!(success, "pull ended without success");
        Ok(())
    }

    async fn run_direct(&self, models_dir: &std::path::Path, name: &str, token: &CancellationToken) -> anyhow::Result<()> {
        let http = fetch::client();
        self.update(name, |d| d.status = "looking up files".into());
        let plan = match name.strip_prefix("hf.co/") {
            Some(rest) => {
                let (repo, quant) = rest.rsplit_once(':').ok_or_else(|| anyhow::anyhow!("expected hf.co/org/repo:QUANT"))?;
                fetch::plan_hf(&http, models_dir, repo, quant).await?
            }
            None => fetch::plan_ollama(&http, models_dir, name).await?,
        };
        let total = plan.total();
        let mut before = 0u64;
        let shared = Arc::new(Mutex::new((Instant::now(), 0u64, 0.0f64))); // (last t, last bytes, speed)
        for (i, job) in plan.jobs.iter().enumerate() {
            let status = if plan.jobs.len() > 1 { format!("downloading file {} of {}", i + 1, plan.jobs.len()) } else { "downloading".into() };
            let me = self.clone();
            let nm = name.to_string();
            let sh = shared.clone();
            let base = before;
            let last_seen = Arc::new(AtomicU64::new(0));
            let ls = last_seen.clone();
            fetch::download(&http, job, PARALLEL, token, move |done| {
                ls.store(done, Ordering::Relaxed);
                let completed = base + done;
                let speed = {
                    let mut s = sh.lock().unwrap();
                    let dt = s.0.elapsed().as_secs_f64();
                    if dt >= 0.5 {
                        let inst = completed.saturating_sub(s.1) as f64 / dt;
                        s.2 = if s.2 == 0.0 { inst } else { 0.7 * s.2 + 0.3 * inst };
                        *s = (Instant::now(), completed, s.2);
                    } else if s.1 == 0 {
                        s.1 = completed; // resume: don't count what was already there as speed
                    }
                    s.2
                };
                // Throttle UI events to ~10/s.
                me.update_throttled(&nm, |d| {
                    d.status = status.clone();
                    d.completed = completed;
                    d.total = total;
                    d.speed = speed;
                    d.eta_secs = (speed > 1.0).then(|| (total.saturating_sub(completed) as f64 / speed) as u64);
                });
            })
            .await?;
            before += job.size;
            if token.is_cancelled() {
                return Ok(());
            }
        }
        if let (Some(defaults), Some(first)) = (&plan.defaults, plan.jobs.first()) {
            let mut p = first.dest.as_os_str().to_owned();
            p.push(".params.json");
            let _ = std::fs::write(PathBuf::from(p), serde_json::to_vec_pretty(defaults)?);
        }
        let id = plan.id.clone();
        self.update(name, |d| d.model_id = Some(id));
        Ok(())
    }

    fn update_throttled(&self, name: &str, f: impl FnOnce(&mut Download)) {
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let emit = {
            let mut l = LAST.lock().unwrap();
            let due = l.is_none_or(|t| t.elapsed().as_millis() >= 100);
            if due {
                *l = Some(Instant::now());
            }
            due
        };
        if emit {
            self.update(name, f);
        } else if let Some((d, _)) = self.inner.lock().unwrap().get_mut(name) {
            f(d);
        }
    }

    pub fn pause(&self, name: &str) {
        if let Some((_, t)) = self.inner.lock().unwrap().get(name) {
            t.cancel();
        }
    }

    pub fn forget(&self, name: &str) {
        let mut g = self.inner.lock().unwrap();
        if let Some((d, t)) = g.get(name) {
            if d.state != State::Running {
                t.cancel();
                g.remove(name);
            }
        }
    }
}
