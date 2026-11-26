//! CPU cost of the web_fetch / web_search pipeline on saved pages (no network).
//!
//!   cargo run --release -p kestrel-search --example bench_web -- page1.html page2.html …
//!
//! Prints the median ms per page for extraction, query focusing and paging
//! through the extracted text, plus engine result parsing on the test fixtures.

use std::time::Instant;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn time<T>(reps: usize, mut f: impl FnMut() -> T) -> f64 {
    let mut v = Vec::with_capacity(reps);
    for _ in 0..reps {
        let t = Instant::now();
        std::hint::black_box(f());
        v.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    median(v)
}

fn main() {
    let reps: usize = std::env::var("REPS").ok().and_then(|r| r.parse().ok()).unwrap_or(15);
    let base = url::Url::parse("https://example.com/a/b").unwrap();
    let (mut t_ex, mut t_parse, mut t_focus, mut t_page) = (0.0, 0.0, 0.0, 0.0);
    for path in std::env::args().skip(1) {
        let html = std::fs::read_to_string(&path).unwrap();
        let ex = time(reps, || kestrel_search::extract::extract(&html, Some(&base), true));
        let parse = time(reps, || scraper::Html::parse_document(&html).tree.nodes().count());
        let text = kestrel_search::extract::extract(&html, Some(&base), true).text;
        let fo = time(reps, || kestrel_search::fetch::focus(&text, "memory safety ownership borrow checker", 6000));
        // Reading the page in 12k-char parts, as a model does with offset=.
        let pg = time(reps, || {
            let total = text.chars().count();
            let mut off = 0;
            let mut n = 0;
            while off < total {
                let part: String = text.chars().skip(off).take(12_000).collect();
                n += part.len();
                off += 12_000;
            }
            n
        });
        let name = std::path::Path::new(&path).file_name().unwrap().to_string_lossy().chars().take(40).collect::<String>();
        println!("{name:40} {:>5} KB  extract {ex:7.2} ms (parse {parse:6.2})  focus {fo:6.2} ms  paging {pg:6.2} ms  text {} KB #{:016x}", html.len() / 1024, text.len() / 1024, { use std::hash::{Hash, Hasher}; let mut h = std::collections::hash_map::DefaultHasher::new(); text.hash(&mut h); h.finish() });
        t_ex += ex;
        t_parse += parse;
        t_focus += fo;
        t_page += pg;
    }
    let fx = |n: &str| std::fs::read_to_string(format!("{}/tests/fixtures/{n}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let (ddg, bing) = (fx("ddg.html"), fx("bing.html"));
    let pd = time(reps * 4, || kestrel_search::engines::parse_ddg(&ddg).unwrap().len());
    let pb = time(reps * 4, || kestrel_search::engines::parse_bing(&bing).unwrap().len());
    println!("parse ddg {pd:.3} ms  parse bing {pb:.3} ms");
    println!("TOTAL extract {t_ex:.2} ms (parse {t_parse:.2})  focus {t_focus:.2} ms  paging {t_page:.2} ms");
}
