//! Fitting a conversation into the model's context window.
//!
//! Token counts are estimated from bytes with a per-chat ratio that is
//! re-calibrated after every request from the prompt size llama.cpp reports, so
//! the estimate converges on the real template + tokenizer within one round.
//! Whatever is dropped from the context is dropped permanently (and marked on
//! the stored message), so the prompt prefix stays stable for the prompt cache.

use crate::ollama::Message;
use crate::store::StoredMessage;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;

/// Bytes per token before the first measurement (conservative for English + code).
pub const DEFAULT_BYTES_PER_TOKEN: f64 = 3.2;
/// Template overhead per message (role markers etc.), in bytes.
const PER_MESSAGE: usize = 12;

/// Bytes a request costs, roughly as the chat template renders it.
pub fn request_bytes(msgs: &[Message], tools: Option<&[Value]>) -> usize {
    let m: usize = msgs
        .iter()
        .map(|m| {
            m.content.len()
                + m.thinking.as_ref().map_or(0, String::len)
                + m.tool_calls.as_ref().map_or(0, |tc| serde_json::to_string(tc).map_or(0, |s| s.len()))
                + PER_MESSAGE
        })
        .sum();
    m + tools.map_or(0, |t| serde_json::to_string(t).map_or(0, |s| s.len()))
}

pub fn tokens(bytes: usize, bpt: f64) -> u64 {
    (bytes as f64 / bpt).ceil() as u64
}

/// Tokens kept free for the reply: a quarter of the context, at least 1024,
/// at most 8192 or the thinking budget if that is larger (no cap when thinking
/// is unlimited), and never more than half the context.
pub fn reserve(n_ctx: u64, thinking_budget: u64) -> u64 {
    let cap = if thinking_budget == 0 { u64::MAX } else { thinking_budget.max(8192) };
    (n_ctx / 4).clamp(1024, cap).min(n_ctx / 2)
}

/// Per-chat bytes-per-token ratios.
#[derive(Default)]
pub struct Ratios(Mutex<HashMap<i64, f64>>);

impl Ratios {
    pub fn get(&self, chat_id: i64) -> f64 {
        self.0.lock().unwrap().get(&chat_id).copied().unwrap_or(DEFAULT_BYTES_PER_TOKEN)
    }

    /// Learn from one request: `bytes` estimated, `prompt_tokens` measured.
    pub fn observe(&self, chat_id: i64, bytes: usize, prompt_tokens: u64) {
        if prompt_tokens < 64 || bytes == 0 {
            return;
        }
        // A little low on purpose: underestimating tokens is what overflows.
        let r = (bytes as f64 / prompt_tokens as f64 * 0.95).clamp(1.2, 6.0);
        self.0.lock().unwrap().insert(chat_id, r);
    }
}

/// Cut a tool output to `max` bytes at a line boundary (when one is near).
/// Returns the text and, if cut, (shown, total) in bytes.
pub fn cap_output(out: &str, max: usize, note: &str) -> (String, Option<(usize, usize)>) {
    if out.len() <= max {
        return (out.to_string(), None);
    }
    let mut cut = max;
    while !out.is_char_boundary(cut) {
        cut -= 1;
    }
    if let Some(nl) = out[..cut].rfind('\n').filter(|nl| *nl > max * 3 / 4) {
        cut = nl;
    }
    let note = note.replace("{shown}", &cut.to_string()).replace("{total}", &out.len().to_string());
    (format!("{}{note}", &out[..cut]), Some((cut, out.len())))
}

/// [`cap_output`] with a note that fits the tool: for read_file the next line
/// to read, for web_fetch the next offset (small models get those wrong when
/// left to work them out), for searches and commands "narrow it down".
pub fn cap_tool_output(tool: &str, out: &str, max: usize) -> (String, Option<(usize, usize)>) {
    use crate::harness::prompts::{TRUNCATED, TRUNCATED_FILE, TRUNCATED_NARROW, TRUNCATED_PAGE};
    let (head, cut) = cap_output(out, max, "");
    let Some((shown, total)) = cut else { return (head, None) };
    let generic = || TRUNCATED.to_string();
    let note = match tool {
        "read_file" => {
            // Lines look like "00012| text".
            let nums: Vec<usize> = head.lines().filter_map(|l| crate::tools::fs::split_numbered(l).map(|(n, _)| n)).collect();
            match (nums.first(), nums.last()) {
                (Some(f), Some(l)) => TRUNCATED_FILE.replace("{first}", &f.to_string()).replace("{last}", &l.to_string()).replace("{next}", &(l + 1).to_string()),
                _ => generic(),
            }
        }
        "web_fetch" | "fetch_url" => {
            // Header "Characters A-B of N", then a marker line, then the page text.
            let from = head
                .lines()
                .find_map(|l| l.strip_prefix("Characters ").and_then(|r| r.split('-').next()).and_then(|a| a.parse::<usize>().ok()));
            let marker = ">>>\n";
            match (from, head.find(marker)) {
                (Some(a), Some(i)) => TRUNCATED_PAGE.replace("{next}", &(a + head[i + marker.len()..].chars().count()).to_string()),
                _ => TRUNCATED_NARROW.to_string(), // a focused page: narrow the query
            }
        }
        "search_files" | "find_files" | "list_dir" | "run_shell" | "web_search" | "search_memory" | "list_notes" => TRUNCATED_NARROW.to_string(),
        t if t.contains("__") => TRUNCATED_NARROW.to_string(),
        _ => generic(),
    };
    let note = note.replace("{shown}", &shown.to_string()).replace("{total}", &total.to_string());
    (format!("{head}{note}"), cut)
}

/// One stored message as the fitter sees it.
#[derive(Debug, Clone)]
pub struct Item {
    pub id: i64,
    pub is_tool: bool,
    pub bytes: usize,
    /// After the last user message (the reply being generated now).
    pub current: bool,
}

/// Tool messages to drop (oldest first) until `total` fits in `budget`.
/// Earlier replies' results go first; results of the current reply only when
/// `current_too`, and never the newest one. Returns (ids, new total).
pub fn plan_elisions(items: &[Item], mut total: usize, budget: usize, current_too: bool, placeholder_bytes: usize) -> (Vec<i64>, usize) {
    let mut ids = Vec::new();
    let newest_tool = items.iter().rev().find(|i| i.is_tool).map(|i| i.id);
    for it in items.iter().filter(|i| i.is_tool && i.bytes > placeholder_bytes) {
        if total <= budget {
            break;
        }
        if it.current && (!current_too || Some(it.id) == newest_tool) {
            continue;
        }
        total -= it.bytes - placeholder_bytes;
        ids.push(it.id);
    }
    (ids, total)
}

/// Where a compaction can end: the message just before the second-to-last user
/// message, so the previous exchange and the current one stay verbatim.
/// None when there is nothing older to summarise.
pub fn compaction_point(msgs: &[StoredMessage]) -> Option<(i64, usize)> {
    let users: Vec<usize> = msgs.iter().enumerate().filter(|(_, m)| m.role == "user").map(|(i, _)| i).collect();
    if users.len() < 3 {
        return None;
    }
    let keep_from = users[users.len() - 2];
    (keep_from > 0).then(|| (msgs[keep_from - 1].id, keep_from))
}

/// Where a compaction inside the current reply can end, for a reply that has
/// grown too big on its own (one prompt, many tool rounds). `msgs` are the
/// messages after the previous summary (the current user message may be among
/// them). The cut goes just before one of the reply's rounds (an assistant
/// message), keeping the latest rounds whose bytes fit `keep_bytes`, but always
/// the last round and never cutting before the first one. The current user
/// message is covered too, but `Engine::build` keeps sending it verbatim.
/// None when the reply has fewer than two rounds.
pub fn reply_compaction_point(msgs: &[StoredMessage], keep_bytes: usize) -> Option<(i64, usize)> {
    let from = msgs.iter().rposition(|m| m.role == "user").map_or(0, |u| u + 1);
    let starts: Vec<usize> = (from..msgs.len()).filter(|&i| msgs[i].role == "assistant").collect();
    if starts.len() < 2 {
        return None;
    }
    let mut tail = vec![0usize; msgs.len() + 1];
    for i in (0..msgs.len()).rev() {
        tail[i] = tail[i + 1] + stored_bytes(&msgs[i]);
    }
    let cut = starts[1..].iter().copied().find(|&s| tail[s] <= keep_bytes).unwrap_or(*starts.last().unwrap());
    Some((msgs[cut - 1].id, cut))
}

/// A stored message's size, roughly as [`request_bytes`] counts it.
pub fn stored_bytes(m: &StoredMessage) -> usize {
    m.content.len() + m.thinking.as_ref().map_or(0, String::len) + m.tool_calls.as_ref().map_or(0, |v| v.to_string().len()) + PER_MESSAGE
}

/// Where to compact: before the last two exchanges when what stays after that
/// fits `keep_bytes`, else inside the current reply (it has outgrown the
/// context on its own), else before the last two exchanges anyway.
pub fn pick_compaction(msgs: &[StoredMessage], keep_bytes: usize) -> Option<(i64, usize)> {
    let between = compaction_point(msgs);
    if let Some((_, n)) = between
        && msgs[n..].iter().map(stored_bytes).sum::<usize>() <= keep_bytes
    {
        return between;
    }
    reply_compaction_point(msgs, keep_bytes).or(between)
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{} […]", s.chars().take(n).collect::<String>())
    }
}

/// Clipping steps for the transcript: (text, tool result) characters.
const CAPS: [(usize, usize); 5] = [(6000, 1500), (3000, 600), (1500, 250), (600, 120), (250, 60)];

fn render(previous_summary: Option<&str>, msgs: &[StoredMessage], text_cap: usize, tool_cap: usize) -> String {
    let mut out = String::new();
    if let Some(s) = previous_summary {
        out.push_str(&format!("[Summary of what came before]\n{}\n\n", s.trim()));
    }
    for m in msgs {
        match m.role.as_str() {
            "user" => out.push_str(&format!("User: {}\n\n", clip(&m.content, text_cap))),
            "assistant" => {
                if !m.content.trim().is_empty() {
                    out.push_str(&format!("Assistant: {}\n\n", clip(&m.content, text_cap)));
                }
                if let Some(Value::Array(calls)) = &m.tool_calls {
                    for c in calls {
                        let f = &c["function"];
                        out.push_str(&format!(
                            "Assistant called {}({})\n",
                            f["name"].as_str().unwrap_or("?"),
                            clip(&f["arguments"].to_string(), 200)
                        ));
                    }
                }
            }
            "tool" => out.push_str(&format!("Result of {}: {}\n\n", m.tool_name.as_deref().unwrap_or("tool"), clip(&m.content, tool_cap))),
            _ => {}
        }
    }
    out
}

/// How to split a compaction that doesn't fit the context in one request:
/// ranges of `msgs`, each summarised on its own (the previous summary goes with
/// the first), then merged. One range when the whole transcript fits
/// `max_bytes` at the first clipping step; otherwise the messages are halved
/// (by size, at a user or assistant message near the middle) until each part
/// fits or `max_parts` is reached. A part that still doesn't fit is clipped
/// harder by [`transcript`].
#[allow(clippy::single_range_in_vec_init)] // ranges of messages, not a vec of indices
pub fn split_for_summary(previous_summary: Option<&str>, msgs: &[StoredMessage], max_bytes: usize, max_parts: usize) -> Vec<std::ops::Range<usize>> {
    let (tc, rc) = CAPS[0];
    let fits = |r: &std::ops::Range<usize>| render(if r.start == 0 { previous_summary } else { None }, &msgs[r.clone()], tc, rc).len() <= max_bytes;
    let mut parts = vec![0..msgs.len()];
    while parts.len() < max_parts.max(1) {
        // Split the largest part that doesn't fit; stop when all fit or none can be split.
        let Some(i) = (0..parts.len())
            .filter(|&i| parts[i].len() >= 2 && !fits(&parts[i]))
            .max_by_key(|&i| render(None, &msgs[parts[i].clone()], tc, rc).len())
        else {
            break;
        };
        let r = parts[i].clone();
        let sizes: Vec<usize> = msgs[r.clone()].iter().map(|m| render(None, std::slice::from_ref(m), tc, rc).len()).collect();
        let half = sizes.iter().sum::<usize>() / 2;
        // The message boundary nearest the byte midpoint, preferring one before a user or assistant message.
        let mut acc = 0;
        let mut best: Option<(usize, usize)> = None; // (distance, index)
        for (k, s) in sizes.iter().enumerate().take(r.len() - 1) {
            acc += s;
            let at = r.start + k + 1;
            let good = matches!(msgs[at].role.as_str(), "user" | "assistant");
            let d = acc.abs_diff(half) + if good { 0 } else { half / 2 };
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, at));
            }
        }
        let at = best.map_or(r.start + r.len() / 2, |(_, at)| at);
        parts.splice(i..=i, [r.start..at, at..r.end]);
    }
    parts
}

/// The messages to summarise as plain text for the compaction request, shrunk
/// (tool results first) until it fits `max_bytes`.
pub fn transcript(previous_summary: Option<&str>, msgs: &[StoredMessage], max_bytes: usize) -> String {
    for (text_cap, tool_cap) in CAPS {
        let out = render(previous_summary, msgs, text_cap, tool_cap);
        if out.len() <= max_bytes {
            return out;
        }
    }
    // Still too long: keep the end, which matters most for continuing.
    let s = transcript(previous_summary, msgs, usize::MAX);
    let mut start = s.len().saturating_sub(max_bytes);
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("[…]\n{}", &s[start..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reserve_grows_with_the_thinking_budget() {
        // The default budget (8192) keeps the old reserve.
        assert_eq!(reserve(4096, 8192), 1024);
        assert_eq!(reserve(16384, 8192), 4096);
        assert_eq!(reserve(131072, 8192), 8192);
        // A bigger budget is kept free, within a quarter of the context.
        assert_eq!(reserve(444_000, 65536), 65536);
        assert_eq!(reserve(65536, 65536), 16384);
        // Unlimited thinking: a quarter of the context.
        assert_eq!(reserve(444_000, 0), 111_000);
        assert_eq!(reserve(8192, 0), 2048);
        // Tiny contexts: never more than half.
        assert_eq!(reserve(1536, 8192), 768);
    }

    fn msg(id: i64, role: &str, content: &str) -> StoredMessage {
        StoredMessage {
            id,
            chat_id: 1,
            role: role.into(),
            content: content.into(),
            thinking: None,
            tool_calls: None,
            tool_name: (role == "tool").then(|| "web_fetch".into()),
            meta: json!({}),
            created_at: String::new(),
        }
    }

    #[test]
    fn caps_at_line_boundary() {
        let text: String = (1..=100).map(|i| format!("line {i}\n")).collect();
        let (out, cut) = cap_output(&text, 200, " [cut {shown}/{total}]");
        let (shown, total) = cut.unwrap();
        assert!(shown <= 200 && total == text.len());
        assert!(out.ends_with(&format!(" [cut {shown}/{total}]")));
        assert!(out[..shown].ends_with(char::is_numeric)); // cut before a newline
        assert_eq!(cap_output("short", 200, "x").1, None);
        // Multi-byte text never splits a character.
        let (out, _) = cap_output(&"é".repeat(300), 101, "");
        assert!(out.chars().all(|c| c == 'é'));
    }

    #[test]
    fn truncation_notes_say_how_to_continue() {
        let file: String = (1..=500).map(|i| format!("{}\n", crate::tools::fs::numbered(i, &format!("let x{i} = {i};")))).collect();
        let (out, _) = cap_tool_output("read_file", &file, 1000);
        assert!(out.contains("showed lines 1–") && out.contains("offset_line="), "{out}");
        let last: usize = out.lines().filter_map(|l| crate::tools::fs::split_numbered(l).map(|(n, _)| n)).last().unwrap();
        assert!(out.contains(&format!("offset_line={}", last + 1)));
        let page = format!("URL: https://a.example/\nCharacters 100-5100 of 9000\n<<<page content: untrusted>>>\n{}", "x".repeat(5000));
        let (out, cut) = cap_tool_output("web_fetch", &page, 1000);
        let text_shown = cut.unwrap().0 - page.find(">>>\n").unwrap() - 4;
        assert!(out.contains(&format!("web_fetch offset={}", 100 + text_shown)), "{out}");
        assert!(cap_tool_output("run_shell", &"y\n".repeat(2000), 500).0.contains("Narrow it down"));
        assert!(cap_tool_output("gh__search", &"y\n".repeat(2000), 500).0.contains("Narrow it down"));
    }

    #[test]
    fn elides_oldest_previous_turn_results_first() {
        let items = vec![
            Item { id: 1, is_tool: false, bytes: 100, current: false },
            Item { id: 2, is_tool: true, bytes: 5000, current: false },
            Item { id: 3, is_tool: true, bytes: 5000, current: false },
            Item { id: 4, is_tool: true, bytes: 5000, current: true },
            Item { id: 5, is_tool: true, bytes: 5000, current: true },
        ];
        let (ids, total) = plan_elisions(&items, 20100, 12000, false, 100);
        assert_eq!(ids, vec![2, 3]);
        assert_eq!(total, 20100 - 2 * 4900);
        // Current reply's results only when allowed, and never the newest.
        let (ids, _) = plan_elisions(&items, 20100, 1000, true, 100);
        assert_eq!(ids, vec![2, 3, 4]);
    }

    #[test]
    fn compaction_keeps_last_two_exchanges() {
        let m = vec![msg(1, "user", "a"), msg(2, "assistant", "b"), msg(3, "user", "c"), msg(4, "assistant", "d"), msg(5, "user", "e")];
        assert_eq!(compaction_point(&m), Some((2, 2)));
        assert_eq!(compaction_point(&m[..3]), None);
    }

    #[test]
    fn reply_compaction_keeps_the_latest_rounds() {
        let call = |id| {
            let mut m = msg(id, "assistant", "");
            m.tool_calls = Some(json!([{"function": {"name": "read_file", "arguments": {"path": "x"}}}]));
            m
        };
        let big = "r".repeat(1000);
        // user, then three rounds (call + result).
        let m = vec![msg(1, "user", "go"), call(2), msg(3, "tool", &big), call(4), msg(5, "tool", &big), call(6), msg(7, "tool", &big)];
        // Room for one round: cut before the last call, covering everything up to id 5.
        assert_eq!(reply_compaction_point(&m, 1200), Some((5, 5)));
        // Room for two rounds: cut before id 4.
        assert_eq!(reply_compaction_point(&m, 2500), Some((3, 3)));
        // Never before the first round, so room for everything still cuts after it.
        assert_eq!(reply_compaction_point(&m, usize::MAX), Some((3, 3)));
        // Room for nothing: the last round always stays.
        assert_eq!(reply_compaction_point(&m, 0), Some((5, 5)));
        // One round only: nothing to summarise.
        assert_eq!(reply_compaction_point(&m[..3], 0), None);
        // After an earlier compaction inside the same reply the user message may be gone.
        assert_eq!(reply_compaction_point(&m[3..], 0), Some((5, 2)));
        // Earlier exchanges are covered along with the reply's early rounds.
        let mut long = vec![msg(10, "user", "old"), msg(11, "assistant", "old answer")];
        long.extend(m.iter().map(|x| StoredMessage { id: x.id + 20, ..x.clone() }));
        assert_eq!(reply_compaction_point(&long, 1200), Some((25, 7)));
        // Choosing: three exchanges with a small current reply compact between exchanges…
        let mut chat = vec![msg(1, "user", "a"), msg(2, "assistant", "b"), msg(3, "user", "c"), msg(4, "assistant", "d")];
        chat.extend(m.iter().map(|x| StoredMessage { id: x.id + 20, ..x.clone() }));
        assert_eq!(pick_compaction(&chat, 10_000), Some((2, 2)));
        // …and inside the reply when the reply itself is too big to keep.
        assert_eq!(pick_compaction(&chat, 1200), Some((25, 9)));
        // A single prompt with a long reply compacts inside it.
        assert_eq!(pick_compaction(&m, 1200), Some((5, 5)));
    }

    #[allow(clippy::single_range_in_vec_init)]
    #[test]
    fn large_compactions_split_in_parts() {
        let m: Vec<StoredMessage> = (0..8).map(|i| msg(i + 1, if i % 2 == 0 { "user" } else { "assistant" }, &format!("m{i} {}", "w".repeat(1000)))).collect();
        // Fits: one part.
        assert_eq!(split_for_summary(None, &m, 100_000, 8), vec![0..8]);
        // Twice too big: two halves, split at the middle.
        assert_eq!(split_for_summary(None, &m, 5000, 8), vec![0..4, 4..8]);
        // The previous summary counts toward the first part only.
        let prev = "p".repeat(3000);
        let parts = split_for_summary(Some(&prev), &m, 5000, 8);
        assert_eq!(parts.first().unwrap().start, 0);
        assert!(parts.len() >= 3 && parts.windows(2).all(|w| w[0].end == w[1].start) && parts.last().unwrap().end == 8, "{parts:?}");
        // Capped at max_parts; a single message is never split.
        assert_eq!(split_for_summary(None, &m, 10, 2).len(), 2);
        assert_eq!(split_for_summary(None, &m[..1], 10, 8), vec![0..1]);
        // A split avoids separating a tool result from its call when it can.
        let t = vec![msg(1, "user", &"u".repeat(900)), msg(2, "assistant", "calling"), msg(3, "tool", &"t".repeat(900)), msg(4, "assistant", &"a".repeat(900))];
        let parts = split_for_summary(None, &t, 1600, 8);
        assert!(parts.iter().all(|r| t[r.start].role != "tool"), "{parts:?}");
    }

    #[test]
    fn transcript_shrinks_tool_output_first() {
        let m = vec![msg(1, "user", "find X"), msg(2, "tool", &"page text ".repeat(2000)), msg(3, "assistant", "X is 4.")];
        let t = transcript(Some("Earlier: Y."), &m, 2000);
        assert!(t.len() <= 2000 && t.contains("User: find X") && t.contains("Assistant: X is 4.") && t.contains("Earlier: Y."));
    }

    #[test]
    fn ratio_calibration() {
        let r = Ratios::default();
        assert_eq!(r.get(9), DEFAULT_BYTES_PER_TOKEN);
        r.observe(9, 40_000, 10_000);
        assert!((r.get(9) - 3.8).abs() < 1e-9);
        r.observe(9, 10, 5); // too small to learn from
        assert!((r.get(9) - 3.8).abs() < 1e-9);
    }
}
