//! Compare the VRAM estimate with measured /api/ps sizes from bench/results/ctx.jsonl.
use kestrel_core::ollama::Ollama;
use kestrel_core::vram::{EstimateInput, Geometry, estimate, ollama_auto_batch};

#[tokio::main]
async fn main() {
    let o = Ollama::new("http://127.0.0.1:11434");
    let data = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../bench/results/ctx.jsonl")).unwrap();
    let mut geos = std::collections::HashMap::new();
    let mut errs = Vec::new();
    println!("{:<12} {:<26} {:>7} {:>8} {:>8} {:>7}", "kv", "model", "ctx", "meas GB", "est GB", "err %");
    for line in data.lines() {
        let r: serde_json::Value = serde_json::from_str(line).unwrap();
        let model = r["model"].as_str().unwrap().to_string();
        if r["size"] != r["size_vram"] {
            continue; // spilled: fit moved layers, not comparable
        }
        if !geos.contains_key(&model) {
            geos.insert(model.clone(), Geometry::from_show(&o.show(&model, true).await.unwrap()).unwrap());
        }
        let g = &geos[&model];
        let ctx = r["ctx"].as_u64().unwrap().min(g.ctx_train);
        let kv = r["label"].as_str().unwrap().trim_start_matches("kv-").to_string();
        let e = estimate(g, &EstimateInput { num_ctx: ctx, num_gpu: None, kv_type: kv.clone(), num_batch: ollama_auto_batch(ctx), num_cpu_moe: 0 }, 1.0);
        let meas = r["size_vram"].as_f64().unwrap();
        let err = (e.gpu_bytes as f64 / meas - 1.0) * 100.0;
        errs.push(err.abs());
        println!("{:<12} {:<26} {:>7} {:>8.2} {:>8.2} {:>+7.1}   (w {:.2} kv {:.2} c {:.2})", kv, &model[model.len().saturating_sub(26)..], ctx, meas / 1e9, e.gpu_bytes as f64 / 1e9, err,
            e.weights_gpu as f64 / 1e9, e.kv_gpu as f64 / 1e9, e.compute_gpu as f64 / 1e9);
    }
    errs.sort_by(f64::total_cmp);
    println!("mean |err| {:.1}%  max {:.1}%", errs.iter().sum::<f64>() / errs.len() as f64, errs.last().unwrap());
}
