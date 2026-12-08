//! Pentest/recon tooling as structured tools, for Kestrel's bundled MCP server.
//!
//! Each entry in [`CATALOG`] wraps a command-line tool (nmap, dig, smbclient, …)
//! as one MCP tool with a small, curated set of arguments — not an arbitrary
//! command line. The server only advertises a tool when its binary is on PATH
//! ([`available`]), so the model is offered exactly what the machine can run.
//!
//! Safety: commands are built as an argv list and run **without a shell**, so a
//! target or option can never be a shell injection. The `target` argument is
//! refused if it starts with `-` (no option injection into the wrapped tool).
//! The tools run as the user (network, no sandbox) — Kestrel applies the pentest
//! scope gate to every call before it runs (see `kestrel-core/src/pentest.rs`),
//! and read-only vs intrusive is flagged per tool so intrusive ones still ask.

use serde_json::{Value, json};
use std::time::Duration;

pub mod mcp;

/// One wrapped command-line tool.
pub struct Tool {
    /// MCP tool name (what the model calls).
    pub name: &'static str,
    /// Candidate binaries; the first one found on PATH is used.
    pub bins: &'static [&'static str],
    /// Read-only recon (auto-eligible) vs active/intrusive (always asks).
    pub read_only: bool,
    pub title: &'static str,
    pub desc: &'static str,
}

pub const CATALOG: &[Tool] = &[
    Tool { name: "nmap_scan", bins: &["nmap"], read_only: true, title: "Nmap scan",
        desc: "Scan a host or CIDR for live hosts, open ports and services with nmap." },
    Tool { name: "arp_scan", bins: &["arp-scan"], read_only: true, title: "ARP scan",
        desc: "Discover live hosts on the local link with arp-scan (needs root; use target or local_net)." },
    Tool { name: "masscan", bins: &["masscan"], read_only: true, title: "Masscan",
        desc: "Fast TCP port sweep of a host/CIDR with masscan (needs root)." },
    Tool { name: "dns_lookup", bins: &["dig"], read_only: true, title: "DNS lookup",
        desc: "Resolve DNS records for a name (A, AAAA, MX, NS, TXT, CNAME, SOA, ANY) with dig." },
    Tool { name: "reverse_dns", bins: &["dig"], read_only: true, title: "Reverse DNS",
        desc: "PTR (reverse) lookup for an IP address with dig." },
    Tool { name: "whois_lookup", bins: &["whois"], read_only: true, title: "WHOIS",
        desc: "WHOIS registration lookup for a domain or IP." },
    Tool { name: "dns_recon", bins: &["dnsrecon"], read_only: true, title: "DNS recon",
        desc: "Enumerate DNS for a domain (records, zone transfer, brute) with dnsrecon." },
    Tool { name: "subdomains", bins: &["subfinder", "amass", "assetfinder"], read_only: true, title: "Subdomain enum",
        desc: "Find subdomains of a domain (passive) with subfinder/amass/assetfinder." },
    Tool { name: "harvester", bins: &["theHarvester", "theharvester"], read_only: true, title: "theHarvester",
        desc: "OSINT: gather hosts/emails for a domain from public sources with theHarvester." },
    Tool { name: "http_headers", bins: &["curl"], read_only: true, title: "HTTP headers",
        desc: "Fetch the HTTP response headers of a URL (follows redirects)." },
    Tool { name: "http_get", bins: &["curl"], read_only: true, title: "HTTP GET",
        desc: "Fetch the body of a URL as text (follows redirects; output capped)." },
    Tool { name: "whatweb", bins: &["whatweb"], read_only: true, title: "WhatWeb",
        desc: "Fingerprint the technologies behind a URL with whatweb." },
    Tool { name: "wafw00f", bins: &["wafw00f"], read_only: true, title: "WAF detect",
        desc: "Detect a web application firewall in front of a URL with wafw00f." },
    Tool { name: "tls_cert", bins: &["openssl"], read_only: true, title: "TLS certificate",
        desc: "Inspect a host's TLS certificate and handshake (openssl s_client)." },
    Tool { name: "sslscan", bins: &["sslscan"], read_only: true, title: "SSL scan",
        desc: "Enumerate a host's supported TLS versions and ciphers with sslscan." },
    Tool { name: "nikto_scan", bins: &["nikto"], read_only: false, title: "Nikto",
        desc: "Scan a web server for known issues and misconfigurations with nikto (active)." },
    Tool { name: "nuclei_scan", bins: &["nuclei"], read_only: false, title: "Nuclei",
        desc: "Run nuclei templates against a URL to find known vulnerabilities (active)." },
    Tool { name: "web_dir", bins: &["ffuf", "gobuster", "feroxbuster"], read_only: false, title: "Directory brute",
        desc: "Brute-force paths/files on a web server (ffuf/gobuster/feroxbuster; needs a wordlist) (active)." },
    Tool { name: "wpscan", bins: &["wpscan"], read_only: false, title: "WPScan",
        desc: "Scan a WordPress site for version, plugins and known issues with wpscan (active)." },
    Tool { name: "smb_shares", bins: &["smbclient"], read_only: true, title: "SMB shares",
        desc: "List a host's SMB shares (null session, or user/pass) with smbclient." },
    Tool { name: "smb_enum", bins: &["enum4linux-ng", "enum4linux"], read_only: true, title: "SMB enum",
        desc: "Enumerate SMB/NetBIOS (users, shares, groups) with enum4linux-ng/enum4linux." },
    Tool { name: "smbmap", bins: &["smbmap"], read_only: true, title: "SMBMap",
        desc: "List SMB shares and access with smbmap." },
    Tool { name: "rpc_info", bins: &["rpcclient"], read_only: true, title: "RPC info",
        desc: "Query MSRPC on a host (null session) with rpcclient (default: srvinfo)." },
    Tool { name: "nbt_scan", bins: &["nbtscan"], read_only: true, title: "NetBIOS scan",
        desc: "Scan a host or range for NetBIOS names with nbtscan." },
    Tool { name: "snmp_walk", bins: &["snmpwalk"], read_only: true, title: "SNMP walk",
        desc: "Walk a host's SNMP tree (default community public, v2c) with snmpwalk." },
    Tool { name: "nfs_shows", bins: &["showmount"], read_only: true, title: "NFS exports",
        desc: "List a host's NFS exports with showmount -e." },
    Tool { name: "banner_grab", bins: &["ncat", "nc"], read_only: true, title: "Banner grab",
        desc: "Connect to host:port and read the service banner (netcat)." },
    Tool { name: "searchsploit", bins: &["searchsploit"], read_only: true, title: "SearchSploit",
        desc: "Search the local Exploit-DB copy for a product/version with searchsploit (offline)." },
];

/// The tool, by MCP name.
pub fn find(name: &str) -> Option<&'static Tool> {
    CATALOG.iter().find(|t| t.name == name)
}

/// Is any of `bins` on PATH?
pub fn available(t: &Tool) -> bool {
    t.bins.iter().any(|b| which(b).is_some())
}

/// First of the tool's binaries found on PATH.
pub fn resolve_bin(t: &Tool) -> Option<String> {
    t.bins.iter().find_map(|b| which(b))
}

/// MCP tool definitions for every available tool (installed binary present).
pub fn tool_defs() -> Vec<Value> {
    CATALOG
        .iter()
        .filter(|t| available(t))
        .map(|t| {
            let bin = resolve_bin(t).unwrap_or_default();
            json!({
                "name": t.name,
                "description": format!("{} (uses {bin})", t.desc),
                "inputSchema": schema(t.name),
                "annotations": {"title": t.title, "readOnlyHint": t.read_only, "openWorldHint": true}
            })
        })
        .collect()
}

/// (mcp name, binary) for every available tool — for a "tools enabled" summary.
pub fn installed_summary() -> Vec<(String, String)> {
    CATALOG.iter().filter_map(|t| resolve_bin(t).map(|b| (t.name.to_string(), b))).collect()
}

// ---------- running ----------

/// Run one tool. Returns (is_error, text).
pub async fn run_tool(name: &str, args: &Value) -> (bool, String) {
    let Some(t) = find(name) else { return (true, format!("unknown tool {name}")) };
    let Some(bin) = resolve_bin(t) else {
        return (true, format!("{name}: no backing tool installed (needs one of: {})", t.bins.join(", ")));
    };
    let argv = match build_argv(name, &bin, args) {
        Ok(a) => a,
        Err(e) => return (true, format!("{name}: {e}")),
    };
    run_argv(&argv, timeout(name)).await
}

fn timeout(name: &str) -> Duration {
    // Keep under the MCP client's 180 s tools/call budget.
    let secs = match name {
        "banner_grab" => 20,
        "http_headers" | "http_get" | "tls_cert" | "reverse_dns" | "dns_lookup" => 40,
        "whois_lookup" | "arp_scan" | "nfs_shows" | "rpc_info" | "nbt_scan" | "snmp_walk" => 60,
        _ => 170,
    };
    Duration::from_secs(secs)
}

const MAX_OUTPUT: usize = 60 * 1024;

async fn run_argv(argv: &[String], to: Duration) -> (bool, String) {
    use tokio::process::Command;
    let (prog, rest) = argv.split_first().expect("argv has a program");
    let mut c = Command::new(prog);
    c.args(rest)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => return (true, format!("could not start {prog}: {e}")),
    };
    let out = match tokio::time::timeout(to, child.wait_with_output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return (true, format!("{prog} failed: {e}")),
        Err(_) => return (true, format!("timed out after {} s (try a narrower scan)", to.as_secs())),
    };
    let mut text = String::new();
    let so = String::from_utf8_lossy(&out.stdout);
    let se = String::from_utf8_lossy(&out.stderr);
    if !so.trim().is_empty() {
        text.push_str(so.trim_end());
        text.push('\n');
    }
    if !se.trim().is_empty() {
        text.push_str("[stderr]\n");
        text.push_str(se.trim_end());
        text.push('\n');
    }
    if text.len() > MAX_OUTPUT {
        let cut: String = text.chars().take(MAX_OUTPUT).collect();
        text = format!("{cut}\n[output truncated at {MAX_OUTPUT} bytes]");
    }
    let code = out.status.code();
    // A tool exiting non-zero (e.g. nmap "host down") is still useful output, not
    // an MCP error; only a truly empty result with a bad code is reported as error.
    let is_error = text.trim().is_empty();
    if text.trim().is_empty() {
        text = format!("(no output; exit {})", code.map(|c| c.to_string()).unwrap_or_else(|| "signal".into()));
    } else {
        text = format!("$ {}\n{text}", shell_show(argv));
    }
    (is_error, text)
}

/// A read-only rendering of the argv, for the model to see what ran (not re-run).
fn shell_show(argv: &[String]) -> String {
    argv.iter()
        .map(|a| if a.is_empty() || a.chars().any(|c| c.is_whitespace()) { format!("'{a}'") } else { a.clone() })
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------- schemas & argv ----------

fn target_prop(desc: &str) -> Value {
    json!({"type": "string", "description": desc})
}

fn schema(name: &str) -> Value {
    let obj = |props: Value, req: &[&str]| json!({"type": "object", "properties": props, "required": req});
    match name {
        "nmap_scan" => obj(
            json!({
                "target": target_prop("host, hostname or CIDR, e.g. 192.168.1.10 or 192.168.1.0/24"),
                "profile": {"type": "string", "enum": ["ping", "quick", "top", "full", "service", "scripts", "udp"],
                    "description": "ping=host discovery, quick=top 100, top=top 1000, full=all TCP, service=version, scripts=version+default scripts, udp=top UDP. Default quick."},
                "ports": {"type": "string", "description": "override ports, e.g. 22,80,443 or 1-1024"}
            }),
            &["target"],
        ),
        "arp_scan" => obj(json!({"target": target_prop("host or CIDR on the local link"), "local_net": {"type": "boolean", "description": "scan the whole local network instead of target"}}), &[]),
        "masscan" => obj(json!({"target": target_prop("host or CIDR"), "ports": {"type": "string", "description": "ports, default 1-1000"}, "rate": {"type": "integer", "description": "packets/sec, default 1000"}}), &["target"]),
        "dns_lookup" => obj(json!({"target": target_prop("domain or host name"), "record": {"type": "string", "enum": ["A", "AAAA", "MX", "NS", "TXT", "CNAME", "SOA", "ANY"], "description": "record type, default A"}, "server": {"type": "string", "description": "DNS server to query"}}), &["target"]),
        "reverse_dns" => obj(json!({"target": target_prop("IP address")}), &["target"]),
        "whois_lookup" => obj(json!({"target": target_prop("domain or IP")}), &["target"]),
        "dns_recon" => obj(json!({"target": target_prop("domain"), "type": {"type": "string", "enum": ["std", "axfr", "brt", "srv"], "description": "default std"}}), &["target"]),
        "subdomains" => obj(json!({"target": target_prop("domain, e.g. example.com")}), &["target"]),
        "harvester" => obj(json!({"target": target_prop("domain"), "source": {"type": "string", "description": "data source, default bing"}}), &["target"]),
        "http_headers" | "http_get" => obj(json!({"target": target_prop("URL (http/https)")}), &["target"]),
        "whatweb" | "wafw00f" | "nikto_scan" | "nuclei_scan" | "wpscan" => obj(json!({"target": target_prop("URL (http/https)")}), &["target"]),
        "web_dir" => obj(json!({"target": target_prop("base URL, e.g. http://host/"), "wordlist": {"type": "string", "description": "path to a wordlist (default: a common list if installed)"}}), &["target"]),
        "tls_cert" | "sslscan" => obj(json!({"target": target_prop("host or host:port"), "port": {"type": "integer", "description": "default 443"}}), &["target"]),
        "smb_shares" => obj(json!({"target": target_prop("host"), "user": {"type": "string"}, "password": {"type": "string"}}), &["target"]),
        "smb_enum" | "smbmap" | "nbt_scan" | "nfs_shows" => obj(json!({"target": target_prop("host or range")}), &["target"]),
        "rpc_info" => obj(json!({"target": target_prop("host"), "command": {"type": "string", "description": "rpcclient command, default srvinfo"}}), &["target"]),
        "snmp_walk" => obj(json!({"target": target_prop("host"), "community": {"type": "string", "description": "default public"}, "oid": {"type": "string"}}), &["target"]),
        "banner_grab" => obj(json!({"target": target_prop("host"), "port": {"type": "integer"}}), &["target", "port"]),
        "searchsploit" => obj(json!({"query": {"type": "string", "description": "product and/or version, e.g. 'vsftpd 2.3.4'"}}), &["query"]),
        _ => obj(json!({"target": target_prop("target")}), &["target"]),
    }
}

fn s(args: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| args.get(*k).and_then(|v| v.as_str()).map(|s| s.trim().to_string())).filter(|s| !s.is_empty())
}

fn i(args: &Value, key: &str) -> Option<i64> {
    args.get(key).and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
}

/// The target argument, refusing an empty one or one that would inject an option.
fn target(args: &Value) -> Result<String, String> {
    let t = s(args, &["target", "host", "url", "ip", "domain", "address"]).ok_or("missing target")?;
    if t.starts_with('-') {
        return Err("target must not start with '-'".into());
    }
    Ok(t)
}

/// Strip scheme/port from a URL or host:port to a bare host (for tools that want one).
fn host_of(t: &str) -> String {
    let mut h = t;
    if let Some(p) = h.find("://") {
        h = &h[p + 3..];
    }
    if let Some(slash) = h.find('/') {
        h = &h[..slash];
    }
    if let Some(at) = h.rfind('@') {
        h = &h[at + 1..];
    }
    // host:port (one colon, numeric port) → host
    if h.matches(':').count() == 1 {
        if let Some((host, port)) = h.split_once(':') {
            if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) {
                return host.to_string();
            }
        }
    }
    h.to_string()
}

fn default_wordlist() -> Option<String> {
    for p in [
        "/usr/share/seclists/Discovery/Web-Content/common.txt",
        "/usr/share/seclists/Discovery/Web-Content/directory-list-2.3-small.txt",
        "/usr/share/wordlists/dirb/common.txt",
        "/usr/share/wordlists/dirbuster/directory-list-2.3-medium.txt",
    ] {
        if std::path::Path::new(p).exists() {
            return Some(p.to_string());
        }
    }
    None
}

fn build_argv(name: &str, bin: &str, args: &Value) -> Result<Vec<String>, String> {
    let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let mut a: Vec<String> = vec![bin.to_string()];
    match name {
        "nmap_scan" => {
            let t = target(args)?;
            let profile = s(args, &["profile", "scan_type", "type"]).unwrap_or_else(|| "quick".into());
            a.extend(v(&["--open"]));
            match profile.as_str() {
                "ping" => a.push("-sn".into()),
                "quick" => a.extend(v(&["-T4", "-F"])),
                "top" => a.extend(v(&["-T4", "--top-ports", "1000"])),
                "full" => a.extend(v(&["-T4", "-p-"])),
                "service" => a.extend(v(&["-T4", "-sV", "--top-ports", "1000"])),
                "scripts" => a.extend(v(&["-T4", "-sV", "-sC", "--top-ports", "1000"])),
                "udp" => a.extend(v(&["-sU", "-T4", "--top-ports", "50"])),
                other => return Err(format!("unknown profile {other}")),
            }
            if let Some(p) = s(args, &["ports", "port"]) {
                if p.starts_with('-') {
                    return Err("ports must not start with '-'".into());
                }
                a.extend(["-p".into(), p]);
            }
            a.push(t);
        }
        "arp_scan" => {
            if args.get("local_net").and_then(Value::as_bool).unwrap_or(false) {
                a.push("--localnet".into());
            } else {
                a.push(target(args)?);
            }
        }
        "masscan" => {
            let t = target(args)?;
            let ports = s(args, &["ports"]).unwrap_or_else(|| "1-1000".into());
            if ports.starts_with('-') {
                return Err("ports must not start with '-'".into());
            }
            let rate = i(args, "rate").unwrap_or(1000).clamp(1, 100000).to_string();
            a.extend(["-p".into(), ports, "--rate".into(), rate, t]);
        }
        "dns_lookup" => {
            let t = target(args)?;
            if let Some(srv) = s(args, &["server"]) {
                a.push(format!("@{}", host_of(&srv)));
            }
            a.extend(v(&["+noall", "+answer", "+comments"]));
            a.push(t);
            if let Some(r) = s(args, &["record", "type"]) {
                a.push(r.to_uppercase());
            }
        }
        "reverse_dns" => a.extend(["-x".into(), target(args)?, "+short".into()]),
        "whois_lookup" => a.push(target(args)?),
        "dns_recon" => {
            a.extend(["-d".into(), target(args)?]);
            if let Some(t) = s(args, &["type"]) {
                a.extend(["-t".into(), t]);
            }
        }
        "subdomains" => {
            let d = target(args)?;
            match bin.rsplit('/').next().unwrap_or(bin) {
                "subfinder" => a.extend(["-silent".into(), "-d".into(), d]),
                "amass" => a.extend(["enum".into(), "-passive".into(), "-d".into(), d]),
                "assetfinder" => a.extend(["--subs-only".into(), d]),
                other => return Err(format!("unsupported backend {other}")),
            }
        }
        "harvester" => {
            a.extend(["-d".into(), target(args)?, "-b".into(), s(args, &["source", "b"]).unwrap_or_else(|| "bing".into())]);
        }
        "http_headers" => a.extend(["-sS".into(), "-I".into(), "-L".into(), "--max-time".into(), "30".into(), target(args)?]),
        "http_get" => a.extend(["-sS".into(), "-L".into(), "--max-time".into(), "30".into(), target(args)?]),
        "whatweb" => a.extend(["--color=never".into(), target(args)?]),
        "wafw00f" => a.push(target(args)?),
        "nikto_scan" => a.extend(["-host".into(), target(args)?, "-nointeractive".into(), "-maxtime".into(), "150s".into()]),
        "nuclei_scan" => a.extend(["-silent".into(), "-nc".into(), "-u".into(), target(args)?]),
        "web_dir" => {
            let t = target(args)?;
            let wl = s(args, &["wordlist", "wl"]).or_else(default_wordlist).ok_or("no wordlist given and none found (install seclists or pass wordlist)")?;
            if wl.starts_with('-') {
                return Err("wordlist path must not start with '-'".into());
            }
            match bin.rsplit('/').next().unwrap_or(bin) {
                "ffuf" => a.extend(["-s".into(), "-u".into(), format!("{}/FUZZ", t.trim_end_matches('/')), "-w".into(), wl]),
                "gobuster" => a.extend(["dir".into(), "-q".into(), "-u".into(), t, "-w".into(), wl]),
                "feroxbuster" => a.extend(["-q".into(), "-u".into(), t, "-w".into(), wl]),
                other => return Err(format!("unsupported backend {other}")),
            }
        }
        "wpscan" => a.extend(["--url".into(), target(args)?, "--no-banner".into(), "--format".into(), "cli-no-color".into()]),
        "tls_cert" => {
            let t = target(args)?;
            let host = host_of(&t);
            let port = i(args, "port").unwrap_or(443);
            a.extend(["s_client".into(), "-connect".into(), format!("{host}:{port}"), "-servername".into(), host]);
        }
        "sslscan" => {
            let t = target(args)?;
            let tgt = match i(args, "port") {
                Some(p) => format!("{}:{p}", host_of(&t)),
                None => t,
            };
            a.extend(["--no-colour".into(), tgt]);
        }
        "smb_shares" => {
            let t = host_of(&target(args)?);
            a.extend(["-L".into(), t]);
            match (s(args, &["user", "username"]), s(args, &["password", "pass"])) {
                (Some(u), Some(p)) => a.extend(["-U".into(), format!("{u}%{p}")]),
                (Some(u), None) => a.extend(["-U".into(), u, "-N".into()]),
                _ => a.push("-N".into()),
            }
        }
        "smb_enum" => {
            let flag = if bin.contains("enum4linux-ng") { "-A" } else { "-a" };
            a.extend([flag.into(), host_of(&target(args)?)]);
        }
        "smbmap" => a.extend(["-H".into(), host_of(&target(args)?)]),
        "rpc_info" => {
            a.extend(["-U".into(), String::new(), "-N".into(), host_of(&target(args)?), "-c".into(), s(args, &["command", "cmd"]).unwrap_or_else(|| "srvinfo".into())]);
        }
        "nbt_scan" => a.push(target(args)?),
        "snmp_walk" => {
            a.extend(["-v2c".into(), "-c".into(), s(args, &["community"]).unwrap_or_else(|| "public".into()), host_of(&target(args)?)]);
            if let Some(oid) = s(args, &["oid"]) {
                a.push(oid);
            }
        }
        "nfs_shows" => a.extend(["-e".into(), host_of(&target(args)?)]),
        "banner_grab" => {
            let host = host_of(&target(args)?);
            let port = i(args, "port").ok_or("missing port")?;
            match bin.rsplit('/').next().unwrap_or(bin) {
                "ncat" => a.extend(["--recv-only".into(), "-w".into(), "5".into(), host, port.to_string()]),
                _ => a.extend(["-w".into(), "5".into(), host, port.to_string()]),
            }
        }
        "searchsploit" => {
            let q = s(args, &["query", "q", "target"]).ok_or("missing query")?;
            if q.starts_with('-') {
                return Err("query must not start with '-'".into());
            }
            a.extend(["--color".into(), q]);
        }
        other => return Err(format!("no argv builder for {other}")),
    }
    Ok(a)
}

/// Find a binary on PATH.
pub fn which(bin: &str) -> Option<String> {
    if bin.contains('/') {
        return std::path::Path::new(bin).is_file().then(|| bin.to_string());
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(bin);
        if let Ok(md) = std::fs::metadata(&cand) {
            if md.is_file() {
                return Some(cand.display().to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_is_shell_free_and_target_checked() {
        // Target cannot inject an option into the wrapped tool.
        assert!(build_argv("nmap_scan", "nmap", &json!({"target": "-oG /tmp/x"})).is_err());
        // A normal nmap quick scan.
        let a = build_argv("nmap_scan", "nmap", &json!({"target": "192.168.1.10"})).unwrap();
        assert_eq!(a[0], "nmap");
        assert!(a.contains(&"-F".to_string()) && a.last().unwrap() == "192.168.1.10");
        // Ports override.
        let a = build_argv("nmap_scan", "nmap", &json!({"target": "h", "profile": "top", "ports": "22,80"})).unwrap();
        assert!(a.windows(2).any(|w| w[0] == "-p" && w[1] == "22,80"));
    }

    #[test]
    fn host_extraction() {
        assert_eq!(host_of("http://user@example.com:8080/path"), "example.com");
        assert_eq!(host_of("192.168.1.1:443"), "192.168.1.1");
        assert_eq!(host_of("plainhost"), "plainhost");
    }

    #[test]
    fn curl_and_tls_shapes() {
        let a = build_argv("http_headers", "curl", &json!({"target": "https://x.test"})).unwrap();
        assert!(a.contains(&"-I".to_string()) && a.last().unwrap() == "https://x.test");
        let a = build_argv("tls_cert", "openssl", &json!({"target": "example.com", "port": 8443})).unwrap();
        assert!(a.windows(2).any(|w| w[0] == "-connect" && w[1] == "example.com:8443"));
    }

    #[test]
    fn catalog_names_unique_and_have_schemas() {
        let mut seen = std::collections::HashSet::new();
        for t in CATALOG {
            assert!(seen.insert(t.name), "dup {}", t.name);
            assert!(schema(t.name)["type"] == "object", "no schema for {}", t.name);
            assert!(!t.bins.is_empty());
        }
    }
}
