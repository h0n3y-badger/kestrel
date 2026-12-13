//! Kestrel core: everything except the GUI. Backends (llama.cpp's llama-server,
//! Ollama, or basalt), settings, safeguards, sandboxed tools,
//! memory/notes, downloads and system monitoring.

pub mod backend;
pub mod basalt;
pub mod basalt_server;
pub mod context;
pub mod disk;
pub mod downloads;
pub mod engine;
pub mod fetch;
pub mod gguf;
pub mod guard;
pub mod hf_auth;
pub mod harness;
pub mod hub;
pub mod library;
pub mod llamacpp;
pub mod mcp;
pub mod permissions;
pub mod ollama;
pub mod pentest;
pub mod runtime;
pub mod sandbox;
pub mod settings;
pub mod store;
pub mod sysmon;
pub mod tools;
pub mod vram;
pub mod web;

/// Kestrel's data dir (set once at startup; self-tests use their own).
pub use hf_auth::{data_dir, set_data_dir};
