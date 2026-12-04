//! Running as a Flatpak (see packaging/flatpak and docs/flatpak.md).
//!
//! Inside one, host programs aren't visible (`/usr` is the GNOME runtime) and
//! nested user namespaces are forbidden, so Kestrel uses what the Flatpak
//! bundles instead: llama.cpp in `/app/llama.cpp`, and the shell tool runs in a
//! portal sub-sandbox through the bundled `kestrel-sandbox` helper.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Whether this process runs inside a Flatpak sandbox.
pub fn is_flatpak() -> bool {
    static F: OnceLock<bool> = OnceLock::new();
    *F.get_or_init(|| Path::new("/.flatpak-info").is_file())
}

/// The llama.cpp build shipped in the Flatpak (Vulkan + CPU).
pub const BUNDLED_LLAMA_SERVER: &str = "/app/llama.cpp/bin/llama-server";

/// The shell tool's helper: next to Kestrel's own binary.
pub fn sandbox_helper() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("kestrel-sandbox")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("/app/bin/kestrel-sandbox"))
}
