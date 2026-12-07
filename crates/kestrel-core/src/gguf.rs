//! Minimal GGUF header reader: metadata and tensor table, no weights.
//!
//! Enough for the memory estimate and the model library: architecture, context
//! length, layer geometry, chat template, and each tensor's exact size on disk
//! (from the offset table, so no per-type block math is needed). Large arrays
//! (the tokenizer vocabulary) are skipped and kept only as their length.
//! Split models (`*-00001-of-00003.gguf`) are read part by part.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Tensor {
    pub name: String,
    pub kind: String,
    pub shape: Vec<u64>,
    /// Bytes in the file (exact, incl. alignment padding of ≤ 32 bytes).
    pub bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Gguf {
    /// Metadata; arrays longer than 64 entries become `{"array_len": n}`.
    pub meta: Map<String, Value>,
    pub tensors: Vec<Tensor>,
    pub file_bytes: u64,
    pub parts: Vec<PathBuf>,
}

pub fn type_name(id: u32) -> &'static str {
    match id {
        0 => "F32",
        1 => "F16",
        2 => "Q4_0",
        3 => "Q4_1",
        6 => "Q5_0",
        7 => "Q5_1",
        8 => "Q8_0",
        9 => "Q8_1",
        10 => "Q2_K",
        11 => "Q3_K",
        12 => "Q4_K",
        13 => "Q5_K",
        14 => "Q6_K",
        15 => "Q8_K",
        16 => "IQ2_XXS",
        17 => "IQ2_XS",
        18 => "IQ3_XXS",
        19 => "IQ1_S",
        20 => "IQ4_NL",
        21 => "IQ3_S",
        22 => "IQ2_S",
        23 => "IQ4_XS",
        24 => "I8",
        25 => "I16",
        26 => "I32",
        27 => "I64",
        28 => "F64",
        29 => "IQ1_M",
        30 => "BF16",
        34 => "TQ1_0",
        35 => "TQ2_0",
        39 => "MXFP4",
        40 => "NVFP4",
        41 => "Q1_0",
        42 => "Q2_0",
        43 => "F8_E4M3",
        _ => "UNKNOWN",
    }
}

/// Caps on counts read from the (untrusted) header. Real models have tens of
/// KVs and at most a few tens of thousands of tensors.
const MAX_TENSORS: u64 = 1 << 20;
const MAX_KV: u64 = 1 << 20;
const MAX_DIMS: u32 = 8;
/// Arrays inside arrays: one level of nesting (spec allows it; nobody uses more).
const MAX_ARRAY_DEPTH: u32 = 1;
/// Total string bytes kept in memory for one file's metadata and tensor names.
const MAX_STRING_BUDGET: u64 = 256 << 20;
const MAX_ALIGN: u64 = 1 << 20;

struct R<T: Read> {
    r: BufReader<T>,
    pos: u64,
    /// File length: every length and skip is checked against what is left.
    len: u64,
    budget: u64,
}

impl<T: Read + Seek> R<T> {
    fn left(&self) -> u64 {
        self.len.saturating_sub(self.pos)
    }
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut b = [0u8; N];
        self.r.read_exact(&mut b)?;
        self.pos += N as u64;
        Ok(b)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes::<1>()?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }
    fn string(&mut self) -> Result<String> {
        let n = self.u64()?;
        if n > 64 << 20 || n > self.left() {
            bail!("string of {n} bytes: not a GGUF file?");
        }
        if n > self.budget {
            bail!("GGUF header holds too much text");
        }
        self.budget -= n;
        let mut b = vec![0u8; n as usize];
        self.r.read_exact(&mut b)?;
        self.pos += n;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }
    fn skip(&mut self, n: u64) -> Result<()> {
        if n > self.left() {
            bail!("GGUF value runs past the end of the file");
        }
        // seek_relative keeps the buffer when the target is inside it
        // (Seek::seek on a BufReader always discards it). n <= file length,
        // so it fits an i64.
        self.r.seek_relative(n as i64)?;
        self.pos += n;
        Ok(())
    }
    fn scalar(&mut self, t: u32) -> Result<Value> {
        Ok(match t {
            0 => json!(self.u8()?),
            1 => json!(self.u8()? as i8),
            2 => json!(u16::from_le_bytes(self.bytes()?)),
            3 => json!(i16::from_le_bytes(self.bytes()?)),
            4 => json!(self.u32()?),
            5 => json!(i32::from_le_bytes(self.bytes()?)),
            6 => json!(f32::from_le_bytes(self.bytes()?)),
            7 => json!(self.u8()? != 0),
            8 => json!(self.string()?),
            10 => json!(self.u64()?),
            11 => json!(i64::from_le_bytes(self.bytes()?)),
            12 => json!(f64::from_le_bytes(self.bytes()?)),
            _ => bail!("unknown GGUF value type {t}"),
        })
    }
    fn value(&mut self, t: u32) -> Result<Value> {
        self.value_at(t, 0)
    }
    fn value_at(&mut self, t: u32, depth: u32) -> Result<Value> {
        if t != 9 {
            return self.scalar(t);
        }
        if depth > MAX_ARRAY_DEPTH {
            bail!("GGUF arrays nested too deep");
        }
        let et = self.u32()?;
        let n = self.u64()?;
        let fixed: Option<u64> = match et {
            0 | 1 | 7 => Some(1),
            2 | 3 => Some(2),
            4 | 5 | 6 => Some(4),
            10 | 11 | 12 => Some(8),
            8 | 9 => None,
            _ => bail!("unknown GGUF value type {et}"),
        };
        // Every element takes at least one byte (a string 8, an array 12),
        // so a count beyond what is left in the file is a lie.
        let min_elem = fixed.unwrap_or(if et == 8 { 8 } else { 12 });
        if n.checked_mul(min_elem).is_none_or(|need| need > self.left()) {
            bail!("GGUF array of {n} entries runs past the end of the file");
        }
        if n > 64 {
            match fixed {
                Some(sz) => self.skip(sz * n)?, // checked above
                // String arrays (vocab, merges: 100k+ entries): skip by length,
                // no String/Value allocation per entry.
                None if et == 8 => {
                    for _ in 0..n {
                        let len = self.u64()?;
                        self.skip(len)?;
                    }
                }
                None => {
                    for _ in 0..n {
                        self.value_at(et, depth + 1)?;
                    }
                }
            }
            return Ok(json!({"array_len": n}));
        }
        let mut a = Vec::with_capacity(n as usize); // n <= 64
        for _ in 0..n {
            a.push(self.value_at(et, depth + 1)?);
        }
        Ok(Value::Array(a))
    }
}

/// Read one GGUF file's header.
fn read_one(path: &Path, out: &mut Gguf) -> Result<()> {
    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let file_len = f.metadata()?.len();
    let mut r = R { r: BufReader::with_capacity(1 << 20, f), pos: 0, len: file_len, budget: MAX_STRING_BUDGET };
    if &r.bytes::<4>()? != b"GGUF" {
        bail!("{} is not a GGUF file", path.display());
    }
    let version = r.u32()?;
    if !(2..=3).contains(&version) {
        bail!("unsupported GGUF version {version}");
    }
    let n_tensors = r.u64()?;
    let n_kv = r.u64()?;
    // A KV is at least key length + type + one byte (13); a tensor info at
    // least name length + n_dims + type + offset (24).
    if n_kv > MAX_KV || n_kv > r.left() / 13 {
        bail!("GGUF header claims {n_kv} metadata entries: corrupt file?");
    }
    for _ in 0..n_kv {
        let key = r.string()?;
        let t = r.u32()?;
        let v = r.value(t)?;
        out.meta.entry(key).or_insert(v);
    }
    if n_tensors > MAX_TENSORS || n_tensors > r.left() / 24 {
        bail!("GGUF header claims {n_tensors} tensors: corrupt file?");
    }
    let mut infos = Vec::with_capacity(n_tensors as usize);
    for _ in 0..n_tensors {
        let name = r.string()?;
        let nd = r.u32()?;
        if nd > MAX_DIMS {
            bail!("tensor {name} has {nd} dimensions: corrupt file?");
        }
        let shape = (0..nd).map(|_| r.u64()).collect::<Result<Vec<_>>>()?;
        let kind = type_name(r.u32()?).to_string();
        let off = r.u64()?;
        infos.push((name, kind, shape, off));
    }
    let align = out.meta.get("general.alignment").and_then(Value::as_u64).unwrap_or(32).max(1);
    if align > MAX_ALIGN {
        bail!("GGUF alignment {align} is not plausible");
    }
    let data_start = r.pos.div_ceil(align) * align;
    let data_len = file_len.saturating_sub(data_start);
    let mut order: Vec<usize> = (0..infos.len()).collect();
    order.sort_by_key(|&i| infos[i].3);
    let mut sizes = vec![0u64; infos.len()];
    for (k, &i) in order.iter().enumerate() {
        let end = order.get(k + 1).map(|&j| infos[j].3).unwrap_or(data_len);
        sizes[i] = end.saturating_sub(infos[i].3);
    }
    for ((name, kind, shape, _), bytes) in infos.into_iter().zip(sizes) {
        out.tensors.push(Tensor { name, kind, shape, bytes });
    }
    out.file_bytes += file_len;
    out.parts.push(path.to_path_buf());
    Ok(())
}

/// All parts of a split model, given any one of them (or the single file).
pub fn split_parts(path: &Path) -> Vec<PathBuf> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let re = regex::Regex::new(r"^(.*)-(\d{5})-of-(\d{5})\.gguf$").unwrap();
    let Some(c) = re.captures(name) else { return vec![path.to_path_buf()] };
    let n: usize = c[3].parse().unwrap_or(1);
    (1..=n).map(|i| path.with_file_name(format!("{}-{:05}-of-{:05}.gguf", &c[1], i, n))).collect()
}

pub fn read(path: &Path) -> Result<Gguf> {
    // The header is untrusted: a parser bug must cost one model, not the app.
    std::panic::catch_unwind(|| {
        let mut g = Gguf::default();
        for p in split_parts(path) {
            read_one(&p, &mut g)?;
        }
        Ok(g)
    })
    .unwrap_or_else(|_| bail!("{}: malformed GGUF header", path.display()))
}

/// `read`, memoised per path; re-read when the file's mtime or length changes.
/// Failures are memoised too, so a broken file is parsed once, not on every
/// library listing.
pub fn read_cached(path: &Path) -> Result<std::sync::Arc<Gguf>> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    type Key = (std::time::SystemTime, u64);
    type Entry = (Key, Result<Arc<Gguf>, String>);
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Entry>>> = OnceLock::new();
    let md = path.metadata().with_context(|| format!("opening {}", path.display()))?;
    let key = (md.modified()?, md.len());
    let cache = CACHE.get_or_init(Default::default);
    if let Some((k, g)) = cache.lock().unwrap().get(path) {
        if *k == key {
            return g.clone().map_err(anyhow::Error::msg);
        }
    }
    let g = read(path).map(Arc::new).map_err(|e| format!("{e:#}"));
    cache.lock().unwrap().insert(path.to_path_buf(), (key, g.clone()));
    g.map_err(anyhow::Error::msg)
}

impl Gguf {
    pub fn arch(&self) -> &str {
        self.meta.get("general.architecture").and_then(Value::as_str).unwrap_or("")
    }
    pub fn arch_u64(&self, key: &str) -> Option<u64> {
        self.meta.get(&format!("{}.{key}", self.arch())).and_then(Value::as_u64)
    }
    pub fn str(&self, key: &str) -> Option<&str> {
        self.meta.get(key).and_then(Value::as_str)
    }
    pub fn ctx_train(&self) -> u64 {
        self.arch_u64("context_length").unwrap_or(0)
    }
    pub fn chat_template(&self) -> &str {
        self.str("tokenizer.chat_template").unwrap_or("")
    }
    /// Parameter count from the tensor shapes.
    pub fn n_params(&self) -> u64 {
        // Saturating: shapes come from the untrusted header.
        self.tensors.iter().map(|t| t.shape.iter().fold(1u64, |a, &d| a.saturating_mul(d))).fold(0u64, u64::saturating_add)
    }
    /// Dominant weight type, e.g. "Q4_K" (by bytes, over 2-D tensors).
    pub fn main_type(&self) -> String {
        let mut by: std::collections::HashMap<&str, u64> = Default::default();
        for t in self.tensors.iter().filter(|t| t.shape.len() >= 2) {
            let e = by.entry(t.kind.as_str()).or_default();
            *e = e.saturating_add(t.bytes);
        }
        by.into_iter().max_by_key(|(_, b)| *b).map(|(k, _)| k.to_string()).unwrap_or_default()
    }
    /// What the chat template supports, judged from its text the same way
    /// llama.cpp's template-caps probe would in practice.
    pub fn capabilities(&self) -> Vec<String> {
        self.capabilities_with(self.chat_template())
    }
    /// Same, judged from template `t` (e.g. a bundled fallback).
    pub fn capabilities_with(&self, t: &str) -> Vec<String> {
        let mut caps = Vec::new();
        if self.meta.contains_key(&format!("{}.pooling_type", self.arch())) && t.is_empty() {
            caps.push("embedding".into());
            return caps;
        }
        caps.push("completion".into());
        if t.contains("tools") || t.contains("tool_call") {
            caps.push("tools".into());
        }
        if t.contains("<think>") || t.contains("reasoning_content") || t.contains("enable_thinking") || t.contains("<|channel|>") || t.contains("thinking") {
            caps.push("thinking".into());
        }
        caps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_names() {
        let p = Path::new("/m/Qwen3-235B-Q4_K_M-00002-of-00003.gguf");
        let v = split_parts(p);
        assert_eq!(v.len(), 3);
        assert!(v[0].ends_with("Qwen3-235B-Q4_K_M-00001-of-00003.gguf"));
        assert_eq!(split_parts(Path::new("/m/a.gguf")).len(), 1);
    }

    #[test]
    fn roundtrip_small_file() {
        // Hand-built GGUF v3: two KVs, two tensors.
        let mut b: Vec<u8> = Vec::new();
        let s = |b: &mut Vec<u8>, x: &str| {
            b.extend((x.len() as u64).to_le_bytes());
            b.extend(x.as_bytes());
        };
        b.extend(b"GGUF");
        b.extend(3u32.to_le_bytes());
        b.extend(2u64.to_le_bytes());
        b.extend(3u64.to_le_bytes());
        // A long string array (like the vocab): skipped, kept as its length.
        s(&mut b, "tokenizer.ggml.tokens");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend(100u64.to_le_bytes());
        for i in 0..100 {
            s(&mut b, &format!("tok{i}"));
        }
        s(&mut b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        s(&mut b, "llama");
        s(&mut b, "llama.context_length");
        b.extend(4u32.to_le_bytes());
        b.extend(8192u32.to_le_bytes());
        for (name, off) in [("token_embd.weight", 0u64), ("blk.0.attn_q.weight", 64)] {
            s(&mut b, name);
            b.extend(2u32.to_le_bytes());
            b.extend(4u64.to_le_bytes());
            b.extend(4u64.to_le_bytes());
            b.extend(0u32.to_le_bytes());
            b.extend(off.to_le_bytes());
        }
        while b.len() % 32 != 0 {
            b.push(0);
        }
        b.extend([0u8; 128]);
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.gguf");
        std::fs::write(&p, &b).unwrap();
        let g = read(&p).unwrap();
        assert_eq!(g.arch(), "llama");
        assert_eq!(g.ctx_train(), 8192);
        assert_eq!(g.tensors.len(), 2);
        assert_eq!(g.tensors[0].bytes, 64);
        assert_eq!(g.tensors[1].bytes, 64);
        assert_eq!(g.n_params(), 32);
        assert_eq!(g.meta["tokenizer.ggml.tokens"]["array_len"], 100);
        assert!(std::sync::Arc::ptr_eq(&read_cached(&p).unwrap(), &read_cached(&p).unwrap()));
    }

    /// GGUF v3 header with the given counts, then `body`.
    fn hostile(n_tensors: u64, n_kv: u64, body: &[u8]) -> Result<Gguf> {
        let mut b: Vec<u8> = Vec::new();
        b.extend(b"GGUF");
        b.extend(3u32.to_le_bytes());
        b.extend(n_tensors.to_le_bytes());
        b.extend(n_kv.to_le_bytes());
        b.extend(body);
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("bad.gguf");
        std::fs::write(&p, &b).unwrap();
        let t = std::time::Instant::now();
        let r = read(&p);
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "took {:?}", t.elapsed());
        // The failure is memoised and stays a failure.
        assert!(read_cached(&p).is_err() == r.is_err());
        r
    }

    fn kv_header(b: &mut Vec<u8>, key: &str, t: u32) {
        b.extend((key.len() as u64).to_le_bytes());
        b.extend(key.as_bytes());
        b.extend(t.to_le_bytes());
    }

    #[test]
    fn hostile_tensor_count_is_rejected() {
        assert!(hostile(u64::MAX / 2, 0, &[0u8; 64]).is_err());
        assert!(hostile(1 << 40, 0, &[0u8; 64]).is_err());
        assert!(hostile(0, u64::MAX, &[0u8; 64]).is_err());
    }

    #[test]
    fn deeply_nested_arrays_are_rejected() {
        let mut b = Vec::new();
        kv_header(&mut b, "x", 9);
        for _ in 0..200_000 {
            b.extend(9u32.to_le_bytes());
            b.extend(1u64.to_le_bytes());
        }
        b.extend(4u32.to_le_bytes());
        b.extend(1u64.to_le_bytes());
        b.extend(0u32.to_le_bytes());
        assert!(hostile(0, 1, &b).is_err());
        // One level of nesting is still fine.
        let mut b = Vec::new();
        kv_header(&mut b, "pairs", 9);
        b.extend(9u32.to_le_bytes());
        b.extend(1u64.to_le_bytes());
        b.extend(4u32.to_le_bytes());
        b.extend(2u64.to_le_bytes());
        b.extend(7u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        let g = hostile(0, 1, &b).unwrap();
        assert_eq!(g.meta["pairs"], json!([[7, 8]]));
    }

    #[test]
    fn huge_string_lengths_in_arrays_are_rejected() {
        // Long string array whose entry claims u64::MAX bytes (was: seek by -1, loop forever).
        let mut b = Vec::new();
        kv_header(&mut b, "tokenizer.ggml.tokens", 9);
        b.extend(8u32.to_le_bytes());
        b.extend(100u64.to_le_bytes());
        for _ in 0..100 {
            b.extend(u64::MAX.to_le_bytes());
        }
        assert!(hostile(0, 1, &b).is_err());
        // Entry lengths of 2^63 + small: would seek backwards.
        let mut b = Vec::new();
        kv_header(&mut b, "t", 9);
        b.extend(8u32.to_le_bytes());
        b.extend(100u64.to_le_bytes());
        for _ in 0..100 {
            b.extend((u64::MAX - 7).to_le_bytes());
        }
        assert!(hostile(0, 1, &b).is_err());
        // An array count far beyond the file.
        let mut b = Vec::new();
        kv_header(&mut b, "t", 9);
        b.extend(8u32.to_le_bytes());
        b.extend(u64::MAX.to_le_bytes());
        b.extend([0u8; 64]);
        assert!(hostile(0, 1, &b).is_err());
    }

    #[test]
    fn fixed_array_size_overflow_is_rejected() {
        let mut b = Vec::new();
        kv_header(&mut b, "t", 9);
        b.extend(12u32.to_le_bytes());
        b.extend((u64::MAX / 4).to_le_bytes()); // * 8 overflows
        b.extend([0u8; 64]);
        assert!(hostile(0, 1, &b).is_err());
        let mut b = Vec::new();
        kv_header(&mut b, "t", 9);
        b.extend(12u32.to_le_bytes());
        b.extend((1u64 << 61).to_le_bytes()); // * 8 = 2^64 wraps to 0
        b.extend([0u8; 64]);
        assert!(hostile(0, 1, &b).is_err());
    }

    #[test]
    fn hostile_tensor_dims_and_alignment() {
        let mut b = Vec::new();
        b.extend(1u64.to_le_bytes());
        b.push(b'w');
        b.extend(u32::MAX.to_le_bytes());
        b.extend([0u8; 64]);
        assert!(hostile(1, 0, &b).is_err());
        let mut b = Vec::new();
        kv_header(&mut b, "general.alignment", 10);
        b.extend(u64::MAX.to_le_bytes());
        b.extend([0u8; 64]);
        assert!(hostile(0, 1, &b).is_err());
    }
}
