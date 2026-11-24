//! kestrel-search command line.
//!
//!   kestrel-search mcp                     MCP server on stdio
//!   kestrel-search serve [--listen ADDR]   HTTP: results page + SearXNG-style JSON
//!   kestrel-search search QUERY… [--json]  one search, printed
//!   kestrel-search fetch URL [--offset N] [--query Q]  one page as text
//!
//! Options for all: --config FILE (JSON, default ~/.config/kestrel-search/config.json),
//! --engines ddg,bing,…  --proxy URL  --allow-private  --print-config

use kestrel_search::{Config, Query, Search, format_page, format_results};
use std::sync::Arc;

const USAGE: &str = "usage: kestrel-search <mcp|serve|search|fetch> [args] [--config FILE] [--engines a,b] [--proxy URL] [--allow-private] [--listen ADDR] [--json] [--offset N] [--query Q] [--print-config]";

fn config_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(Into::into).or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?;
    Some(base.join("kestrel-search/config.json"))
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut take = |flag: &str| -> Option<String> {
        let i = args.iter().position(|a| a == flag)?;
        args.remove(i);
        (i < args.len()).then(|| args.remove(i))
    };
    let cfg_file = take("--config").map(Into::into).or_else(config_path);
    let engines = take("--engines");
    let proxy = take("--proxy");
    let listen = take("--listen").unwrap_or_else(|| "127.0.0.1:8484".into());
    let focus = take("--query");
    let offset: usize = take("--offset").and_then(|o| o.parse().ok()).unwrap_or(0);
    let mut flag = |f: &str| args.iter().position(|a| a == f).map(|i| args.remove(i)).is_some();
    let allow_private = flag("--allow-private");
    let json_out = flag("--json");
    let print_config = flag("--print-config");
    if flag("--help") || flag("-h") {
        println!("{USAGE}");
        return Ok(());
    }

    let mut cfg: Config = match cfg_file.as_ref().filter(|p| p.exists()) {
        Some(p) => serde_json::from_str(&std::fs::read_to_string(p)?).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?,
        None => Config::default(),
    };
    if let Some(e) = engines {
        cfg.engines = e.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    }
    if let Some(p) = proxy {
        cfg.proxy = p;
    }
    cfg.allow_private_fetch |= allow_private;
    if print_config {
        println!("{}", serde_json::to_string_pretty(&cfg)?);
        return Ok(());
    }
    let search = Arc::new(Search::new(cfg)?);

    let Some(cmd) = (!args.is_empty()).then(|| args.remove(0)) else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    match cmd.as_str() {
        "mcp" => kestrel_search::mcp::serve_stdio(search).await?,
        "serve" => kestrel_search::serve::serve(search, &listen).await?,
        "search" => {
            let r = search.search(&Query::new(args.join(" "))).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                println!("{}", format_results(&r));
                let eng: Vec<String> = r.engines.iter().map(|e| format!("{} {}", e.engine, if e.ok { format!("{}/{}ms", e.results, e.ms) } else { e.error.clone().unwrap_or_default() })).collect();
                eprintln!("\n{} ms · {}", r.ms, eng.join(" · "));
            }
        }
        "fetch" => {
            let url = args.first().ok_or_else(|| anyhow::anyhow!("fetch needs a URL"))?;
            let p = search.fetch(url, offset, None, json_out, focus.as_deref()).await?;
            if json_out { println!("{}", serde_json::to_string_pretty(&p)?) } else { println!("{}", format_page(&p)) }
        }
        other => {
            eprintln!("unknown command {other}\n{USAGE}");
            std::process::exit(2);
        }
    }
    Ok(())
}
