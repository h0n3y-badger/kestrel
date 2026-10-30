//! Download manager on top of Ollama's `/api/pull`.
//!
//! Ollama already fetches each blob as 16 parallel ranged parts and keeps
//! `-partial` files, so this layer only adds a queue, smoothed speed/ETA and
//! pause/resume: pause cancels the pull (Ollama keeps what it has), resume pulls
//! the same name again and continues from the partial files.

use crate::ollama::Ollama;
use futures_util::StreamExt;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio_util::sync::CancellationToken;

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
    pub fn start(&self, ollama: Ollama, name: String) {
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
                    },
                    token.clone(),
                ),
            );
        }
        let me = self.clone();
        tokio::spawn(async move {
            let res = me.run(&ollama, &name, &token).await;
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
