//! Memory retrieval over the user's notes: FTS5 (BM25) always, plus cosine
//! similarity over embeddings (llama.cpp or Ollama) when an embedding model is configured.
//! The two rankings are merged with reciprocal rank fusion.

use crate::backend::Embedder;
use crate::store::{NoteHit, Store};
use anyhow::Result;
use std::collections::HashMap;

/// Embed notes that are new or edited since their last embedding (bounded batch).
pub async fn refresh_embeddings(store: &Store, emb: &Embedder<'_>, model: &str, max: usize) -> Result<usize> {
    let todo: Vec<_> = store.notes_needing_embedding(model)?.into_iter().take(max).collect();
    if todo.is_empty() {
        return Ok(0);
    }
    let inputs: Vec<String> = todo.iter().map(|n| format!("{}\n\n{}", n.title, n.body)).collect();
    let vecs = emb.embed(model, &inputs).await?;
    for (n, v) in todo.iter().zip(vecs) {
        store.set_note_embedding(n.id, model, &v)?;
    }
    Ok(todo.len())
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let (mut dot, mut na, mut nb) = (0f32, 0f32, 0f32);
    for (x, y) in a.iter().zip(b) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 { 0.0 } else { dot / (na.sqrt() * nb.sqrt()) }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MemoryResult {
    pub hits: Vec<NoteHit>,
    /// "fts" or "fts+embeddings"
    pub method: String,
}

pub async fn search(store: &Store, emb: &Embedder<'_>, embedding_model: &str, query: &str, limit: usize) -> Result<MemoryResult> {
    let fts = store.search_notes(query, limit * 2)?;
    if embedding_model.is_empty() {
        return Ok(MemoryResult { hits: fts.into_iter().take(limit).collect(), method: "fts".into() });
    }
    // Embedding failures (model not pulled, Ollama busy) fall back to FTS only.
    let sem = async {
        refresh_embeddings(store, emb, embedding_model, 64).await?;
        let q = emb.embed(embedding_model, &[query.to_string()]).await?.pop().unwrap_or_default();
        let mut scored: Vec<(i64, f32)> =
            store.note_embeddings(embedding_model)?.into_iter().map(|(id, v)| (id, cosine(&q, &v))).collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        anyhow::Ok(scored.into_iter().take(limit * 2).collect::<Vec<_>>())
    }
    .await;
    let Ok(sem) = sem else {
        return Ok(MemoryResult { hits: fts.into_iter().take(limit).collect(), method: "fts (embeddings unavailable)".into() });
    };
    let mut rrf: HashMap<i64, f64> = HashMap::new();
    for (rank, h) in fts.iter().enumerate() {
        *rrf.entry(h.id).or_default() += 1.0 / (60.0 + rank as f64);
    }
    for (rank, (id, _)) in sem.iter().enumerate() {
        *rrf.entry(*id).or_default() += 1.0 / (60.0 + rank as f64);
    }
    let mut ids: Vec<(i64, f64)> = rrf.into_iter().collect();
    ids.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut hits = Vec::new();
    for (id, score) in ids.into_iter().take(limit) {
        if let Some(h) = fts.iter().find(|h| h.id == id) {
            hits.push(NoteHit { score, ..h.clone() });
        } else if let Some(n) = store.note(id)? {
            let snippet: String = n.body.chars().take(160).collect();
            hits.push(NoteHit { id, title: n.title, snippet, score });
        }
    }
    Ok(MemoryResult { hits, method: "fts+embeddings".into() })
}
