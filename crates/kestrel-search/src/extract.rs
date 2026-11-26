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

fn text_len(el: ElementRef) -> usize {
    el.text().map(|t| t.trim().len()).sum()
}

pub fn extract(html: &str, base: Option<&url::Url>, with_links: bool) -> Extracted {
    static TITLE: LazyLock<Selector> = LazyLock::new(|| Selector::parse("title").unwrap());
    static OG: LazyLock<Selector> = LazyLock::new(|| Selector::parse(r#"meta[property="og:title"]"#).unwrap());
    static BODY: LazyLock<Selector> = LazyLock::new(|| Selector::parse("body").unwrap());
    static MAIN: LazyLock<Selector> =
        LazyLock::new(|| Selector::parse(r#"article, main, [role="main"], #content, #main-content, .post-content, .entry-content, #mw-content-text"#).unwrap());
    let doc = Html::parse_document(html);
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
    Extracted { title, text: text.trim().to_string(), links: o.links }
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
    fn falls_back_to_body() {
        let e = extract("<body><header>Site</header><p>Just a short page.</p></body>", None, false);
        assert_eq!(e.text, "Just a short page.");
    }
}
