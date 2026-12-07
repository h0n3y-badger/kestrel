//! The classifier: a vocabulary of feature fingerprints, each with a small
//! embedding (int8, one scale per row); mean and max pooling over the
//! action's known features; one ReLU hidden layer; softmax over
//! allow / ask / deny. Features never seen in training are ignored, and the
//! share of known features is reported, so new kinds of input can be sent to
//! the user instead of guessed at.
//!
//! File format: `JESS`, u32 format version, u32 header length, JSON header
//! ([`Meta`]), then little-endian arrays: fingerprints u32[n] (sorted),
//! then per ensemble member: scales f32[n], embeddings i8[n*dim], w1 f32[hidden*2*dim], b1 f32[hidden],
//! w2 f32[3*hidden], b2 f32[3].

use crate::features::{FEATURE_VERSION, hash};
use serde::{Deserialize, Serialize};

pub const FORMAT_VERSION: u32 = 2;

/// Decision thresholds, chosen on validation data by the trainer.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Thresholds {
    /// Allow only if p(allow) reaches this.
    pub allow: f32,
    /// The same once the reply has read untrusted content (web, MCP).
    pub allow_tainted: f32,
    /// Deny (rather than ask) only if p(deny) reaches this.
    pub deny: f32,
    /// Allow only if at least this share of the features was seen in training.
    pub min_known: f32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds { allow: 0.9, allow_tainted: 0.98, deny: 0.9, min_known: 0.5 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Meta {
    pub feature_version: u32,
    pub dim: usize,
    pub hidden: usize,
    pub vocab: usize,
    /// Ensemble size.
    #[serde(default = "one")]
    pub members: usize,
    pub thresholds: Thresholds,
    /// Free-form training facts (data sizes, metrics, date).
    #[serde(default)]
    pub info: serde_json::Value,
}

fn one() -> usize {
    1
}

/// The dense part, shared by inference and the trainer.
#[derive(Debug, Clone)]
pub struct Net {
    pub dim: usize,
    pub hidden: usize,
    /// hidden × 2·dim, row-major.
    pub w1: Vec<f32>,
    pub b1: Vec<f32>,
    /// 3 × hidden.
    pub w2: Vec<f32>,
    pub b2: Vec<f32>,
}

/// Intermediate values of a forward pass (the trainer backpropagates through them).
#[derive(Debug, Clone, Default)]
pub struct Pass {
    /// [mean, max] pooled input, 2·dim.
    pub x: Vec<f32>,
    /// For each max dimension, which input row won.
    pub argmax: Vec<usize>,
    /// Hidden activations after ReLU.
    pub h: Vec<f32>,
    pub p: [f32; 3],
}

impl Net {
    pub fn new(dim: usize, hidden: usize) -> Net {
        Net { dim, hidden, w1: vec![0.0; hidden * 2 * dim], b1: vec![0.0; hidden], w2: vec![0.0; 3 * hidden], b2: vec![0.0; 3] }
    }

    /// Forward over embedding rows (already dequantized).
    pub fn forward(&self, rows: &[&[f32]]) -> Pass {
        let d = self.dim;
        let mut x = vec![0.0f32; 2 * d];
        let mut argmax = vec![0usize; d];
        if !rows.is_empty() {
            for k in 0..d {
                x[d + k] = f32::NEG_INFINITY;
            }
            for (i, r) in rows.iter().enumerate() {
                for k in 0..d {
                    x[k] += r[k];
                    if r[k] > x[d + k] {
                        x[d + k] = r[k];
                        argmax[k] = i;
                    }
                }
            }
            let n = rows.len() as f32;
            for v in &mut x[..d] {
                *v /= n;
            }
        }
        let mut h = self.b1.clone();
        for (j, hj) in h.iter_mut().enumerate() {
            let w = &self.w1[j * 2 * d..(j + 1) * 2 * d];
            *hj += w.iter().zip(&x).map(|(a, b)| a * b).sum::<f32>();
            *hj = hj.max(0.0);
        }
        let mut logits = [0.0f32; 3];
        for (c, l) in logits.iter_mut().enumerate() {
            *l = self.b2[c] + self.w2[c * self.hidden..(c + 1) * self.hidden].iter().zip(&h).map(|(a, b)| a * b).sum::<f32>();
        }
        Pass { x, argmax, h, p: softmax(logits) }
    }
}

pub fn softmax(l: [f32; 3]) -> [f32; 3] {
    let m = l[0].max(l[1]).max(l[2]);
    let e = [(l[0] - m).exp(), (l[1] - m).exp(), (l[2] - m).exp()];
    let s = e[0] + e[1] + e[2];
    [e[0] / s, e[1] / s, e[2] / s]
}

/// A feature's fingerprint in the vocabulary.
pub fn fingerprint(feature: &str) -> u32 {
    let h = hash(feature);
    (h ^ (h >> 32)) as u32
}

/// One trained network with its own embeddings over the shared vocabulary.
#[derive(Debug, Clone)]
pub struct Member {
    pub net: Net,
    scales: Vec<f32>,
    emb: Vec<i8>,
}

#[derive(Debug, Clone)]
pub struct Model {
    pub meta: Meta,
    fps: Vec<u32>,
    /// An ensemble: probabilities are averaged over the members.
    pub members: Vec<Member>,
}

/// What the classifier says about one action.
#[derive(Debug, Clone, PartialEq)]
pub struct Scores {
    pub p: [f32; 3],
    /// Share of the features that were in the vocabulary.
    pub known: f32,
}

impl Model {
    /// Build from trained float weights: `vocab` holds (feature, embedding row).
    pub fn from_float(meta: Meta, net: Net, vocab: &[(String, Vec<f32>)]) -> Model {
        let names: Vec<String> = vocab.iter().map(|v| v.0.clone()).collect();
        let rows: Vec<Vec<f32>> = vocab.iter().map(|v| v.1.clone()).collect();
        Model::ensemble(meta, &names, vec![(net, rows)])
    }

    /// Build an ensemble whose members share the feature list `names`; each
    /// member brings its net and one embedding row per name.
    pub fn ensemble(meta: Meta, names: &[String], members: Vec<(Net, Vec<Vec<f32>>)>) -> Model {
        let mut order: Vec<(u32, usize)> = names.iter().enumerate().map(|(i, f)| (fingerprint(f), i)).collect();
        order.sort_by_key(|r| r.0);
        order.dedup_by_key(|r| r.0);
        let fps: Vec<u32> = order.iter().map(|r| r.0).collect();
        let (dim, hidden) = members.first().map(|m| (m.0.dim, m.0.hidden)).unwrap_or((0, 0));
        let members = members
            .into_iter()
            .map(|(net, rows)| {
                let mut scales = Vec::with_capacity(order.len());
                let mut emb = Vec::with_capacity(order.len() * net.dim);
                for &(_, i) in &order {
                    let e = &rows[i];
                    let m = e.iter().fold(0.0f32, |a, v| a.max(v.abs()));
                    let s = if m > 0.0 { m / 127.0 } else { 1.0 };
                    scales.push(s);
                    emb.extend(e.iter().map(|v| (v / s).round().clamp(-127.0, 127.0) as i8));
                }
                Member { net, scales, emb }
            })
            .collect::<Vec<_>>();
        let meta = Meta { vocab: fps.len(), dim, hidden, members: members.len(), feature_version: FEATURE_VERSION, ..meta };
        Model { meta, fps, members }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let header = serde_json::to_vec(&self.meta).unwrap();
        let mut out = Vec::new();
        out.extend_from_slice(b"JESS");
        out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        out.extend_from_slice(&(header.len() as u32).to_le_bytes());
        out.extend_from_slice(&header);
        for v in &self.fps {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for m in &self.members {
            for v in &m.scales {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend(m.emb.iter().map(|v| *v as u8));
            for arr in [&m.net.w1, &m.net.b1, &m.net.w2, &m.net.b2] {
                for v in arr.iter() {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
        out
    }

    pub fn from_bytes(b: &[u8]) -> Result<Model, String> {
        let mut r = Reader { b, i: 0 };
        if r.take(4)? != b"JESS" {
            return Err("not a jess model".into());
        }
        let fmt = r.u32()?;
        if fmt != FORMAT_VERSION {
            return Err(format!("model format {fmt}, this build reads {FORMAT_VERSION}"));
        }
        let hl = r.u32()? as usize;
        let meta: Meta = serde_json::from_slice(r.take(hl)?).map_err(|e| format!("model header: {e}"))?;
        if meta.feature_version != FEATURE_VERSION {
            return Err(format!("model was trained on features v{}, this build extracts v{FEATURE_VERSION}; retrain", meta.feature_version));
        }
        let (n, d, h) = (meta.vocab, meta.dim, meta.hidden);
        if meta.members == 0 {
            return Err("model has no members".into());
        }
        let fps = (0..n).map(|_| r.u32()).collect::<Result<Vec<_>, _>>()?;
        let mut members = Vec::with_capacity(meta.members);
        for _ in 0..meta.members {
            let scales = (0..n).map(|_| r.f32()).collect::<Result<Vec<_>, _>>()?;
            let emb = r.take(n * d)?.iter().map(|v| *v as i8).collect();
            let mut f = |k: usize| (0..k).map(|_| r.f32()).collect::<Result<Vec<_>, _>>();
            let net = Net { dim: d, hidden: h, w1: f(h * 2 * d)?, b1: f(h)?, w2: f(3 * h)?, b2: f(3)? };
            members.push(Member { net, scales, emb });
        }
        if r.i != b.len() {
            return Err("trailing bytes in model file".into());
        }
        if fps.windows(2).any(|w| w[0] >= w[1]) {
            return Err("model vocabulary not sorted".into());
        }
        Ok(Model { meta, fps, members })
    }

    fn row(&self, feature: &str) -> Option<usize> {
        self.fps.binary_search(&fingerprint(feature)).ok()
    }

    pub fn knows(&self, feature: &str) -> bool {
        self.row(feature).is_some()
    }

    /// Mean member probabilities over the vocabulary rows `rows`.
    fn probs(&self, rows: &[usize]) -> [f32; 3] {
        let d = self.meta.dim;
        let mut p = [0.0f32; 3];
        for m in &self.members {
            let deq: Vec<Vec<f32>> = rows.iter().map(|&i| m.emb[i * d..(i + 1) * d].iter().map(|v| *v as f32 * m.scales[i]).collect()).collect();
            let refs: Vec<&[f32]> = deq.iter().map(Vec::as_slice).collect();
            let q = m.net.forward(&refs).p;
            for c in 0..3 {
                p[c] += q[c] / self.members.len() as f32;
            }
        }
        p
    }

    /// Score a feature list (from [`crate::features::extract`]).
    pub fn score(&self, features: &[String]) -> Scores {
        let rows: Vec<usize> = features.iter().filter_map(|f| self.row(f)).collect();
        let known = if features.is_empty() { 0.0 } else { rows.len() as f32 / features.len() as f32 };
        Scores { p: self.probs(&rows), known }
    }

    /// Which features push hardest toward class `c`: leave each one out and
    /// see how much p(c) drops. Largest first.
    pub fn explain(&self, features: &[String], c: usize, top: usize) -> Vec<(String, f32)> {
        let known: Vec<(&String, usize)> = features.iter().filter_map(|f| self.row(f).map(|i| (f, i))).collect();
        let all: Vec<usize> = known.iter().map(|k| k.1).collect();
        let base = self.probs(&all)[c];
        let mut out: Vec<(String, f32)> = (0..known.len())
            .map(|skip| {
                let rest: Vec<usize> = all.iter().enumerate().filter(|(i, _)| *i != skip).map(|(_, r)| *r).collect();
                (known[skip].0.clone(), base - self.probs(&rest)[c])
            })
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        out.truncate(top);
        out
    }

    pub fn size_bytes(&self) -> usize {
        self.fps.len() * 4 + self.members.iter().map(|m| m.scales.len() * 4 + m.emb.len() + (m.net.w1.len() + m.net.w2.len() + m.net.b1.len() + 3) * 4).sum::<usize>()
    }
}

struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let s = self.b.get(self.i..self.i + n).ok_or("model file truncated")?;
        self.i += n;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_quantization() {
        let mut net = Net::new(4, 3);
        for (i, w) in net.w1.iter_mut().enumerate() {
            *w = ((i * 7 % 11) as f32 - 5.0) / 10.0;
        }
        for (i, w) in net.w2.iter_mut().enumerate() {
            *w = ((i * 5 % 7) as f32 - 3.0) / 5.0;
        }
        let vocab = vec![("p:cargo".to_string(), vec![0.5, -0.25, 1.0, 0.0]), ("p:rm".to_string(), vec![-1.0, 0.75, 0.1, 0.3])];
        let meta = Meta { feature_version: 0, dim: 0, hidden: 0, vocab: 0, members: 0, thresholds: Thresholds::default(), info: serde_json::Value::Null };
        let m = Model::from_float(meta, net.clone(), &vocab);
        let back = Model::from_bytes(&m.to_bytes()).unwrap();
        let f = vec!["p:cargo".to_string(), "p:rm".to_string(), "p:unknown".to_string()];
        let s = back.score(&f);
        assert!((s.known - 2.0 / 3.0).abs() < 1e-6);
        let exact = net.forward(&[&vocab[0].1, &vocab[1].1]).p;
        for c in 0..3 {
            assert!((s.p[c] - exact[c]).abs() < 0.01, "{:?} vs {exact:?}", s.p);
        }
        assert!(Model::from_bytes(b"JESSxx").is_err());
    }
}
