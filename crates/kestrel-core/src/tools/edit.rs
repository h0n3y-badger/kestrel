//! `edit_file`: replace an exact piece of text in one file. Prepared like
//! `write_file` (same allowlist, same approval dialog with a diff, same
//! "file changed since the diff was shown" check on commit).
//!
//! Matching, in order: `old_text` exactly as given; in a CRLF file, `old_text`
//! with its `\n` turned into `\r\n`; then whole lines compared without trailing
//! whitespace, then without indentation (when the indentation is off by one
//! consistent prefix, `new_text` is re-indented the same way). The tolerant
//! passes are only used when they find exactly one place. Errors are written
//! for a small model to recover from: they say what to do next.

use super::fs::{self, PendingWrite};
use super::policy::Policy;
use anyhow::{Result, bail};
use std::fmt::Write as _;
use std::path::Path;

const MAX_EDIT_BYTES: usize = 8 * 1024 * 1024;
/// Line numbers listed in a "matches N places" error.
const MAX_LISTED: usize = 10;

/// Find `old_text` in the file at `raw` (relative paths resolve against `cwd`)
/// and prepare the write that replaces it with `new_text`.
pub fn prepare_edit(policy: &Policy, raw: &str, cwd: &Path, old_text: &str, new_text: &str, replace_all: bool) -> Result<PendingWrite> {
    if old_text == new_text {
        bail!("old_text and new_text are identical, so there is nothing to change");
    }
    // The write_file checks (denylist, write allowlist) come first: no point
    // getting old_text right for a file that can't be written.
    let path = policy.check_write(raw, cwd)?;
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("{} does not exist; edit_file only changes existing files (use write_file to create one)", path.display())
        }
        Err(e) => bail!("can't read {}: {e}", path.display()),
    };
    if bytes.len() > MAX_EDIT_BYTES {
        bail!("{} is too large for edit_file ({} bytes, max {MAX_EDIT_BYTES})", path.display(), bytes.len());
    }
    if fs::is_binary(&bytes) {
        bail!("refusing to edit binary file {}", path.display());
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        bail!("{} is not valid UTF-8 text; edit_file can't change it safely", path.display());
    };
    let name = path.display().to_string();
    let new_content = if old_text.trim().is_empty() {
        // Empty old_text: add new_text at the end (what models mean by it;
        // the approval diff shows exactly that).
        let crlf = uses_crlf(text);
        let nl = if crlf { "\r\n" } else { "\n" };
        let sep = if text.is_empty() || text.ends_with('\n') { "" } else { nl };
        let mut add = with_line_endings(new_text.trim_start_matches(['\r', '\n']), crlf);
        if !add.ends_with(nl) {
            add.push_str(nl);
        }
        format!("{text}{sep}{add}")
    } else {
        match apply_edit(text, old_text, new_text, replace_all, &name) {
            Ok(c) => c,
            // Small models often copy read_file's line numbers ("00008| def f():")
            // into old_text and new_text. If every line has one and the text
            // without them matches, that is what was meant.
            Err(e) => match strip_line_numbers(old_text) {
                Some(old) => {
                    let new = strip_line_numbers(new_text).unwrap_or_else(|| new_text.to_string());
                    apply_edit(text, &old, &new, replace_all, &name).map_err(|_| e)?
                }
                None => return Err(e),
            },
        }
    };
    if new_content == text {
        bail!("the edit would leave {} unchanged", path.display());
    }
    // Hash of exactly the bytes the edit was made from: if the file changes
    // before the user approves, the commit is refused.
    fs::pending_write(path, Some(&bytes), &new_content)
}

/// The edited text, or an error the model can act on.
fn apply_edit(text: &str, old: &str, new: &str, replace_all: bool, name: &str) -> Result<String> {
    let crlf = uses_crlf(text);
    let new = with_line_endings(new, crlf);

    let mut needles = vec![old.to_string()];
    if crlf {
        let converted = with_line_endings(old, true);
        if converted != old {
            needles.push(converted);
        }
    }
    for needle in &needles {
        let starts: Vec<usize> = text.match_indices(needle.as_str()).map(|(i, _)| i).collect();
        match starts.len() {
            0 => continue,
            1 => return Ok(text.replacen(needle.as_str(), &new, 1)),
            _ if replace_all => return Ok(text.replace(needle.as_str(), &new)),
            n => bail!(
                "old_text matches {n} places in {name} ({}). Include more surrounding lines in old_text so it matches \
                 exactly one place, or set replace_all to true to change all {n}.",
                list_lines(&line_numbers(text, &starts))
            ),
        }
    }

    let lines = split_lines(text);
    let old_lf = old.replace("\r\n", "\n");
    if !old_lf.trim().is_empty() {
        for level in [Level::TrailingSpace, Level::Indent] {
            let hits = fuzzy_hits(text, &lines, &old_lf, level);
            match hits.len() {
                0 => continue,
                1 => {
                    let h = &hits[0];
                    let new_lf = with_line_endings(&new, false);
                    let replacement = with_line_endings(&h.shift.apply(&new_lf), crlf);
                    return Ok(format!("{}{}{}", &text[..h.start], replacement, &text[h.end..]));
                }
                n => {
                    let at: Vec<usize> = hits.iter().map(|h| h.line).collect();
                    bail!(
                        "old_text was not found exactly in {name}; ignoring whitespace it matches {n} places ({}). \
                         Use read_file and copy old_text exactly, with enough surrounding lines to match one place.",
                        list_lines(&at)
                    );
                }
            }
        }
    }
    Err(not_found(&lines, text, &old_lf, name))
}

fn uses_crlf(text: &str) -> bool {
    let crlf = text.matches("\r\n").count();
    crlf > 0 && crlf * 2 >= text.matches('\n').count()
}

fn with_line_endings(s: &str, crlf: bool) -> String {
    let lf = s.replace("\r\n", "\n");
    if crlf { lf.replace('\n', "\r\n") } else { lf }
}

/// 1-based line numbers of byte offsets (sorted ascending).
fn line_numbers(text: &str, starts: &[usize]) -> Vec<usize> {
    let (mut line, mut from) = (1, 0);
    starts
        .iter()
        .map(|&s| {
            line += text[from..s].matches('\n').count();
            from = s;
            line
        })
        .collect()
}

fn list_lines(lines: &[usize]) -> String {
    let shown: Vec<String> = lines.iter().take(MAX_LISTED).map(|n| n.to_string()).collect();
    let more = if lines.len() > MAX_LISTED { format!(", … {} more", lines.len() - MAX_LISTED) } else { String::new() };
    format!("line{} {}{more}", if lines.len() == 1 { "" } else { "s" }, shown.join(", "))
}

/// One line of the file: `start..end` is its text without the line ending,
/// `next` is where the following line starts.
struct Line {
    start: usize,
    end: usize,
    next: usize,
}

fn split_lines(text: &str) -> Vec<Line> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, _) in text.match_indices('\n') {
        let end = if i > start && text.as_bytes()[i - 1] == b'\r' { i - 1 } else { i };
        out.push(Line { start, end, next: i + 1 });
        start = i + 1;
    }
    if start < text.len() {
        out.push(Line { start, end: text.len(), next: text.len() });
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Level {
    /// Lines equal once trailing whitespace is removed.
    TrailingSpace,
    /// Lines equal once all surrounding whitespace is removed, and the file's
    /// indentation differs from old_text's by one consistent prefix.
    Indent,
}

/// How new_text must be re-indented to fit where an indentation-tolerant match was found.
#[derive(Clone, PartialEq, Debug)]
enum Shift {
    None,
    /// The file is indented by this much more than old_text.
    Add(String),
    /// The file is indented by this much less than old_text.
    Remove(String),
}

impl Shift {
    fn between(file_indent: &str, old_indent: &str) -> Option<Shift> {
        if file_indent == old_indent {
            Some(Shift::None)
        } else if let Some(p) = file_indent.strip_suffix(old_indent) {
            Some(Shift::Add(p.to_string()))
        } else {
            old_indent.strip_suffix(file_indent).map(|p| Shift::Remove(p.to_string()))
        }
    }

    fn apply(&self, s: &str) -> String {
        match self {
            Shift::None => s.to_string(),
            Shift::Add(p) => s.split('\n').map(|l| if l.trim().is_empty() { l.to_string() } else { format!("{p}{l}") }).collect::<Vec<_>>().join("\n"),
            Shift::Remove(p) => s.split('\n').map(|l| l.strip_prefix(p.as_str()).unwrap_or(l)).collect::<Vec<_>>().join("\n"),
        }
    }
}

struct Hit {
    /// 1-based line number of the first matched line.
    line: usize,
    start: usize,
    end: usize,
    shift: Shift,
}

fn indent_of(s: &str) -> &str {
    &s[..s.len() - s.trim_start().len()]
}

/// Whole-line, whitespace-tolerant matches of `old` (LF line endings).
fn fuzzy_hits(text: &str, lines: &[Line], old: &str, level: Level) -> Vec<Hit> {
    // A trailing newline in old_text means the match includes the last line's ending.
    let (body, with_eol) = match old.strip_suffix('\n') {
        Some(b) => (b, true),
        None => (old, false),
    };
    let want: Vec<&str> = body.split('\n').collect();
    let k = want.len();
    let mut hits = Vec::new();
    if k == 0 || k > lines.len() {
        return hits;
    }
    'window: for i in 0..=lines.len() - k {
        let mut shift: Option<Shift> = None;
        for (j, w) in want.iter().enumerate() {
            let have = &text[lines[i + j].start..lines[i + j].end];
            match level {
                Level::TrailingSpace => {
                    if have.trim_end() != w.trim_end() {
                        continue 'window;
                    }
                }
                Level::Indent => {
                    if have.trim() != w.trim() {
                        continue 'window;
                    }
                    if w.trim().is_empty() {
                        continue;
                    }
                    let Some(s) = Shift::between(indent_of(have), indent_of(w)) else { continue 'window };
                    match &shift {
                        None => shift = Some(s),
                        Some(prev) if *prev == s => {}
                        Some(_) => continue 'window,
                    }
                }
            }
        }
        let last = &lines[i + k - 1];
        hits.push(Hit { line: i + 1, start: lines[i].start, end: if with_eol { last.next } else { last.end }, shift: shift.unwrap_or(Shift::None) });
    }
    hits
}

/// `s` without read_file's line-number prefixes ("00012| text" → "text"), if
/// every non-blank line has one (a bare number is a blank line). None otherwise.
fn strip_line_numbers(s: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut seen = false;
    for line in s.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let bare = line.trim().trim_end_matches('|');
        if let Some((_, text)) = fs::split_numbered(line) {
            seen = true;
            out.push(text.to_string());
        } else if bare.is_empty() || bare.chars().all(|c| c.is_ascii_digit()) {
            out.push(String::new());
        } else {
            return None;
        }
    }
    seen.then(|| out.join("\n"))
}

/// The "not found" error: the most similar lines of the file, and what to do.
fn not_found(lines: &[Line], text: &str, old: &str, name: &str) -> anyhow::Error {
    let mut msg = format!("old_text was not found in {name}.");
    let old_lines: Vec<&str> = old.lines().filter(|l| !l.trim().is_empty()).collect();
    if !old_lines.is_empty() && old_lines.iter().all(|l| fs::split_numbered(l).is_some()) {
        msg.push_str(" It looks like it includes the line numbers that read_file shows (like \"00012| \"); old_text must be the file's text only.");
    }
    let similar = similar_lines(lines, text, &old_lines);
    if similar.is_empty() {
        msg.push_str(" No similar lines were found; the file may have changed since you read it.\n");
    } else {
        msg.push_str(" The most similar lines in the file are:\n");
        for (n, l) in similar {
            let l: String = l.trim_end().chars().take(200).collect();
            let _ = writeln!(msg, "{}", fs::numbered(n, &l));
        }
    }
    msg.push_str("Use read_file to see the current text, then copy old_text from it exactly (same indentation and punctuation, without line numbers).");
    anyhow::anyhow!(msg)
}

/// Up to three file lines most similar to any line of old_text (character-bigram Dice score).
fn similar_lines<'a>(lines: &[Line], text: &'a str, old_lines: &[&str]) -> Vec<(usize, &'a str)> {
    let wanted: Vec<Vec<(char, char)>> = old_lines.iter().take(8).map(|l| bigrams(l.trim())).collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(f64, usize, &str)> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let have = &text[l.start..l.end];
        if have.trim().is_empty() {
            continue;
        }
        let b = bigrams(have.trim());
        let score = wanted.iter().map(|w| dice(&b, w)).fold(0.0, f64::max);
        if score >= 0.5 {
            scored.push((score, i + 1, have));
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.truncate(3);
    scored.sort_by_key(|s| s.1);
    scored.into_iter().map(|(_, n, l)| (n, l)).collect()
}

fn bigrams(s: &str) -> Vec<(char, char)> {
    let cs: Vec<char> = s.chars().collect();
    let mut v: Vec<(char, char)> = cs.windows(2).map(|w| (w[0], w[1])).collect();
    if v.is_empty()
        && let Some(&c) = cs.first()
    {
        v.push((c, '\0'));
    }
    v.sort_unstable();
    v
}

/// 2·|A∩B| / (|A|+|B|) over sorted bigram multisets.
fn dice(a: &[(char, char)], b: &[(char, char)]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (mut i, mut j, mut common) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Equal => {
                common += 1;
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    2.0 * common as f64 / (a.len() + b.len()) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::fs::commit_write;
    use crate::tools::policy::PolicyConfig;

    struct Env {
        _t: tempfile::TempDir,
        home: std::path::PathBuf,
        p: Policy,
    }

    fn env() -> Env {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join("work")).unwrap();
        std::fs::create_dir_all(home.join("docs")).unwrap();
        let cfg = PolicyConfig { write_allow: vec!["~/work".into()], ..Default::default() };
        let p = Policy::with_home(&cfg, home.clone()).unwrap();
        Env { _t: t, home, p }
    }

    impl Env {
        fn file(&self, rel: &str, content: &str) {
            std::fs::write(self.home.join(rel), content).unwrap();
        }
        fn read(&self, rel: &str) -> String {
            std::fs::read_to_string(self.home.join(rel)).unwrap()
        }
        fn edit(&self, rel: &str, old: &str, new: &str, all: bool) -> Result<String> {
            let w = prepare_edit(&self.p, rel, &self.home, old, new, all)?;
            commit_write(&self.p, &w)?;
            Ok(self.read(rel))
        }
        fn err(&self, rel: &str, old: &str, new: &str, all: bool) -> String {
            prepare_edit(&self.p, rel, &self.home, old, new, all).expect_err("edit should fail").to_string()
        }
    }

    #[test]
    fn exact_match_and_diff() {
        let e = env();
        e.file("work/a.rs", "fn a() {\n    1\n}\n");
        let w = prepare_edit(&e.p, "~/work/a.rs", &e.home, "    1", "    2", false).unwrap();
        assert!(w.existed && w.diff.contains("-    1") && w.diff.contains("+    2"), "{}", w.diff);
        commit_write(&e.p, &w).unwrap();
        assert_eq!(e.read("work/a.rs"), "fn a() {\n    2\n}\n");
        // Relative to cwd, deleting text.
        assert_eq!(e.edit("work/a.rs", "fn a() {\n", "", false).unwrap(), "    2\n}\n");
    }

    #[test]
    fn whitespace_tolerant_match() {
        let e = env();
        // Model dropped the indentation: re-indented to fit.
        e.file("work/m.rs", "fn main() {\n    if x {\n        let a = 1;\n        let b = 2;\n    }\n}\n");
        let out = e.edit("work/m.rs", "let a = 1;\nlet b = 2;", "let a = 10;\nlet b = 20;\nlet c = 30;", false).unwrap();
        assert_eq!(out, "fn main() {\n    if x {\n        let a = 10;\n        let b = 20;\n        let c = 30;\n    }\n}\n");
        // Model over-indented: the extra prefix is removed from new_text too.
        let out = e.edit("work/m.rs", "            let a = 10;\n            let b = 20;\n", "            let ab = 30;\n", false).unwrap();
        assert_eq!(out, "fn main() {\n    if x {\n        let ab = 30;\n        let c = 30;\n    }\n}\n");
        // Trailing whitespace in the file.
        e.file("work/t.txt", "alpha  \nbeta\t\ngamma\n");
        assert_eq!(e.edit("work/t.txt", "alpha\nbeta", "ALPHA\nBETA", false).unwrap(), "ALPHA\nBETA\ngamma\n");
        // Ambiguous even with whitespace ignored: refused, with line numbers.
        e.file("work/d.txt", "  x = 1;\n\n    x = 1;\n");
        let err = e.err("work/d.txt", "x = 1;  \n", "x = 2;\n", false);
        assert!(err.contains("ignoring whitespace it matches 2 places (lines 1, 3)"), "{err}");
        // Inconsistent indentation is not a match.
        e.file("work/i.py", "def f():\n    a = 1\n        b = 2\n");
        let err = e.err("work/i.py", "a = 1\nb = 2", "a = 3\nb = 4", false);
        assert!(err.contains("was not found"), "{err}");
    }

    #[test]
    fn line_numbers_copied_from_read_file_are_dropped() {
        let e = env();
        e.file("work/s.py", "def mean(xs):\n    return sum(xs) / len(xs)\n\n\ndef var(xs):\n    return 1 - 1\n");
        // Both sides numbered, a blank line as a bare number: what qwen3:8b sends.
        let out = e
            .edit("work/s.py", "    5  def var(xs):\n    6      return 1 - 1\n", "    5  def var(xs):\n    6      return 0\n", false)
            .unwrap();
        assert_eq!(out, "def mean(xs):\n    return sum(xs) / len(xs)\n\n\ndef var(xs):\n    return 0\n");
        let out = e.edit("work/s.py", "    1  def mean(xs):\n    2      return sum(xs) / len(xs)\n    3\n", "def mean(xs):\n    return 1\n\n", false).unwrap();
        assert!(out.starts_with("def mean(xs):\n    return 1\n\n\ndef var"), "{out}");
        assert_eq!(strip_line_numbers("plain text\n   3  x"), None);
        // The current read_file format, blank line as "00002|".
        assert_eq!(strip_line_numbers("00001| a\n00002|\n00003|     b\n").as_deref(), Some("a\n\n    b\n"));
    }

    #[test]
    fn not_found_shows_similar_lines() {
        let e = env();
        e.file("work/p.py", "import os\n\ndef total(price, qty):\n    total = price * qty\n    return total\n");
        let err = e.err("work/p.py", "total = price * quantity", "total = price * quantity * 2", false);
        assert!(err.starts_with("old_text was not found in "), "{err}");
        assert!(err.contains("00004|     total = price * qty"), "{err}");
        assert!(!err.contains("import os"), "{err}");
        assert!(err.contains("Use read_file"), "{err}");
        // Line-number prefixes copied from read_file are called out (when the
        // text without them doesn't match either).
        let err = e.err("work/p.py", "    4      total = price * quantity", "x", false);
        assert!(err.contains("line numbers that read_file shows"), "{err}");
        let err = e.err("work/p.py", "nothing like this at all", "x", false);
        assert!(err.contains("No similar lines"), "{err}");
    }

    #[test]
    fn multiple_matches_and_replace_all() {
        let e = env();
        e.file("work/c.txt", "x = 1\ny = 2\nx = 1\nz = 3\nx = 1\n");
        let err = e.err("work/c.txt", "x = 1", "x = 9", false);
        assert!(err.contains("matches 3 places") && err.contains("lines 1, 3, 5") && err.contains("replace_all"), "{err}");
        assert_eq!(e.read("work/c.txt"), "x = 1\ny = 2\nx = 1\nz = 3\nx = 1\n");
        // More context picks one.
        assert_eq!(e.edit("work/c.txt", "x = 1\nz", "x = 5\nz", false).unwrap(), "x = 1\ny = 2\nx = 5\nz = 3\nx = 1\n");
        assert_eq!(e.edit("work/c.txt", "x = 1", "x = 9", true).unwrap(), "x = 9\ny = 2\nx = 5\nz = 3\nx = 9\n");
    }

    #[test]
    fn crlf_files_keep_their_line_endings() {
        let e = env();
        e.file("work/w.txt", "a\r\nb\r\nc\r\n");
        assert_eq!(e.edit("work/w.txt", "a\nb", "A\nB\nB2", false).unwrap(), "A\r\nB\r\nB2\r\nc\r\n");
        // Given with \r\n too.
        assert_eq!(e.edit("work/w.txt", "B2\r\nc", "C", false).unwrap(), "A\r\nB\r\nC\r\n");
        // Whitespace-tolerant pass on a CRLF file.
        e.file("work/x.txt", "  one\r\n  two\r\nthree\r\n");
        assert_eq!(e.edit("work/x.txt", "one\ntwo\n", "uno\ndos\n", false).unwrap(), "  uno\r\n  dos\r\nthree\r\n");
        // LF file: new_text's \r\n becomes \n.
        e.file("work/l.txt", "a\nb\n");
        assert_eq!(e.edit("work/l.txt", "a\n", "x\r\ny\r\n", false).unwrap(), "x\ny\nb\n");
    }

    #[test]
    fn refusals() {
        let e = env();
        e.file("docs/plan.txt", "original\n");
        let err = e.err("~/docs/plan.txt", "original", "pwned", false);
        assert!(err.contains("outside the write allowlist"), "{err}");
        assert_eq!(e.read("docs/plan.txt"), "original\n");
        e.file("work/.env", "TOKEN=1\n");
        assert!(e.err("work/.env", "TOKEN=1", "TOKEN=2", false).contains("denylist"));
        assert!(e.err("work/missing.txt", "a", "b", false).contains("does not exist"));
        e.file("work/ok.txt", "a\n");
        // Empty old_text appends (with the missing newline added).
        e.file("work/app.txt", "a");
        assert_eq!(e.edit("work/app.txt", "", "b", false).unwrap(), "a\nb\n");
        assert!(e.err("work/ok.txt", "", "", false).contains("identical"));
        assert!(e.err("work/ok.txt", "a", "a", false).contains("identical"));
        std::fs::write(e.home.join("work/bin.dat"), b"a\0b").unwrap();
        assert!(e.err("work/bin.dat", "a", "b", false).contains("binary"));
        // The file changed after the diff was made: the commit is refused.
        let w = prepare_edit(&e.p, "work/ok.txt", &e.home, "a", "b", false).unwrap();
        e.file("work/ok.txt", "a\nchanged meanwhile\n");
        assert!(commit_write(&e.p, &w).is_err());
        assert_eq!(e.read("work/ok.txt"), "a\nchanged meanwhile\n");
    }
}
