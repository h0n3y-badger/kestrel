//! HTML to readable text: the main content of a page as light Markdown (headings,
//! lists, code blocks, table rows), without navigation, scripts, forms or cookie
//! banners. Tuned for feeding a model, not for perfect fidelity.

use scraper::{ElementRef, Html, Node, Selector};
use std::sync::LazyLock;

pub struct Extracted {
    pub title: String,
    pub text: String,
    /// (link text, absolute URL), in page order, de-duplicated.
    pub links: Vec<(String, String)>,
    /// The HTML was cut short before parsing (nested too deeply).
    pub truncated: bool,
}

const SKIP: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "canvas", "iframe", "object", "embed", "form", "button", "select",
    "input", "textarea", "dialog", "nav", "aside", "head", "video", "audio", "picture", "map",
];

/// Class/id words that mark boilerplate blocks.
const JUNK: &[&str] = &[
    "cookie", "cookies", "consent", "gdpr", "advert", "advertisement", "ads", "ad-slot", "sidebar", "newsletter", "subscribe",
    "share", "sharing", "social", "breadcrumb", "breadcrumbs", "skip-link", "visually-hidden", "sr-only", "popup", "modal",
    "related-posts", "promo",
];

fn is_junk(el: &scraper::node::Element) -> bool {
    if el.attr("hidden").is_some() || el.attr("aria-hidden") == Some("true") {
        return true;
    }
    if matches!(el.attr("role"), Some("navigation" | "banner" | "contentinfo" | "complementary" | "search" | "dialog")) {
        return true;
    }
    if el.attr("style").is_some_and(|s| s.replace(' ', "").contains("display:none")) {
        return true;
    }
    let words = el.attr("class").unwrap_or("").split_whitespace().chain(el.attr("id"));
    words.into_iter().any(junk_word)
}

/// `w` is a JUNK word, or starts with "word-" / ends with "-word" (ASCII case-insensitive).
fn junk_word(w: &str) -> bool {
    let b = w.as_bytes();
    JUNK.iter().any(|j| {
        let j = j.as_bytes();
        let n = j.len();
        if b.len() == n {
            return b.eq_ignore_ascii_case(j);
        }
        b.len() > n
            && ((b[n] == b'-' && b[..n].eq_ignore_ascii_case(j)) || (b[b.len() - n - 1] == b'-' && b[b.len() - n..].eq_ignore_ascii_case(j)))
    })
}

struct Out {
    s: String,
    links: Vec<(String, String)>,
    base: Option<url::Url>,
    with_links: bool,
    /// Current element nesting, to flatten hostile deeply nested pages instead of
    /// overflowing the stack.
    depth: usize,
}

impl Out {
    /// Ensure the text ends with at least `n` newlines (no leading blank lines).
    fn nl(&mut self, n: usize) {
        if self.s.is_empty() {
            return;
        }
        while self.s.ends_with(' ') {
            self.s.pop();
        }
        let have = self.s.chars().rev().take_while(|c| *c == '\n').count();
        for _ in have..n {
            self.s.push('\n');
        }
    }

    fn text(&mut self, t: &str) {
        let mut first = true;
        for w in t.split_whitespace() {
            let need_space = !self.s.is_empty() && !self.s.ends_with(['\n', ' ', '(', '[']) && (!first || t.starts_with(char::is_whitespace));
            if need_space {
                self.s.push(' ');
            }
            self.s.push_str(w);
            first = false;
        }
        if t.ends_with(char::is_whitespace) && !t.trim().is_empty() && !self.s.ends_with(['\n', ' ']) {
            self.s.push(' ');
        }
    }
}

/// Deeper than this, an element's text is taken flat (no Markdown structure).
/// Real pages stay far below it; a 4 MB page of nested tags would otherwise
/// recurse deep enough to overflow a 2 MiB async worker stack and abort the app.
const MAX_DEPTH: usize = 200;

fn walk(el: ElementRef, o: &mut Out, in_pre: bool, header_ok: bool) {
    if o.depth >= MAX_DEPTH {
        o.text(&el.text().collect::<String>());
        return;
    }
    o.depth += 1;
    walk_children(el, o, in_pre, header_ok);
    o.depth -= 1;
}

fn walk_children(el: ElementRef, o: &mut Out, in_pre: bool, header_ok: bool) {
    for child in el.children() {
        match child.value() {
            Node::Text(t) => {
                if in_pre {
                    o.s.push_str(t);
                } else {
                    o.text(t);
                }
            }
            Node::Element(e) => {
                let name = e.name();
                if SKIP.contains(&name) || is_junk(e) || (!header_ok && (name == "header" || name == "footer")) {
                    continue;
                }
                let Some(c) = ElementRef::wrap(child) else { continue };
                match name {
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        o.nl(2);
                        let level = name[1..].parse::<usize>().unwrap_or(2);
                        o.s.push_str(&"#".repeat(level));
                        o.s.push(' ');
                        walk(c, o, false, header_ok);
                        o.nl(2);
                    }
                    "p" | "div" | "section" | "article" | "main" | "blockquote" | "figure" | "figcaption" | "dl" | "details" | "summary" | "address" | "table" | "header" | "footer" => {
                        o.nl(if matches!(name, "div" | "section") { 1 } else { 2 });
                        if name == "blockquote" {
                            o.s.push_str("> ");
                        }
                        walk(c, o, in_pre, header_ok);
                        o.nl(if matches!(name, "div" | "section") { 1 } else { 2 });
                    }
                    "ul" | "ol" => {
                        o.nl(1);
                        let mut i = 0;
                        for li in c.children().filter_map(ElementRef::wrap).filter(|x| x.value().name() == "li") {
                            i += 1;
                            o.nl(1);
                            o.s.push_str(&if name == "ol" { format!("{i}. ") } else { "- ".into() });
                            walk(li, o, false, header_ok);
                        }
                        o.nl(2);
                    }
                    "li" | "dt" | "dd" => {
                        o.nl(1);
                        walk(c, o, false, header_ok);
                        o.nl(1);
                    }
                    "tr" => {
                        o.nl(1);
                        let cells: Vec<String> = c
                            .children()
                            .filter_map(ElementRef::wrap)
                            .filter(|x| matches!(x.value().name(), "td" | "th"))
                            .map(|cell| {
                                let mut sub = Out { s: String::new(), links: Vec::new(), base: o.base.clone(), with_links: false, depth: o.depth };
                                walk(cell, &mut sub, false, header_ok);
                                sub.s.split_whitespace().collect::<Vec<_>>().join(" ")
                            })
                            .collect();
                        o.s.push_str(&format!("| {} |", cells.join(" | ")));
                        o.nl(1);
                    }
                    "pre" => {
                        o.nl(2);
                        o.s.push_str("```\n");
                        let t: String = c.text().collect();
                        o.s.push_str(t.trim_end());
                        o.s.push_str("\n```");
                        o.nl(2);
                    }
                    "code" if !in_pre => {
                        o.text(" ");
                        o.s.push('`');
                        o.s.push_str(&c.text().collect::<String>().split_whitespace().collect::<Vec<_>>().join(" "));
                        o.s.push('`');
                    }
                    "br" => o.s.push('\n'),
                    "hr" => {
                        o.nl(2);
                        o.s.push_str("---");
                        o.nl(2);
                    }
                    "img" => {
                        if let Some(alt) = e.attr("alt").map(str::trim).filter(|a| a.len() > 3) {
                            o.text(&format!(" [image: {alt}] "));
                        }
                    }
                    "a" => {
                        walk(c, o, in_pre, header_ok);
                        if o.with_links
                            && let Some(href) = e.attr("href")
                            && let Some(abs) = o.base.as_ref().and_then(|b| b.join(href).ok()).or_else(|| url::Url::parse(href).ok())
                            && matches!(abs.scheme(), "http" | "https")
                        {
                            let mut abs = abs;
                            abs.set_fragment(None);
                            let t = c.text().collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ");
                            let href = abs.to_string();
                            if !t.is_empty() && o.links.len() < 60 && !o.links.iter().any(|(_, h)| *h == href) {
                                o.links.push((t.chars().take(80).collect(), href));
                            }
                        }
                    }
                    _ => walk(c, o, in_pre || name == "pre", header_ok),
                }
            }
            _ => {}
        }
    }
}

/// Deepest element nesting `extract` will hand to the HTML parser. html5ever
/// does work proportional to the open-element stack for each tag, so a page
/// of 100k nested divs takes seconds and a few MB of them minutes (and a
/// timeout around the parse can't stop it).
pub const MAX_NESTING: usize = 3000;
/// Total parser work allowed: the sum, over opening tags, of the nesting depth
/// at that tag. Real pages stay below a few million.
const MAX_NESTING_WORK: u64 = 40_000_000;

/// Elements that never stay open (void) or whose end tag is optional and
/// implied by a sibling: they don't count towards the depth.
const NO_NEST: &[&[u8]] = &[
    b"area", b"base", b"br", b"col", b"embed", b"hr", b"img", b"input", b"link", b"meta", b"param", b"source", b"track", b"wbr",
    b"keygen", b"basefont", b"bgsound", b"frame", b"p", b"li", b"dt", b"dd", b"option", b"optgroup", b"tr", b"td", b"th",
    b"thead", b"tbody", b"tfoot", b"rp", b"rt", b"rb", b"rtc", b"colgroup", b"html", b"head", b"body",
];

/// Elements whose content is raw text up to the matching end tag.
const RAW_TEXT: &[&[u8]] = &[b"script", b"style", b"textarea", b"title", b"xmp", b"iframe", b"noembed", b"noframes", b"noscript"];

fn find(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    hay.get(from..)?.windows(needle.len()).position(|w| w.eq_ignore_ascii_case(needle)).map(|p| p + from)
}

/// How many leading bytes of `html` are safe to parse: a cheap, approximate
/// scan that counts opening against closing tags and stops before the tag that
/// would push the nesting past [`MAX_NESTING`] (or the total work past a
/// budget). Returns `html.len()` for ordinary pages. The cut is always at a
/// `<`, so on a char boundary.
pub fn nesting_safe_len(html: &str) -> usize {
    let b = html.as_bytes();
    let mut i = 0;
    let mut depth = 0usize;
    let mut work = 0u64;
    // Depth at which an <svg>/<math> opened: inside, `<x/>` really self-closes.
    let mut foreign: Option<usize> = None;
    while let Some(off) = b[i..].iter().position(|&c| c == b'<') {
        let start = i + off;
        let rest = &b[start + 1..];
        if rest.starts_with(b"!--") {
            i = find(b, start + 4, b"-->").map_or(b.len(), |e| e + 3);
            continue;
        }
        if matches!(rest.first(), Some(b'!' | b'?')) {
            i = find(b, start + 1, b">").map_or(b.len(), |e| e + 1);
            continue;
        }
        let closing = rest.first() == Some(&b'/');
        let ns = start + 1 + closing as usize;
        let ne = ns + b[ns..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == b'-' || **c == b':').count();
        if ne == ns || !b[ns].is_ascii_alphabetic() {
            i = start + 1; // a literal '<'
            continue;
        }
        let name = &b[ns..ne];
        // End of the tag, skipping quoted attribute values.
        let mut j = ne;
        let mut quote = 0u8;
        while j < b.len() {
            let c = b[j];
            if quote != 0 {
                if c == quote {
                    quote = 0;
                }
            } else if c == b'"' || c == b'\'' {
                quote = c;
            } else if c == b'>' {
                break;
            }
            j += 1;
        }
        let gt = j.min(b.len());
        let self_closing = gt > ne && b[gt - 1] == b'/';
        let counted = !NO_NEST.iter().any(|n| name.eq_ignore_ascii_case(n));
        if closing {
            if counted {
                depth = depth.saturating_sub(1);
                if foreign.is_some_and(|f| depth <= f) {
                    foreign = None;
                }
            }
        } else if counted && !(self_closing && foreign.is_some()) {
            if foreign.is_none() && (name.eq_ignore_ascii_case(b"svg") || name.eq_ignore_ascii_case(b"math")) {
                foreign = Some(depth);
            }
            depth += 1;
            work += depth as u64;
            if depth > MAX_NESTING || work > MAX_NESTING_WORK {
                return start;
            }
        }
        if name.eq_ignore_ascii_case(b"plaintext") && !closing {
            return b.len();
        }
        i = (gt + 1).min(b.len());
        if !closing && RAW_TEXT.iter().any(|n| name.eq_ignore_ascii_case(n)) {
            let mut end = Vec::with_capacity(name.len() + 2);
            end.extend_from_slice(b"</");
            end.extend_from_slice(name);
            i = find(b, i, &end).unwrap_or(b.len());
        }
        if i >= b.len() {
            break;
        }
    }
    b.len()
}

/// `Html::parse_document` on the part of `html` that is safe to parse (see
/// [`nesting_safe_len`]); for result pages and anything else untrusted.
pub fn parse_document(html: &str) -> Html {
    Html::parse_document(&html[..nesting_safe_len(html)])
}

fn text_len(el: ElementRef) -> usize {
    el.text().map(|t| t.trim().len()).sum()
}

pub fn extract(html: &str, base: Option<&url::Url>, with_links: bool) -> Extracted {
    static TITLE: LazyLock<Selector> = LazyLock::new(|| Selector::parse("title").unwrap());
    static OG: LazyLock<Selector> = LazyLock::new(|| Selector::parse(r#"meta[property="og:title"]"#).unwrap());
    static BODY: LazyLock<Selector> = LazyLock::new(|| Selector::parse("body").unwrap());
    static MAIN: LazyLock<Selector> =
        LazyLock::new(|| Selector::parse(r#"article, main, [role="main"], #content, #main-content, .post-content, .entry-content, #mw-content-text"#).unwrap());
    // Hostile nesting makes html5ever quadratic: parse only the safe prefix.
    let cut = nesting_safe_len(html);
    let truncated = cut < html.len();
    let doc = Html::parse_document(&html[..cut]);
    let title = doc
        .select(&TITLE)
        .next()
        .map(|t| t.text().collect::<String>())
        .filter(|t| !t.trim().is_empty())
        .or_else(|| doc.select(&OG).next().and_then(|m| m.value().attr("content")).map(str::to_string))
        .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let root = doc.select(&BODY).next().unwrap_or_else(|| doc.root_element());
    let body_len = text_len(root);
    // The biggest "main content" candidate, if it holds a fair share of the page.
    let main = doc.select(&MAIN).max_by_key(|e| text_len(*e)).filter(|e| {
        let n = text_len(*e);
        n >= 200 && n * 4 >= body_len
    });
    let mut o = Out { s: String::new(), links: Vec::new(), base: base.cloned(), with_links, depth: 0 };
    match main {
        Some(m) => walk(m, &mut o, false, true),
        None => walk(root, &mut o, false, false),
    }
    // Squash blank-line runs and trailing spaces.
    let mut text = String::with_capacity(o.s.len());
    let mut blank = 0;
    for line in o.s.lines() {
        let l = line.trim_end();
        if l.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
            text.push('\n');
        } else {
            blank = 0;
            text.push_str(l);
            text.push('\n');
        }
    }
    let mut text = text.trim().to_string();
    if truncated {
        text.push_str("\n\n[The rest of this page was not read: its HTML is nested too deeply.]");
    }
    Extracted { title, text, links: o.links, truncated }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_content_markdown() {
        let html = r#"<html><head><title> Test  page </title><script>var x=1</script></head><body>
          <nav><a href="/">Home</a> <a href="/about">About</a></nav>
          <div class="cookie-banner">We use cookies</div>
          <article><h1>Big title</h1><p>First <b>bold</b> paragraph with <a href="/docs#x">a link</a>.</p>
            <ul><li>one</li><li>two <code>x = 1</code></li></ul>
            <pre>fn main() {
    println!("hi");
}</pre>
            <table><tr><th>k</th><th>v</th></tr><tr><td>a</td><td>1</td></tr></table>
            <p>Padding text so the article is clearly the main content of this page, long enough to pass the threshold for main content detection here.</p>
          </article>
          <footer>Copyright</footer></body></html>"#;
        let base = url::Url::parse("https://ex.com/a/b").unwrap();
        let e = extract(html, Some(&base), true);
        assert_eq!(e.title, "Test page");
        assert!(e.text.starts_with("# Big title\n\nFirst bold paragraph with a link."), "{}", e.text);
        assert!(e.text.contains("- one\n- two `x = 1`"), "{}", e.text);
        assert!(e.text.contains("```\nfn main() {\n    println!(\"hi\");\n}\n```"), "{}", e.text);
        assert!(e.text.contains("| k | v |\n| a | 1 |"), "{}", e.text);
        assert!(!e.text.contains("cookies") && !e.text.contains("Home") && !e.text.contains("var x") && !e.text.contains("Copyright"));
        assert_eq!(e.links, vec![("a link".to_string(), "https://ex.com/docs".to_string())]);
    }

    #[test]
    fn junk_words() {
        for w in ["cookie", "Cookie-Banner", "site-sidebar", "ADS", "share-buttons", "gdpr"] {
            assert!(junk_word(w), "{w}");
        }
        for w in ["content", "cookies2", "adsense", "shared", "xsidebar", "-", "", "a-ads-b"] {
            assert!(!junk_word(w), "{w}");
        }
    }

    #[test]
    fn deep_nesting_is_cut_before_parsing() {
        let deep = format!("<html><body><p>Intro text.</p>{}x{}</body></html>", "<div>".repeat(200_000), "</div>".repeat(200_000));
        let t = std::time::Instant::now();
        let cut = nesting_safe_len(&deep);
        assert!(cut < deep.len() && cut > 0);
        assert!(deep[cut..].starts_with("<div>"));
        let e = extract(&deep, None, false);
        assert!(e.truncated);
        assert!(e.text.starts_with("Intro text."), "{}", e.text);
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "took {:?}", t.elapsed());
        // Many separate blocks just under the depth cap: the work budget stops them.
        let block = format!("{}{}", "<span>".repeat(MAX_NESTING - 10), "</span>".repeat(MAX_NESTING - 10));
        let wide = block.repeat(300);
        assert!(nesting_safe_len(&wide) < wide.len());
        let t = std::time::Instant::now();
        assert!(extract(&wide, None, false).truncated);
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "took {:?}", t.elapsed());
        // `<div/>` is not self-closing in HTML: it nests.
        assert!(nesting_safe_len(&"<div/>".repeat(10_000)) < 60_000);
    }

    #[test]
    fn ordinary_markup_is_not_cut() {
        let mut page = String::from("<!DOCTYPE html><html><head><title>t</title><script>for(;;){'<div>'.repeat(9)}</script></head><body>");
        for _ in 0..5_000 {
            // Unclosed optional-end and void elements, comments, svg self-closing tags.
            page.push_str("<ul><li>a<li>b</ul><p>text<br><img src='a>b'><!-- <div><div> --><svg><path d='M0'/><g/></svg><table><tr><td>x</table>");
        }
        page.push_str("</body></html>");
        assert_eq!(nesting_safe_len(&page), page.len());
        assert!(!extract(&page, None, false).truncated);
        // A literal '<' and multi-byte text don't confuse it.
        let s = "a < b, é <3 <div>ü</div>";
        assert_eq!(nesting_safe_len(s), s.len());
    }

    #[test]
    fn falls_back_to_body() {
        let e = extract("<body><header>Site</header><p>Just a short page.</p></body>", None, false);
        assert_eq!(e.text, "Just a short page.");
    }
}
