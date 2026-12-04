//! Live: load a small GGUF through the runtime selection for each compute
//! backend and check the server really used it (process GPU memory, --device).
//! `KESTREL_TEST_GGUF=/path/small.gguf cargo test -p kestrel-core --test live_runtimes -- --ignored --nocapture --test-threads=1`

use kestrel_core::{backend, library, runtime, settings::{AppSettings, ModelSettings}};

#[tokio::test]
#[ignore]
async fn each_compute_backend_loads_and_generates() {
    let Ok(path) = std::env::var("KESTREL_TEST_GGUF") else {
        eprintln!("set KESTREL_TEST_GGUF");
        return;
    };
    let m = library::import_file(std::path::Path::new(&path)).unwrap();
    let mon = kestrel_core::sysmon::SysMon::new();
    let all = runtime::list(&AppSettings::default(), true).await;
    let kinds: Vec<String> = all.iter().flat_map(|r| r.kinds()).collect();
    for compute in ["auto", "cuda", "vulkan", "cpu"] {
        if compute != "auto" && compute != "cpu" && !kinds.iter().any(|k| k == compute) {
            eprintln!("{compute}: no runtime offers it, skipped");
            continue;
        }
        let s = AppSettings { compute: compute.into(), ..Default::default() };
        let sel = runtime::choose(&s, &all).unwrap();
        let spec = backend::with_selection(backend::load_spec(&s, &ModelSettings::default(), &m), &sel);
        let mgr = kestrel_core::llamacpp::Manager::new();
        let server = mgr.ensure(&sel.runtime.server, "t", &spec, 1).await.unwrap();
        let t = std::time::Instant::now();
        let req = kestrel_core::ollama::ChatRequest {
            model: "t".into(),
            messages: vec![kestrel_core::ollama::Message { role: "user".into(), content: "Count to five.".into(), ..Default::default() }],
            tools: None,
            think: None,
            options: Default::default(),
            keep_alive: None,
            stream: true,
            tool_choice: None,
        };
        use futures_util::StreamExt;
        let mut stream = server.chat_stream(&req).await.unwrap();
        let mut text = String::new();
        while let Some(c) = stream.next().await {
            let c = c.unwrap();
            if let Some(m) = &c.message {
                text.push_str(&m.content);
            }
            if c.done || text.len() > 200 {
                break;
            }
        }
        let (gpu, _) = mon.process_usage(server.pid.unwrap());
        let offload = *server.offloaded.lock().unwrap();
        eprintln!(
            "{compute:<6} -> {} [{}] --device {:?}: {} chars in {:?}, process GPU mem {:?} MB, offloaded {:?}",
            sel.runtime.label, sel.compute, sel.device_arg, text.len(), t.elapsed(), gpu.map(|g| g / 1_000_000), offload
        );
        assert!(!text.trim().is_empty(), "{compute}: no text");
        match compute {
            "cpu" => assert!(gpu.unwrap_or(0) == 0, "cpu run used the GPU"),
            "vulkan" | "cuda" | "auto" if sel.compute != "cpu" => {
                let dev = spec.device.clone().unwrap_or_default();
                if compute == "vulkan" {
                    assert!(dev.is_empty() || dev.starts_with("Vulkan"), "{dev}");
                }
                if compute == "cuda" || (compute == "auto" && sel.compute == "cuda") {
                    assert!(gpu.unwrap_or(0) > 0, "CUDA run holds no GPU memory");
                }
            }
            _ => {}
        }
        mgr.unload("t").await;
    }
}
