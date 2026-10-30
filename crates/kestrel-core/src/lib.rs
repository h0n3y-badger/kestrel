//! Kestrel core: everything except the GUI. Ollama client, settings, safeguards,
//! sandboxed tools, memory/notes, downloads and system monitoring.

pub mod engine;
pub mod guard;
pub mod ollama;
pub mod sandbox;
pub mod settings;
pub mod store;
pub mod sysmon;
pub mod tools;
pub mod vram;
