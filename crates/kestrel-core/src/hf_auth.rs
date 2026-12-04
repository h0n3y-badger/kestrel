//! Hugging Face access token, for gated and private repos.
//!
//! Looked up in this order:
//! 1. Kestrel's own token file (`<data dir>/hf_token`, mode 0600), set in
//!    Settings → General: plain, or encrypted with a passphrase;
//! 2. `HF_TOKEN`, then `HUGGING_FACE_HUB_TOKEN`;
//! 3. the `hf auth login` / `huggingface-cli login` file (`$HF_TOKEN_PATH`, else
//!    `$HF_HOME/token`, else `$XDG_CACHE_HOME/huggingface/token`, else
//!    `~/.cache/huggingface/token`).
//!
//! While Kestrel's own token is passphrase-protected and locked, NO token is
//! used (the env/CLI fallbacks are skipped): encrypting it means "ask me first".
//!
//! A protected token is stored as Argon2id (256 MiB, 4 passes, ~0.35 s) +
//! ChaCha20-Poly1305 and unlocked once per app run. That protects the file at
//! rest (backups, snapshots taken afterwards, other users, a model that gets past
//! the deny list); it does not protect against code running as you while the
//! app is unlocked, and in-memory copies (HTTP headers, the webview) are not
//! wiped. Copies written before encrypting (snapshots, backups) stay plaintext:
//! rotate the token after switching.
//!
//! Requests go out anonymously first; the token is only added when
//! huggingface.co answers 401/403 (gated or private repo), so ordinary searches
//! aren't tied to the account and a stale env token can't break public access.
//! The token is only ever sent to `https://huggingface.co`: never to the CDN a
//! download redirects to (reqwest drops it on cross-host redirects, and chunk
//! requests are never authorized), never to any other host.

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use zeroize::{Zeroize, Zeroizing};

/// Env vars that carry a token (removed from MCP server environments).
pub const TOKEN_ENV: &[&str] = &["HF_TOKEN", "HUGGING_FACE_HUB_TOKEN"];

static DATA_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Use the app's data dir (self-tests run with their own) instead of the default.
pub fn set_data_dir(dir: &Path) {
    let _ = DATA_DIR.set(dir.to_path_buf());
}

/// Kestrel's data dir (`~/.local/share/kestrel`, or the self-test one).
pub fn data_dir() -> PathBuf {
    match DATA_DIR.get() {
        Some(d) => d.clone(),
        None => dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("kestrel"),
    }
}

/// Kestrel's own token file.
pub fn token_file() -> PathBuf {
    data_dir().join("hf_token")
}

/// huggingface_hub's home: `$HF_HOME`, else `$XDG_CACHE_HOME/huggingface`, else `~/.cache/huggingface`.
pub fn hf_home() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("HF_HOME").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(h));
    }
    if let Some(c) = std::env::var_os("XDG_CACHE_HOME").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(c).join("huggingface"));
    }
    dirs::home_dir().map(|h| h.join(".cache/huggingface"))
}

/// The Hugging Face CLI's token file.
pub fn cli_token_file() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("HF_TOKEN_PATH").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    hf_home().map(|h| h.join("token"))
}

/// Paths the model's file tools and shell must never see, whatever the user's
/// deny list says: Kestrel's data dir (token file, its temp files) and the HF
/// home (CLI token + `stored_tokens`). Directories, so the shell sandbox masks
/// them with a tmpfs (a bind-mounted file would come back after an atomic save).
/// Paths that would hide the home dir or `/` itself are skipped.
pub fn protected_paths(home: &Path) -> Vec<PathBuf> {
    // Self-tests use a data dir that also holds their test folders: protect
    // just the token file there.
    let mut v = vec![if DATA_DIR.get().is_some_and(|d| *d != dirs::data_dir().unwrap_or_default().join("kestrel")) { token_file() } else { data_dir() }];
    v.extend(hf_home());
    if let Some(p) = std::env::var_os("HF_TOKEN_PATH").filter(|p| !p.is_empty()) {
        v.push(PathBuf::from(p));
    }
    v.retain(|p| p.is_absolute() && !home.starts_with(p));
    v
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenSource {
    Kestrel,
    EnvHfToken,
    EnvHubToken,
    HfCli,
}

// ---------- encrypted file format ----------

const MAGIC: &str = "kestrel-hf-token-v1";
const KDF_M_KIB: u32 = 256 * 1024;
const KDF_T: u32 = 4;
const KDF_P: u32 = 1;
/// Refuse files asking for more than this (a planted file must not make an unlock take minutes or GiBs).
const KDF_M_MAX_KIB: u32 = 512 * 1024;
const KDF_T_MAX: u32 = 8;
pub const MIN_PASSPHRASE: usize = 8;
/// Token files are tiny; never read more than this.
const MAX_FILE: u64 = 4096;

#[derive(Serialize, Deserialize)]
struct Sealed {
    format: String,
    kdf: String,
    m_kib: u32,
    t: u32,
    p: u32,
    salt: String,
    nonce: String,
    ct: String,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Result<Vec<u8>> {
    anyhow::ensure!(s.len().is_multiple_of(2) && s.is_ascii(), "bad hex");
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| anyhow!("bad hex"))).collect()
}

fn derive(pass: &str, salt: &[u8], m: u32, t: u32, p: u32) -> Result<Zeroizing<[u8; 32]>> {
    let params = argon2::Params::new(m, t, p, Some(32)).map_err(|e| anyhow!("argon2 params: {e}"))?;
    let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    a.hash_password_into(pass.as_bytes(), salt, &mut *key).map_err(|e| anyhow!("argon2: {e}"))?;
    Ok(key)
}

fn aead_key(key: &[u8; 32]) -> Result<ring::aead::LessSafeKey> {
    let k = ring::aead::UnboundKey::new(&ring::aead::CHACHA20_POLY1305, key).map_err(|_| anyhow!("bad key"))?;
    Ok(ring::aead::LessSafeKey::new(k))
}

fn seal_with(token: &str, pass: &str, m: u32, t: u32) -> Result<String> {
    use ring::rand::SecureRandom;
    let rng = ring::rand::SystemRandom::new();
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    rng.fill(&mut salt).map_err(|_| anyhow!("no randomness"))?;
    rng.fill(&mut nonce).map_err(|_| anyhow!("no randomness"))?;
    let key = derive(pass, &salt, m, t, KDF_P)?;
    let mut buf = Zeroizing::new(token.as_bytes().to_vec());
    aead_key(&key)?
        .seal_in_place_append_tag(ring::aead::Nonce::assume_unique_for_key(nonce), ring::aead::Aad::from(MAGIC), &mut *buf)
        .map_err(|_| anyhow!("encryption failed"))?;
    let s = Sealed {
        format: MAGIC.into(),
        kdf: "argon2id".into(),
        m_kib: m,
        t,
        p: KDF_P,
        salt: hex(&salt),
        nonce: hex(&nonce),
        ct: hex(&buf),
    };
    Ok(serde_json::to_string(&s)?)
}

/// Encrypt `token` with `pass` (the on-disk JSON).
pub fn seal(token: &str, pass: &str) -> Result<String> {
    seal_with(token, pass, KDF_M_KIB, KDF_T)
}

fn parse_sealed(text: &str) -> Option<Sealed> {
    serde_json::from_str::<Sealed>(text.trim()).ok().filter(|s| s.format == MAGIC)
}

/// Decrypt a file written by [`seal`].
pub fn open(text: &str, pass: &str) -> Result<Zeroizing<String>> {
    let s = parse_sealed(text).context("not an encrypted Kestrel token file")?;
    anyhow::ensure!(s.kdf == "argon2id", "unknown key derivation {}", s.kdf);
    anyhow::ensure!(
        (8..=KDF_M_MAX_KIB).contains(&s.m_kib) && (1..=KDF_T_MAX).contains(&s.t) && s.p == 1,
        "the token file asks for unreasonable key-derivation settings; refusing"
    );
    let salt = unhex(&s.salt)?;
    let nonce: [u8; 12] = unhex(&s.nonce)?.try_into().map_err(|_| anyhow!("bad nonce"))?;
    anyhow::ensure!(salt.len() >= 16, "bad salt");
    let key = derive(pass, &salt, s.m_kib, s.t, s.p)?;
    let mut buf = Zeroizing::new(unhex(&s.ct)?);
    let plain = aead_key(&key)?
        .open_in_place(ring::aead::Nonce::assume_unique_for_key(nonce), ring::aead::Aad::from(MAGIC), &mut *buf)
        .map_err(|_| anyhow!("wrong passphrase (or the token file is damaged)"))?;
    let t = std::str::from_utf8(plain).map_err(|_| anyhow!("damaged token file"))?;
    validate(t)
}

// ---------- reading token files ----------

/// A regular file's contents, at most [`MAX_FILE`] bytes (FIFOs, devices and
/// oversized files are ignored).
fn read_small(p: &Path) -> Option<Zeroizing<String>> {
    use std::io::Read;
    let md = std::fs::metadata(p).ok()?;
    if !md.is_file() || md.len() > MAX_FILE {
        return None;
    }
    let mut s = Zeroizing::new(String::new());
    std::fs::File::open(p).ok()?.take(MAX_FILE).read_to_string(&mut s).ok()?;
    Some(s)
}

/// What is in Kestrel's own token file.
enum Stored {
    None,
    Plain(Zeroizing<String>),
    Encrypted(String),
    /// Not a token and not a file we can decrypt (damaged, or a newer format).
    Unreadable,
}

fn read_stored(p: &Path) -> Stored {
    if !p.exists() {
        return Stored::None;
    }
    let Some(text) = read_small(p) else { return Stored::Unreadable };
    if parse_sealed(&text).is_some() {
        return Stored::Encrypted(text.trim().to_string());
    }
    let t = text.trim();
    if t.is_empty() {
        return Stored::None;
    }
    // Only a well-formed token is ever sent; anything else (JSON we don't
    // understand, garbage) is never put in a header.
    match validate(t) {
        Ok(t) => Stored::Plain(t),
        Err(_) => Stored::Unreadable,
    }
}

/// The unlocked token, with the file contents it was decrypted from (so a
/// replaced file is never answered with a stale token).
static UNLOCKED: Mutex<Option<(String, Zeroizing<String>)>> = Mutex::new(None);
/// Serializes save/unlock/lock/clear, so a slow unlock can't overwrite a newer save.
static OP: Mutex<()> = Mutex::new(());

fn op_lock() -> std::sync::MutexGuard<'static, ()> {
    OP.lock().unwrap_or_else(|e| e.into_inner())
}

fn set_unlocked(v: Option<(String, Zeroizing<String>)>) {
    *UNLOCKED.lock().unwrap_or_else(|e| e.into_inner()) = v; // the old value zeroes on drop
}

fn unlocked_for(sealed: &str) -> Option<Zeroizing<String>> {
    let g = UNLOCKED.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref().filter(|(s, _)| s == sealed).map(|(_, t)| t.clone())
}

fn env_token(name: &str) -> Option<Zeroizing<String>> {
    let v = Zeroizing::new(std::env::var(name).ok()?);
    validate(&v).ok()
}

/// The token to use, and where it came from. A locked Kestrel token means none.
pub fn token() -> Option<(Zeroizing<String>, TokenSource)> {
    match read_stored(&token_file()) {
        Stored::Plain(t) => return Some((t, TokenSource::Kestrel)),
        Stored::Encrypted(s) => return unlocked_for(&s).map(|t| (t, TokenSource::Kestrel)),
        Stored::Unreadable => return None,
        Stored::None => {}
    }
    if let Some(t) = env_token("HF_TOKEN") {
        return Some((t, TokenSource::EnvHfToken));
    }
    if let Some(t) = env_token("HUGGING_FACE_HUB_TOKEN") {
        return Some((t, TokenSource::EnvHubToken));
    }
    let text = read_small(&cli_token_file()?)?;
    validate(&text).ok().map(|t| (t, TokenSource::HfCli))
}

/// Only `https://huggingface.co/...` gets the token (exact host, default port).
pub fn is_hf_url(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else { return false };
    u.scheme() == "https" && u.host_str() == Some("huggingface.co") && u.port().is_none()
}

/// Send a request to huggingface.co anonymously; if it answers 401/403 and a
/// token is set, send it again with the token. `build` makes a fresh request.
pub async fn send(url: &str, build: impl Fn() -> reqwest::RequestBuilder) -> Result<reqwest::Response> {
    let r = build().send().await?;
    let denied = matches!(r.status().as_u16(), 401 | 403) && is_hf_url(r.url().as_str());
    if !denied || !is_hf_url(url) {
        return Ok(r);
    }
    match token() {
        Some((t, _)) => Ok(build().bearer_auth(&*t).send().await?),
        None => Ok(r),
    }
}

/// Check the shape of a token (HF tokens are `hf_` + letters/digits).
pub fn validate(token: &str) -> Result<Zeroizing<String>> {
    let t = token.trim();
    if t.is_empty() {
        bail!("the token is empty");
    }
    if !t.starts_with("hf_") || t.len() < 10 || t.len() > 256 || !t[3..].chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("that doesn't look like a Hugging Face token (they start with hf_)");
    }
    Ok(Zeroizing::new(t.to_string()))
}

fn check_passphrase(pass: &str) -> Result<()> {
    if pass.chars().count() < MIN_PASSPHRASE {
        bail!("use a passphrase of at least {MIN_PASSPHRASE} characters");
    }
    Ok(())
}

/// Write `contents` to `p` atomically with mode 0600 (a new directory is 0700).
fn write_private(p: &Path, contents: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = p.parent().context("no data dir")?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    // Created O_EXCL with a random name, 0600 from the start; rename() replaces
    // a symlink at `p` rather than following it.
    let mut tmp = tempfile::Builder::new().prefix(".hf_token.").permissions(std::fs::Permissions::from_mode(0o600)).tempfile_in(dir)?;
    tmp.as_file_mut().write_all(contents)?;
    tmp.as_file().sync_all()?;
    tmp.persist(p).map_err(|e| e.error)?;
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

fn save_locked(t: &str, passphrase: Option<&str>) -> Result<()> {
    match passphrase.filter(|p| !p.is_empty()) {
        None => {
            write_private(&token_file(), t.as_bytes())?;
            set_unlocked(None);
        }
        Some(pass) => {
            check_passphrase(pass)?;
            let sealed = seal(t, pass)?;
            write_private(&token_file(), sealed.as_bytes())?;
            set_unlocked(Some((sealed, Zeroizing::new(t.to_string()))));
        }
    }
    Ok(())
}

/// Save Kestrel's own token: plain (0600) or, with a passphrase, encrypted.
pub fn save(token: &str, passphrase: Option<&str>) -> Result<()> {
    let t = validate(token)?;
    let _g = op_lock();
    save_locked(&t, passphrase)
}

/// Unlock a passphrase-protected token for this run.
pub fn unlock(passphrase: &str) -> Result<()> {
    let _g = op_lock();
    match read_stored(&token_file()) {
        Stored::Encrypted(s) => {
            let t = open(&s, passphrase)?;
            set_unlocked(Some((s, t)));
            Ok(())
        }
        Stored::Plain(_) => bail!("the saved token has no passphrase"),
        Stored::Unreadable => bail!("the saved token file can't be read; remove it and add the token again"),
        Stored::None => bail!("no token saved in Kestrel"),
    }
}

/// Forget the unlocked token (the file stays).
pub fn lock() {
    let _g = op_lock();
    set_unlocked(None);
}

/// Re-save the saved token with a new passphrase, or without one (`None`).
/// A protected token must be unlocked first.
pub fn set_passphrase(passphrase: Option<&str>) -> Result<()> {
    let _g = op_lock();
    let t = match read_stored(&token_file()) {
        Stored::Plain(t) => t,
        Stored::Encrypted(s) => unlocked_for(&s).context("unlock the token first")?,
        Stored::Unreadable => bail!("the saved token file can't be read; remove it and add the token again"),
        Stored::None => bail!("no token saved in Kestrel"),
    };
    save_locked(&t, passphrase)
}

/// Remove Kestrel's own token (the env vars and the CLI file are left alone).
pub fn clear() -> Result<()> {
    let _g = op_lock();
    set_unlocked(None);
    match std::fs::remove_file(token_file()) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    /// Where the token in use comes from (None: no usable token).
    pub source: Option<TokenSource>,
    /// `hf_…wxyz`, never the whole token.
    pub masked: Option<String>,
    /// Kestrel has a token saved (plain or encrypted).
    pub saved: bool,
    /// The saved token is passphrase-protected.
    pub encrypted: bool,
    /// ...and not unlocked in this run (no token is used meanwhile).
    pub locked: bool,
    /// The saved file can't be used (damaged or unknown format).
    pub unreadable: bool,
    /// The saved file is readable by other users (it shouldn't be).
    pub loose_permissions: bool,
    /// Where the CLI token would be read from, for the settings hint.
    pub cli_path: Option<String>,
}

pub fn mask(t: &str) -> String {
    if t.len() <= 12 || !t.is_ascii() {
        return "hf_…".into();
    }
    format!("hf_…{}", &t[t.len() - 4..])
}

pub fn status() -> Status {
    use std::os::unix::fs::PermissionsExt;
    let p = token_file();
    let (saved, encrypted, locked, unreadable) = match read_stored(&p) {
        Stored::None => (false, false, false, false),
        Stored::Plain(_) => (true, false, false, false),
        Stored::Encrypted(s) => (true, true, unlocked_for(&s).is_none(), false),
        Stored::Unreadable => (true, false, false, true),
    };
    let found = token();
    Status {
        source: found.as_ref().map(|f| f.1),
        masked: found.as_ref().map(|f| mask(&f.0)),
        saved,
        encrypted,
        locked,
        unreadable,
        loose_permissions: saved && p.metadata().is_ok_and(|m| m.permissions().mode() & 0o077 != 0),
        cli_path: cli_token_file().map(|p| p.display().to_string()),
    }
}

/// The account a token belongs to (checks the token works).
pub async fn whoami(http: &reqwest::Client, token: &str) -> Result<String> {
    #[derive(Deserialize)]
    struct W {
        name: String,
    }
    let r = http.get("https://huggingface.co/api/whoami-v2").bearer_auth(token.trim()).send().await?;
    if r.status() == reqwest::StatusCode::UNAUTHORIZED {
        bail!("Hugging Face rejected the token (invalid or revoked)");
    }
    Ok(r.error_for_status()?.json::<W>().await?.name)
}

fn explain_with(status: reqwest::StatusCode, repo: &str, st: &Status) -> Option<String> {
    let page = format!("https://huggingface.co/{repo}");
    match status.as_u16() {
        401 => Some(if st.locked {
            format!("{repo} needs your Hugging Face token, which is locked: unlock it in Settings → General (or on the Get models page).")
        } else if st.unreadable {
            format!("{repo} needs a Hugging Face token, and the saved one can't be read: remove it in Settings → General and add it again.")
        } else if st.source.is_none() {
            format!(
                "{repo} is gated or private. Accept its terms at {page} while signed in, then add a Hugging Face \
                 read token in Settings → General (or set HF_TOKEN)."
            )
        } else {
            format!("Hugging Face rejected the token for {repo}: check it in Settings → General (it may be revoked).")
        }),
        403 => Some(format!(
            "Your Hugging Face account has no access to {repo} yet. Accept its terms at {page} (gated repos \
             may need the author's approval), then retry."
        )),
        _ => None,
    }
}

/// Turn a 401/403 from huggingface.co into something actionable.
pub fn explain(status: reqwest::StatusCode, repo: &str) -> Option<String> {
    if !matches!(status.as_u16(), 401 | 403) {
        return None;
    }
    explain_with(status, repo, &self::status())
}

/// `error_for_status`, with [`explain`]'s message for auth failures on huggingface.co.
pub fn check(resp: reqwest::Response, repo: &str) -> Result<reqwest::Response> {
    let st = resp.status();
    if is_hf_url(resp.url().as_str()) {
        if let Some(msg) = explain(st, repo) {
            bail!(msg);
        }
        if st == reqwest::StatusCode::NOT_FOUND {
            bail!("{repo} not found on Hugging Face");
        }
    }
    Ok(resp.error_for_status()?)
}

/// Zero a passphrase or token string received from the UI (best effort: the
/// IPC layer and the webview have their own copies).
pub fn wipe(mut s: String) {
    s.zeroize();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_huggingface_https_gets_the_token() {
        assert!(is_hf_url("https://huggingface.co/u/r/resolve/main/x.gguf"));
        assert!(is_hf_url("https://huggingface.co/api/models/u/r/tree/main"));
        assert!(!is_hf_url("http://huggingface.co/u/r"));
        assert!(!is_hf_url("https://cdn-lfs.hf.co/x"));
        assert!(!is_hf_url("https://cas-bridge.xethub.hf.co/x"));
        assert!(!is_hf_url("https://huggingface.co.evil.example/x"));
        assert!(!is_hf_url("https://huggingface.co:8443/x"));
        assert!(!is_hf_url("https://evil.example/?huggingface.co"));
        assert!(!is_hf_url("https://huggingface.co@evil.example/x"));
        assert!(!is_hf_url("https://registry.ollama.ai/v2/x"));
    }

    #[test]
    fn validates_and_masks() {
        assert_eq!(&*validate("  hf_abcdefghijKLMN0123 \n").unwrap(), "hf_abcdefghijKLMN0123");
        assert!(validate("").is_err());
        assert!(validate("ghp_abcdefghijklmnop").is_err());
        assert!(validate("hf_abc def ghijklmn").is_err());
        assert!(validate("hf_abc\nAuthorization: x").is_err());
        assert_eq!(mask("hf_abcdefghijKLMN0123"), "hf_…0123");
        assert_eq!(mask("hf_ab"), "hf_…");
        assert_eq!(mask("hf_ééééééééé"), "hf_…");
    }

    // Small KDF settings keep the tests fast; the format is the same.
    #[test]
    fn seal_roundtrip_and_wrong_passphrase() {
        let tok = "hf_abcdefghijKLMN0123";
        let sealed = seal_with(tok, "correct horse", 64, 1).unwrap();
        assert!(!sealed.contains(tok) && !sealed.contains("abcdefghij"));
        assert_eq!(&*open(&sealed, "correct horse").unwrap(), tok);
        let e = open(&sealed, "wrong horse").unwrap_err().to_string();
        assert!(e.contains("wrong passphrase"), "{e}");
        // Fresh salt + nonce every time.
        assert_ne!(sealed, seal_with(tok, "correct horse", 64, 1).unwrap());
    }

    #[test]
    fn tampering_is_detected() {
        let sealed = seal_with("hf_abcdefghijKLMN0123", "correct horse", 64, 1).unwrap();
        let mut s: Sealed = serde_json::from_str(&sealed).unwrap();
        let mut ct = unhex(&s.ct).unwrap();
        ct[0] ^= 1;
        s.ct = hex(&ct);
        assert!(open(&serde_json::to_string(&s).unwrap(), "correct horse").is_err());
        // Changing KDF settings changes the key: also fails.
        let mut s: Sealed = serde_json::from_str(&sealed).unwrap();
        s.t = 2;
        assert!(open(&serde_json::to_string(&s).unwrap(), "correct horse").is_err());
    }

    #[test]
    fn refuses_hostile_kdf_settings() {
        let sealed = seal_with("hf_abcdefghijKLMN0123", "correct horse", 64, 1).unwrap();
        for (m, t, p) in [(u32::MAX, 1, 1), (64, 1000, 1), (1, 1, 1), (64, 1, 4), (KDF_M_MAX_KIB + 1, 1, 1)] {
            let mut s: Sealed = serde_json::from_str(&sealed).unwrap();
            (s.m_kib, s.t, s.p) = (m, t, p);
            let e = open(&serde_json::to_string(&s).unwrap(), "correct horse").unwrap_err().to_string();
            assert!(e.contains("unreasonable"), "{e}");
        }
    }

    #[test]
    fn stored_files_are_classified_and_never_sent_raw() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("hf_token");
        assert!(matches!(read_stored(&p), Stored::None));
        std::fs::write(&p, "hf_abcdefghijKLMN0123\n").unwrap();
        assert!(matches!(read_stored(&p), Stored::Plain(t) if &*t == "hf_abcdefghijKLMN0123"));
        std::fs::write(&p, seal_with("hf_abcdefghijKLMN0123", "correct horse", 64, 1).unwrap()).unwrap();
        assert!(matches!(read_stored(&p), Stored::Encrypted(_)));
        std::fs::write(&p, "  \n").unwrap();
        assert!(matches!(read_stored(&p), Stored::None));
        // A sealed file from a newer version / with a typo is not a token.
        std::fs::write(&p, r#"{"format":"kestrel-hf-token-v2","ct":"00"}"#).unwrap();
        assert!(matches!(read_stored(&p), Stored::Unreadable));
        std::fs::write(&p, "not a token").unwrap();
        assert!(matches!(read_stored(&p), Stored::Unreadable));
        std::fs::write(&p, vec![b'a'; MAX_FILE as usize + 1]).unwrap();
        assert!(matches!(read_stored(&p), Stored::Unreadable));
    }

    #[test]
    fn private_write_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub/hf_token");
        write_private(&p, b"x").unwrap();
        assert_eq!(p.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(p.parent().unwrap().metadata().unwrap().permissions().mode() & 0o777, 0o700);
        write_private(&p, b"y").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"y");
    }

    #[test]
    fn protected_paths_never_hide_home() {
        let home = dirs::home_dir().unwrap();
        for p in protected_paths(&home) {
            assert!(p.is_absolute() && !home.starts_with(&p), "{}", p.display());
        }
        assert!(protected_paths(Path::new("/")).is_empty() || protected_paths(Path::new("/")).iter().all(|p| p != Path::new("/")));
    }

    fn st(source: Option<TokenSource>, locked: bool, unreadable: bool) -> Status {
        Status { source, masked: None, saved: locked || unreadable, encrypted: locked, locked, unreadable, loose_permissions: false, cli_path: None }
    }

    #[test]
    fn explains_auth_failures() {
        use reqwest::StatusCode as S;
        let m = explain_with(S::FORBIDDEN, "u/r", &st(None, false, false)).unwrap();
        assert!(m.contains("https://huggingface.co/u/r"), "{m}");
        assert!(explain_with(S::UNAUTHORIZED, "u/r", &st(None, false, false)).unwrap().contains("gated or private"));
        assert!(explain_with(S::UNAUTHORIZED, "u/r", &st(None, true, false)).unwrap().contains("locked"));
        assert!(explain_with(S::UNAUTHORIZED, "u/r", &st(None, false, true)).unwrap().contains("can't be read"));
        assert!(explain_with(S::UNAUTHORIZED, "u/r", &st(Some(TokenSource::Kestrel), false, false)).unwrap().contains("rejected"));
        assert!(explain(S::NOT_FOUND, "u/r").is_none());
    }
}

#[cfg(test)]
mod timing {
    /// `cargo test --release -p kestrel-core --lib hf_auth::timing -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_kdf_cost() {
        let t = std::time::Instant::now();
        let s = super::seal("hf_abcdefghijKLMN0123", "correct horse").unwrap();
        let seal = t.elapsed();
        let t = std::time::Instant::now();
        super::open(&s, "correct horse").unwrap();
        println!("seal {seal:?}, open {:?}", t.elapsed());
    }
}
