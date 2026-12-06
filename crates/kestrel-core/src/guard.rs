//! Runaway safeguards: streaming repetition detection, token budgets and tool-call limits.
//!
//! The repetition detector runs on every streamed delta, separately for the
//! thinking stream and the answer stream, and trips on three patterns:
//!
//! * a periodic tail: the last `p` units repeat the `p` before them, several times
//!   over (classic token loops: "foo bar foo bar foo bar ...");
//! * the same sentence or line coming back again and again;
//! * the same opening words starting many sentences ("The user wants ... The user
//!   wants ..."), which catches a model restating itself with small variations.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RepetitionConfig {
    pub enabled: bool,
    /// Longest loop period looked for, in units (words / symbols).
    pub max_period: usize,
    /// A periodic tail must cover at least this many units...
    pub min_loop_units: usize,
    /// ...and repeat at least this many times.
    pub min_loop_repeats: usize,
    /// Same normalized sentence this many times trips the detector (thinking).
    pub max_same_sentence: usize,
    /// Same for the answer stream, where some repetition is normal.
    pub max_same_sentence_answer: usize,
    /// Sentences shorter than this (chars, normalized) are ignored for the
    /// sentence and opening checks ("}", "Yes.", "return None").
    pub min_sentence_chars: usize,
    /// Number of leading words compared for the "same opening" check.
    pub opening_words: usize,
    /// Same opening this many times trips the detector (thinking stream).
    pub max_same_opening_thinking: usize,
    /// Same opening this many times trips the detector (answer stream).
    pub max_same_opening_answer: usize,
}

impl Default for RepetitionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_period: 200,
            min_loop_units: 60,
            min_loop_repeats: 4,
            max_same_sentence: 5,
            max_same_sentence_answer: 7,
            min_sentence_chars: 24,
            opening_words: 4,
            max_same_opening_thinking: 8,
            max_same_opening_answer: 12,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RepetitionHit {
    pub kind: &'static str,
    /// The repeated text, shortened, for the "stopped: repetition detected" message.
    pub sample: String,
    pub count: usize,
}

/// Incremental detector for one stream (thinking or answer).
pub struct RepetitionDetector {
    cfg: RepetitionConfig,
    is_thinking: bool,
    units: Vec<u64>,
    unit_text: Vec<String>,
    /// runs[p] = how many consecutive latest units equal the unit `p` earlier.
    runs: Vec<usize>,
    partial_unit: String,
    sentence: String,
    sentences: HashMap<String, usize>,
    openings: HashMap<String, usize>,
    /// Current line, to spot ``` fences: inside code only the loop check runs.
    line: String,
    in_code: bool,
    /// Units that contain a letter or digit, parallel to `units`.
    unit_is_word: Vec<bool>,
}

fn hash_unit(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.to_lowercase().hash(&mut h);
    h.finish()
}

fn normalize_sentence(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
            space = false;
        } else if !space && !out.is_empty() {
            out.push(' ');
            space = true;
        }
    }
    out.trim_end().to_string()
}

impl RepetitionDetector {
    pub fn new(cfg: RepetitionConfig, is_thinking: bool) -> Self {
        let runs = vec![0; cfg.max_period + 1];
        Self {
            cfg,
            is_thinking,
            units: Vec::new(),
            unit_text: Vec::new(),
            runs,
            partial_unit: String::new(),
            sentence: String::new(),
            sentences: HashMap::new(),
            openings: HashMap::new(),
            line: String::new(),
            in_code: false,
            unit_is_word: Vec::new(),
        }
    }

    /// Feed a streamed delta. Returns a hit as soon as a pattern is detected.
    pub fn push(&mut self, delta: &str) -> Option<RepetitionHit> {
        if !self.cfg.enabled {
            return None;
        }
        for c in delta.chars() {
            if let Some(hit) = self.push_char(c) {
                return Some(hit);
            }
        }
        None
    }

    fn push_char(&mut self, c: char) -> Option<RepetitionHit> {
        // Units: runs of alphanumerics, or single other non-space chars.
        if c.is_alphanumeric() || c == '_' || c == '\'' {
            self.partial_unit.push(c);
        } else {
            if let Some(hit) = self.flush_unit() {
                return Some(hit);
            }
            if !c.is_whitespace() {
                let s = c.to_string();
                if let Some(hit) = self.push_unit(s) {
                    return Some(hit);
                }
            }
        }
        if c == '\n' {
            let fence = self.line.trim_start().starts_with("```");
            self.line.clear();
            if fence {
                self.in_code = !self.in_code;
                self.sentence.clear();
                return None;
            }
        } else {
            self.line.push(c);
        }
        if self.in_code {
            return None;
        }
        // Sentences end at . ! ? or newline.
        if matches!(c, '.' | '!' | '?' | '\n' | '。') {
            return self.end_sentence();
        }
        self.sentence.push(c);
        None
    }

    fn flush_unit(&mut self) -> Option<RepetitionHit> {
        if self.partial_unit.is_empty() {
            return None;
        }
        let u = std::mem::take(&mut self.partial_unit);
        self.push_unit(u)
    }

    fn push_unit(&mut self, text: String) -> Option<RepetitionHit> {
        let h = hash_unit(&text);
        self.units.push(h);
        self.unit_is_word.push(text.chars().any(char::is_alphanumeric));
        self.unit_text.push(text);
        let n = self.units.len();
        let maxp = self.cfg.max_period.min(n - 1);
        for p in 1..=maxp {
            if self.units[n - 1] == self.units[n - 1 - p] {
                self.runs[p] += 1;
                // run of r*p matching units means the last p units repeated r+1 times.
                let repeats = self.runs[p] / p + 1;
                let covered = self.runs[p] + p;
                // Tiny periods ("0, 0, 0", "- - -") need far more coverage, and a
                // block of pure symbols ("=====", "} } }") never counts.
                // (Cheap checks first: `need` is never below min_loop_units, so the
                // distinct-unit count is only built for a run that could fire.)
                if repeats < self.cfg.min_loop_repeats || covered < self.cfg.min_loop_units {
                    continue;
                }
                let block = &self.units[n - p..];
                let tiny = block.iter().collect::<std::collections::HashSet<_>>().len() <= 2;
                let need = if tiny { self.cfg.min_loop_units * 3 } else { self.cfg.min_loop_units };
                if covered >= need && self.unit_is_word[n - p..].iter().any(|w| *w) {
                    let sample = self.unit_text[n - p..].join(" ");
                    self.runs[p] = 0;
                    return Some(RepetitionHit { kind: "loop", sample: shorten(&sample), count: repeats });
                }
            } else {
                self.runs[p] = 0;
            }
        }
        // Keep memory bounded: only the last max_period*min_loop_repeats+1 units matter.
        let keep = self.cfg.max_period * (self.cfg.min_loop_repeats + 1) + 1;
        if self.units.len() > keep * 2 {
            let drop = self.units.len() - keep;
            self.units.drain(..drop);
            self.unit_text.drain(..drop);
            self.unit_is_word.drain(..drop);
        }
        None
    }

    fn end_sentence(&mut self) -> Option<RepetitionHit> {
        let raw = std::mem::take(&mut self.sentence);
        let norm = normalize_sentence(&raw);
        if norm.chars().count() < self.cfg.min_sentence_chars {
            return None;
        }
        let n = self.sentences.entry(norm.clone()).or_insert(0);
        *n += 1;
        let limit = if self.is_thinking { self.cfg.max_same_sentence } else { self.cfg.max_same_sentence_answer };
        if *n >= limit {
            return Some(RepetitionHit { kind: "sentence", sample: shorten(raw.trim()), count: *n });
        }
        let opening: Vec<&str> = norm.split(' ').take(self.cfg.opening_words).collect();
        if opening.len() == self.cfg.opening_words {
            let key = opening.join(" ");
            let n = self.openings.entry(key.clone()).or_insert(0);
            *n += 1;
            let limit = if self.is_thinking {
                self.cfg.max_same_opening_thinking
            } else {
                self.cfg.max_same_opening_answer
            };
            if *n >= limit {
                return Some(RepetitionHit { kind: "opening", sample: format!("{key} …"), count: *n });
            }
        }
        None
    }
}

fn shorten(s: &str) -> String {
    let s = s.trim();
    if s.chars().count() <= 120 { s.to_string() } else { s.chars().take(117).collect::<String>() + "…" }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Budgets {
    /// Max thinking tokens per thinking block, i.e. per request; each tool
    /// round starts a new block (0 = unlimited).
    pub thinking_tokens: u64,
    /// Max total generated tokens per reply, thinking + answer, across tool rounds.
    pub total_tokens: u64,
    /// Max tool calls per reply.
    pub tool_calls: u32,
    /// Wall-clock limit per reply, seconds (0 = none).
    pub wall_seconds: u64,
}

impl Default for Budgets {
    fn default() -> Self {
        Self { thinking_tokens: 8192, total_tokens: 16384, tool_calls: 12, wall_seconds: 600 }
    }
}

/// Room for the answer after a full thinking block, when a model's own
/// thinking budget sizes its reply budget.
pub const ANSWER_ROOM: u64 = 8192;

/// Budgets a mode or a model sets; `None` = the level below.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct BudgetOverrides {
    pub tool_calls: Option<u32>,
    pub total_tokens: Option<u64>,
    pub thinking_tokens: Option<u64>,
    pub wall_seconds: Option<u64>,
}

impl Budgets {
    /// These budgets with `o`'s values over them.
    pub fn overridden(&self, o: &BudgetOverrides) -> Budgets {
        Budgets {
            tool_calls: o.tool_calls.unwrap_or(self.tool_calls),
            total_tokens: o.total_tokens.unwrap_or(self.total_tokens),
            thinking_tokens: o.thinking_tokens.unwrap_or(self.thinking_tokens),
            wall_seconds: o.wall_seconds.unwrap_or(self.wall_seconds),
        }
    }

    /// A model's own budgets over these (the app's, with the mode's applied).
    /// A model that sets a thinking budget but no reply budget gets a reply
    /// budget that never cuts a thinking block short: at least one full block
    /// plus [`ANSWER_ROOM`], and none at all when its thinking is unlimited.
    pub fn for_model(&self, m: &BudgetOverrides) -> Budgets {
        let mut b = self.overridden(m);
        if let (Some(think), None) = (m.thinking_tokens, m.total_tokens)
            && b.total_tokens > 0
        {
            b.total_tokens = if think == 0 { 0 } else { b.total_tokens.max(think.saturating_add(ANSWER_ROOM)) };
        }
        b
    }
}

/// Why a reply was stopped by a safeguard.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum StopReason {
    Repetition { stream: &'static str, hit: RepetitionHit },
    ThinkingBudget { limit: u64 },
    TotalBudget { limit: u64 },
    ToolCallCap { limit: u32 },
    RepeatedToolCall { name: String },
    Timeout { seconds: u64 },
    User,
}

impl StopReason {
    pub fn message(&self) -> String {
        match self {
            StopReason::Repetition { stream, hit } => {
                format!("stopped: repetition detected in {stream} ({} ×{}: “{}”)", hit.kind, hit.count, hit.sample)
            }
            StopReason::ThinkingBudget { limit } => format!("stopped: thinking budget of {limit} tokens reached"),
            StopReason::TotalBudget { limit } => format!("stopped: reply budget of {limit} tokens reached"),
            StopReason::ToolCallCap { limit } => format!("stopped: more than {limit} tool calls in one reply"),
            StopReason::RepeatedToolCall { name } => {
                format!("stopped: the model kept repeating the same {name} call with the same arguments")
            }
            StopReason::Timeout { seconds } => format!("stopped: reply took longer than {seconds} s"),
            StopReason::User => "stopped by you".into(),
        }
    }
}

/// Counts tool calls in one reply and spots identical repeats.
#[derive(Default)]
pub struct ToolCallTracker {
    seen: HashMap<String, u32>,
    total: u32,
}

pub enum ToolCallVerdict {
    Run,
    /// Same call again: don't run it, tell the model it is a duplicate.
    Duplicate,
    Stop(StopReason),
}

impl ToolCallTracker {
    /// An approved action ran (a file was written, a command ran): other calls
    /// can now give different results, so they are no longer repeats. The
    /// action itself still is: the same command again right after itself
    /// changes nothing. The total still counts toward the cap.
    pub fn changed_by(&mut self, name: &str, args: &serde_json::Value) {
        self.seen.clear();
        self.seen.insert(format!("{name}\u{0}{}", canonical_json(args)), 1);
    }

    pub fn check(&mut self, name: &str, args: &serde_json::Value, cap: u32) -> ToolCallVerdict {
        self.total += 1;
        if cap > 0 && self.total > cap {
            return ToolCallVerdict::Stop(StopReason::ToolCallCap { limit: cap });
        }
        let key = format!("{name}\u{0}{}", canonical_json(args));
        let n = self.seen.entry(key).or_insert(0);
        *n += 1;
        match *n {
            1 => ToolCallVerdict::Run,
            2 => ToolCallVerdict::Duplicate,
            _ => ToolCallVerdict::Stop(StopReason::RepeatedToolCall { name: name.into() }),
        }
    }
}

/// JSON with object keys sorted, so `{a,b}` and `{b,a}` compare equal.
pub fn canonical_json(v: &serde_json::Value) -> String {
    use serde_json::Value;
    match v {
        Value::Object(m) => {
            let mut keys: Vec<_> = m.keys().collect();
            keys.sort();
            let parts: Vec<String> =
                keys.iter().map(|k| format!("{}:{}", serde_json::to_string(k).unwrap(), canonical_json(&m[*k]))).collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(canonical_json).collect::<Vec<_>>().join(",")),
        // Models sometimes send numbers as strings and vice versa; leave scalars as-is.
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(d: &mut RepetitionDetector, text: &str, chunk: usize) -> Option<RepetitionHit> {
        let chars: Vec<char> = text.chars().collect();
        for c in chars.chunks(chunk) {
            if let Some(h) = d.push(&c.iter().collect::<String>()) {
                return Some(h);
            }
        }
        None
    }

    #[test]
    fn token_loop_is_caught() {
        let mut d = RepetitionDetector::new(RepetitionConfig::default(), false);
        let text = "Sure. ".to_string() + &"I will check the file and then report back to you now ".repeat(20);
        let hit = feed(&mut d, &text, 3).expect("loop should trip");
        assert_eq!(hit.kind, "loop");
    }

    #[test]
    fn restating_the_user_wants_is_caught_in_thinking() {
        let mut d = RepetitionDetector::new(RepetitionConfig::default(), true);
        let variants = [
            "The user wants a summary of the file.",
            "The user wants me to be concise about it.",
            "The user wants the answer in English, probably.",
            "The user wants to know what the code does overall.",
            "The user wants a short reply, I think.",
            "The user wants me to explain the parser module.",
            "The user wants details on the classes involved.",
            "The user wants an overview of the whole thing here.",
        ];
        let text = variants.join(" Let me think about this more carefully now. ");
        let hit = feed(&mut d, &text, 5).expect("restating should trip");
        assert!(hit.kind == "opening" || hit.kind == "sentence", "{hit:?}");
    }

    #[test]
    fn same_sentence_repeated_is_caught() {
        let mut d = RepetitionDetector::new(RepetitionConfig::default(), false);
        let text = "Let me verify the configuration values again. Hmm. ".repeat(6);
        let hit = feed(&mut d, &text, 7).expect("sentence repeat should trip");
        assert!(hit.kind == "sentence" || hit.kind == "loop");
    }

    #[test]
    fn normal_prose_and_code_pass() {
        let mut d = RepetitionDetector::new(RepetitionConfig::default(), false);
        // Real code with plenty of local repetition, as a fenced block in an answer.
        let code = format!("Here is the module:\n\n```rust\n{}\n```\nThat is all.", include_str!("guard.rs"));
        assert_eq!(feed(&mut d, &code, 4), None);
        let mut d = RepetitionDetector::new(RepetitionConfig::default(), false);
        let story = "The keeper climbed the stairs. The light turned slowly above the bay. \
            He wrote in the log, as he had every night for forty years. The wind rose. \
            Somewhere below, a boat's bell answered the fog horn. He smiled and lit his pipe.";
        assert_eq!(feed(&mut d, story, 3), None);
    }

    #[test]
    fn short_repeated_lines_do_not_trip() {
        let mut d = RepetitionDetector::new(RepetitionConfig::default(), false);
        let code = "    }\n}\n".repeat(30) + &"return None\n".repeat(10) + &"=".repeat(200) + "\n";
        assert_eq!(feed(&mut d, &code, 2), None);
        let mut d = RepetitionDetector::new(RepetitionConfig::default(), false);
        let zeros = format!("data = [{}]\n", vec!["0"; 64].join(", "));
        assert_eq!(feed(&mut d, &zeros, 5), None);
    }

    #[test]
    fn model_budgets_layer_over_the_mode() {
        let base = Budgets { thinking_tokens: 8192, total_tokens: 16384, tool_calls: 12, wall_seconds: 600 };
        // Nothing set: unchanged.
        assert_eq!(base.for_model(&BudgetOverrides::default()), base);
        // A bigger thinking budget lifts an inherited reply budget to fit one block + an answer.
        let b = base.for_model(&BudgetOverrides { thinking_tokens: Some(65536), ..Default::default() });
        assert_eq!((b.thinking_tokens, b.total_tokens), (65536, 65536 + ANSWER_ROOM));
        // A smaller one leaves the reply budget alone.
        let b = base.for_model(&BudgetOverrides { thinking_tokens: Some(2048), ..Default::default() });
        assert_eq!((b.thinking_tokens, b.total_tokens), (2048, 16384));
        // Unlimited thinking: no reply budget either.
        let b = base.for_model(&BudgetOverrides { thinking_tokens: Some(0), ..Default::default() });
        assert_eq!((b.thinking_tokens, b.total_tokens), (0, 0));
        // A reply budget set on the model is used as is.
        let b = base.for_model(&BudgetOverrides { thinking_tokens: Some(0), total_tokens: Some(100_000), ..Default::default() });
        assert_eq!((b.thinking_tokens, b.total_tokens), (0, 100_000));
        // An app/mode reply budget of 0 (none) stays none.
        let none = Budgets { total_tokens: 0, ..base.clone() };
        assert_eq!(none.for_model(&BudgetOverrides { thinking_tokens: Some(4096), ..Default::default() }).total_tokens, 0);
        // Time limit and tool calls pass through.
        let b = base.for_model(&BudgetOverrides { wall_seconds: Some(0), tool_calls: Some(30), ..Default::default() });
        assert_eq!((b.wall_seconds, b.tool_calls, b.thinking_tokens, b.total_tokens), (0, 30, 8192, 16384));
    }

    #[test]
    fn tool_call_tracker() {
        let mut t = ToolCallTracker::default();
        let a = serde_json::json!({"path": "/x", "n": 1});
        let b = serde_json::json!({"n": 1, "path": "/x"});
        assert!(matches!(t.check("read", &a, 10), ToolCallVerdict::Run));
        assert!(matches!(t.check("read", &b, 10), ToolCallVerdict::Duplicate));
        assert!(matches!(t.check("read", &a, 10), ToolCallVerdict::Stop(StopReason::RepeatedToolCall { .. })));
        let mut t = ToolCallTracker::default();
        for i in 0..3 {
            assert!(matches!(t.check("x", &serde_json::json!(i), 3), ToolCallVerdict::Run));
        }
        assert!(matches!(t.check("x", &serde_json::json!(9), 3), ToolCallVerdict::Stop(StopReason::ToolCallCap { .. })));
    }
}
