//! `find_files`: file names matching a glob under a directory.
//!
//! The glob is matched against each path relative to the searched directory,
//! with `*` not crossing `/`; a pattern without `/` matches the name at any
//! depth (`*.rs` is `**/*.rs`). Lowercase patterns match case-insensitively.
//! .gitignore'd files (inside git repositories), `.git`, `node_modules`,
//! `target` and denylisted paths are skipped.

use super::policy::{Policy, expand_home};
use anyhow::{Result, anyhow, bail};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const MAX_RESULTS: usize = 300;
const MAX_WALK: usize = 50_000;
/// Skipped unless the pattern names them.
const NOISE_DIRS: &[&str] = &[".git", "node_modules", "target"];

/// Paths (relative to the searched directory) whose relative path matches `pattern`.
pub fn find_files(policy: &Policy, raw_root: &str, cwd: &Path, pattern: &str) -> Result<String> {
    let root = policy.check_read(raw_root, cwd)?;
    if !root.is_dir() {
        bail!("{} is not a directory; give the directory to search as path", root.display());
    }
    let (pat, dirs_only) = normalise_pattern(pattern, &root, policy)?;
    let full = if pat.contains('/') { pat.clone() } else { format!("**/{pat}") };
    let glob = globset::GlobBuilder::new(&full)
        .literal_separator(true)
        .case_insensitive(!pat.chars().any(char::is_uppercase))
        .build()
        .map_err(|e| anyhow!("invalid glob pattern {pattern}: {}", e.kind()))?
        .compile_matcher();

    let noise: Vec<&'static str> = NOISE_DIRS.iter().copied().filter(|d| !pat.contains(d)).collect();
    // Denylisted directories (~/.ssh, ~/notes…) are pruned, not just hidden.
    let deny: Vec<PathBuf> = policy.deny_literals().to_vec();
    let walker = ignore::WalkBuilder::new(&root)
        .hidden(false)
        .follow_links(false)
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(move |e| {
            let is_dir = e.file_type().is_some_and(|t| t.is_dir());
            !(is_dir && e.depth() > 0 && noise.iter().any(|n| e.file_name() == *n)) && !deny.iter().any(|d| e.path().starts_with(d))
        })
        .build();

    let (mut found, mut hidden, mut walked, mut stopped) = (Vec::new(), 0, 0, false);
    for e in walker.flatten() {
        walked += 1;
        if walked > MAX_WALK {
            stopped = true;
            break;
        }
        if e.depth() == 0 {
            continue;
        }
        let Ok(rel) = e.path().strip_prefix(&root) else { continue };
        let is_dir = e.file_type().is_some_and(|t| t.is_dir());
        if (dirs_only && !is_dir) || !glob.is_match(rel) {
            continue;
        }
        if policy.is_hidden(e.path()) {
            hidden += 1;
            continue;
        }
        let mut s = rel.to_string_lossy().into_owned();
        if is_dir {
            s.push('/');
        }
        found.push(s);
    }
    found.sort();

    let mut out = String::new();
    let total = found.len();
    let dirs = found.iter().filter(|s| s.ends_with('/')).count();
    if total == 0 {
        let _ = write!(out, "no files matching {pattern} under {}", root.display());
        if !pat.contains(['*', '?', '[', '{']) {
            let _ = write!(out, " (the pattern must match the whole name; for names containing it, try *{pat}*)");
        }
        let _ = writeln!(out, "\n(.gitignore'd files and .git, node_modules, target are skipped)");
    } else {
        let what = match dirs {
            0 => format!("{total} file{}", if total == 1 { "" } else { "s" }),
            d if d == total => format!("{total} director{}", if total == 1 { "y" } else { "ies" }),
            d => format!("{total} paths ({d} director{})", if d == 1 { "y" } else { "ies" }),
        };
        let _ = writeln!(out, "{what} matching {pattern} under {}", root.display());
        for s in found.iter().take(MAX_RESULTS) {
            let _ = writeln!(out, "{s}");
        }
        if total > MAX_RESULTS {
            let _ = writeln!(out, "… {} more not shown; use a narrower pattern or path", total - MAX_RESULTS);
        }
    }
    if hidden > 0 {
        let _ = writeln!(out, "({hidden} hidden by the denylist)");
    }
    if stopped {
        let _ = writeln!(out, "(search stopped after {MAX_WALK} entries, so results are incomplete; search a smaller directory)");
    }
    Ok(out)
}

/// Make the pattern relative to `root`; a trailing `/` asks for directories only.
fn normalise_pattern(pattern: &str, root: &Path, policy: &Policy) -> Result<(String, bool)> {
    let mut p = pattern.trim().to_string();
    if p.starts_with('/') || p.starts_with('~') {
        let abs = expand_home(&p, policy.home());
        match abs.strip_prefix(root) {
            Ok(rel) => p = rel.to_string_lossy().into_owned(),
            Err(_) => bail!(
                "the pattern is matched against paths relative to {}; give the directory as path and a relative pattern such as **/*.rs",
                root.display()
            ),
        }
    }
    while let Some(rest) = p.strip_prefix("./") {
        p = rest.to_string();
    }
    let dirs_only = p.ends_with('/');
    let p = p.trim_end_matches('/').to_string();
    if p.is_empty() || p == "." {
        bail!("empty pattern; give a glob such as *.rs, **/*.toml or src/**/mod.rs");
    }
    Ok((p, dirs_only))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::policy::PolicyConfig;

    struct Env {
        _t: tempfile::TempDir,
        home: PathBuf,
        p: Policy,
    }

    fn env() -> Env {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        let p = Policy::with_home(&PolicyConfig::default(), home.clone()).unwrap();
        for f in [
            "proj/src/main.rs",
            "proj/src/lib/mod.rs",
            "proj/src/lib/Util.RS",
            "proj/build.rs",
            "proj/README.md",
            "proj/Cargo.toml",
            "proj/target/debug/gen.rs",
            "proj/node_modules/a/index.js",
            "proj/.git/config",
            "proj/ignored/gen.rs",
            "proj/.env",
            "proj/certs/server.key",
            "proj/docs/guide.md",
            ".ssh/config.rs",
        ] {
            let path = home.join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        std::fs::write(home.join("proj/.gitignore"), "ignored/\n").unwrap();
        Env { _t: t, home, p }
    }

    impl Env {
        fn find(&self, root: &str, pat: &str) -> String {
            find_files(&self.p, root, &self.home, pat).unwrap()
        }
    }

    fn body(out: &str) -> Vec<&str> {
        out.lines().skip(1).filter(|l| !l.starts_with('(') && !l.starts_with('…')).collect()
    }

    #[test]
    fn glob_forms() {
        let e = env();
        let out = e.find("~/proj", "*.rs");
        assert!(out.starts_with(&format!("4 files matching *.rs under {}", e.home.join("proj").display())), "{out}");
        assert_eq!(body(&out), ["build.rs", "src/lib/Util.RS", "src/lib/mod.rs", "src/main.rs"], "{out}");
        assert_eq!(e.find("~/proj", "**/*.rs"), out.replace("*.rs", "**/*.rs"));
        // Uppercase in the pattern: case-sensitive.
        assert_eq!(body(&e.find("~/proj", "*.RS")), ["src/lib/Util.RS"]);
        assert_eq!(body(&e.find("~/proj", "src/*.rs")), ["src/main.rs"]);
        assert_eq!(body(&e.find("~/proj", "./src/**/*.rs")), ["src/lib/Util.RS", "src/lib/mod.rs", "src/main.rs"]);
        assert_eq!(body(&e.find("proj", "*.{md,toml}")), ["Cargo.toml", "README.md", "docs/guide.md"]);
        assert_eq!(body(&e.find("~/proj", "readme*")), ["README.md"]);
        // Directories get a trailing slash; a trailing slash in the pattern means directories only.
        let out = e.find("~/proj", "lib");
        assert!(out.starts_with("1 directory matching lib"), "{out}");
        assert_eq!(body(&out), ["src/lib/"]);
        assert_eq!(body(&e.find("~/proj", "src*")), ["src/"]);
        assert_eq!(body(&e.find("~/proj", "*/")), ["certs/", "docs/", "src/", "src/lib/"]);
        // An absolute pattern under the root is made relative.
        let abs = format!("{}/src/*.rs", e.home.join("proj").display());
        assert_eq!(body(&e.find("~/proj", &abs)), ["src/main.rs"]);
        assert!(find_files(&e.p, "~/proj", &e.home, "/etc/*.conf").unwrap_err().to_string().contains("relative"));
        // Nothing found: a hint for a bare word.
        let out = e.find("~/proj", "main");
        assert!(out.starts_with("no files matching main") && out.contains("*main*"), "{out}");
        assert!(find_files(&e.p, "~/proj", &e.home, "  ").is_err());
        assert!(find_files(&e.p, "~/proj/build.rs", &e.home, "*").unwrap_err().to_string().contains("not a directory"));
    }

    #[test]
    fn skips_ignored_noise_and_denied() {
        let e = env();
        // proj is a git repository (it has .git): ignored/ is skipped, and so is target/.
        let out = e.find("~/proj", "gen.rs");
        assert!(out.starts_with("no files matching"), "{out}");
        // Noise dirs are searched when the pattern names them.
        assert_eq!(body(&e.find("~/proj", "target/**/*.rs")), ["target/debug/gen.rs"]);
        assert_eq!(body(&e.find("~/proj", "node_modules/**")), ["node_modules/a/", "node_modules/a/index.js"]);
        // Denylisted files are counted but not named.
        let out = e.find("~/proj", "*");
        assert!(!out.contains(".env") && !out.contains("server.key") && !out.contains(".git/"), "{out}");
        assert!(out.contains("(2 hidden by the denylist)"), "{out}");
        assert!(out.contains("certs/"), "{out}");
        // A denylisted directory is pruned entirely, and can't be the root.
        let out = e.find("~", "config.rs");
        assert!(out.starts_with("no files matching"), "{out}");
        assert!(find_files(&e.p, "~/.ssh", &e.home, "*").is_err());
    }

    #[test]
    fn result_cap() {
        let e = env();
        let dir = e.home.join("many");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..350 {
            std::fs::write(dir.join(format!("f{i:03}.txt")), "").unwrap();
        }
        let out = e.find("~/many", "*.txt");
        assert!(out.starts_with("350 files matching *.txt"), "{out}");
        let listed = body(&out);
        assert_eq!(listed.len(), MAX_RESULTS);
        assert_eq!(listed[0], "f000.txt");
        assert_eq!(listed[299], "f299.txt");
        assert!(out.contains("… 50 more not shown"), "{out}");
    }
}
