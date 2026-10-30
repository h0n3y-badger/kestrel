//! Kestrel core: everything except the GUI. Ollama client, settings, safeguards,
//! sandboxed tools, memory/notes, downloads and system monitoring.

pub mod disk;
pub mod downloads;
pub mod engine;
pub mod guard;
pub mod hub;
pub mod ollama;
pub mod sandbox;
pub mod settings;
pub mod store;
pub mod sysmon;
pub mod tools;
pub mod vram;
