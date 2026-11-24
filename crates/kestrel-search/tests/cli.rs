//! Drives the real `kestrel-search` binary: the MCP stdio protocol and the HTTP
//! service. Offline by default (only requests that are refused locally);
//! `cargo test -p kestrel-search -- --ignored` adds one live search per surface.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_kestrel-search");

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
}

impl Mcp {
    fn start() -> Self {
        // --config /dev/null-like: a missing file means defaults, never the user's config.
        let mut child = Command::new(BIN)
            .args(["mcp", "--config", "/nonexistent/kestrel-search.json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Self { child, stdin, out }
    }

    fn send(&mut self, v: Value) {
        writeln!(self.stdin, "{v}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad line {line:?}: {e}"))
    }

    fn call(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let r = self.recv();
        assert_eq!(r["id"], id, "{r}");
        r
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[test]
fn mcp_stdio_protocol() {
    let mut m = Mcp::start();
    let init = m.call(1, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}));
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "kestrel-search");
    m.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let tools = m.call(2, "tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["web_search", "web_fetch"]);
    assert_eq!(tools["result"]["tools"][1]["annotations"]["readOnlyHint"], true);

    for (id, url) in [(3, "http://192.168.1.1/"), (4, "http://localhost:8080/"), (5, "http://[200:1::1]/")] {
        let r = m.call(id, "tools/call", json!({"name": "web_fetch", "arguments": {"url": url}}));
        assert_eq!(r["result"]["isError"], true, "{url}: {r}");
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("turned off"), "{r}");
    }
    let alias = m.call(6, "tools/call", json!({"name": "fetch_url", "arguments": {"url": "file:///etc/passwd"}}));
    assert!(alias["result"]["content"][0]["text"].as_str().unwrap().contains("only http and https"), "{alias}");

    let missing = m.call(7, "tools/call", json!({"name": "web_search", "arguments": {}}));
    assert_eq!(missing["result"]["isError"], true);
    let unknown = m.call(8, "resources/read", json!({}));
    assert_eq!(unknown["error"]["code"], -32601);
    assert_eq!(m.call(9, "ping", json!({}))["result"], json!({}));
}

/// Start `serve` on a free port; returns (child, "127.0.0.1:port").
fn serve() -> (Child, String) {
    let mut child = Command::new(BIN)
        .args(["serve", "--listen", "127.0.0.1:0", "--config", "/nonexistent/kestrel-search.json"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    err.read_line(&mut line).unwrap();
    let addr = line.trim().rsplit("http://").next().unwrap().to_string();
    assert!(addr.starts_with("127.0.0.1:"), "{line}");
    (child, addr)
}

fn get(addr: &str, path: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    write!(s, "GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    let status = resp.split(' ').nth(1).unwrap().parse().unwrap();
    let body = resp.split_once("\r\n\r\n").map(|x| x.1.to_string()).unwrap_or_default();
    (status, body)
}

#[test]
fn http_service() {
    let (mut child, addr) = serve();
    assert_eq!(get(&addr, "/healthz"), (200, "ok\n".into()));
    let (st, body) = get(&addr, "/");
    assert_eq!(st, 200);
    assert!(body.contains(r#"<form action="/search">"#));
    // Empty query: SearXNG-shaped JSON with an error, no network needed.
    let (st, body) = get(&addr, "/search?q=&format=json");
    assert_eq!(st, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert!(v["results"].as_array().unwrap().is_empty() && v["error"].as_str().unwrap().contains("empty query"), "{v}");
    let (st, body) = get(&addr, "/fetch?url=http%3A%2F%2F10.0.0.1%2F");
    assert_eq!(st, 502);
    assert!(body.contains("not a public address"), "{body}");
    assert_eq!(get(&addr, "/nope").0, 404);
    let _ = child.kill();
}

#[test]
#[ignore = "network: one real search per surface"]
fn live_search_mcp_and_http() {
    let mut m = Mcp::start();
    m.call(1, "initialize", json!({"protocolVersion": "2025-06-18"}));
    let r = m.call(2, "tools/call", json!({"name": "web_search", "arguments": {"query": "tokio rust runtime", "engines": ["bing", "wikipedia"]}}));
    let text = r["result"]["content"][0]["text"].as_str().unwrap();
    assert!(r["result"]["isError"] == false && text.contains("tokio.rs"), "{text}");
    // A long page cut down to the passages about the query.
    let f = m.call(3, "tools/call", json!({"name": "web_fetch", "arguments": {"url": "https://tokio.rs/tokio/tutorial/spawning", "query": "move closure ownership", "max_chars": 1500}}));
    let page = f["result"]["content"][0]["text"].as_str().unwrap();
    assert!(page.contains("Passages matching the query") && page.contains("move"), "{page}");
    assert!(page.len() < 2200, "focused page too long: {}", page.len());

    let (mut child, addr) = serve();
    let (_, body) = get(&addr, "/search?q=tokio+rust+runtime&format=json&engines=bing");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert!(v["results"].as_array().unwrap().iter().any(|h| h["url"].as_str().unwrap().contains("tokio.rs")), "{v}");
    let (_, again) = get(&addr, "/search?q=tokio+rust+runtime&format=json&engines=bing");
    assert_eq!(serde_json::from_str::<Value>(&again).unwrap()["cached"], true);
    let _ = child.kill();
}
