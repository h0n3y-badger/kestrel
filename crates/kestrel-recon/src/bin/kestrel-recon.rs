//! kestrel-recon command line.
//!
//!   kestrel-recon mcp        MCP server on stdio (recon/pentest tools)
//!   kestrel-recon list       print the tools whose binaries are installed
//!
//! Kestrel normally runs the MCP server itself (the main binary re-execs with
//! `--recon-mcp`); this standalone binary is for external MCP clients and tests.

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("mcp") | None => kestrel_recon::mcp::serve_stdio().await,
        Some("list") => {
            for (name, bin) in kestrel_recon::installed_summary() {
                println!("{name:16} {bin}");
            }
            Ok(())
        }
        Some(other) => {
            eprintln!("usage: kestrel-recon <mcp|list>  (got {other})");
            std::process::exit(2);
        }
    }
}
