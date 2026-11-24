//! Kestrel core: everything except the GUI. Backends (llama.cpp's llama-server,
//! or Ollama), settings, safeguards, sandboxed tools, memory/notes, downloads
//! and system monitoring.

pub mod backend;
pub mod disk;
pub mod downloads;
pub mod engine;
pub mod fetch;
pub mod gguf;
pub mod guard;
pub mod hub;
pub mod library;
pub mod llamacpp;
pub mod mcp;
pub mod ollama;
pub mod sandbox;
pub mod settings;
pub mod store;
pub mod sysmon;
pub mod tools;
pub mod vram;
pub mod web;
