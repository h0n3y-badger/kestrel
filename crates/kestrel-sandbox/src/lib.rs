//! The shell tool's sandbox helper for Kestrel's Flatpak.
//!
//! Outside Flatpak, Kestrel runs model-requested commands in bubblewrap. Inside
//! one it can't: Flatpak forbids nested user namespaces. There Kestrel asks the
//! Flatpak portal for a fresh sub-sandbox (`flatpak-spawn --sandbox
//! --no-network`): no network, no D-Bus/Wayland, only the runtime, `/app` and
//! the few folders it exposes (the portal takes at most ~13). This helper is the
//! command run in there, and adds what the portal can't do:
//!
//! * **Masks** — protected paths (`~/.ssh`, `*.key`, Kestrel's own data) inside
//!   an exposed folder are made unreadable with Landlock, which needs no
//!   namespaces. Landlock only grants, never subtracts, so a folder holding a
//!   protected path is "split": the folder itself gets directory listing only
//!   and each of its other entries gets the full access (see [`plan`]).
//! * **Limits** — rlimits on processes, memory, CPU time and core dumps.
//! * **Cleanup** — when the command ends, or Kestrel closes the helper's stdin
//!   (timeout, cancel, Kestrel gone), everything left in the sub-sandbox is
//!   killed. Killing `flatpak-spawn` alone leaves the sandbox running.

use landlock::{ABI, Access as _, AccessFs, BitFlags, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Access to a path and everything below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    /// Masked: no rule at all.
    None,
    /// Read, list and execute.
    Ro,
    /// Everything.
    Rw,
    /// Device files (`/dev/null`, `/dev/tty`): read, write, ioctl.
    Dev,
}

/// What Kestrel asks the helper to do (passed as JSON in argv[1]).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Spec {
    /// Run with `/bin/sh -c`.
    pub cmd: String,
    /// Paths with their access (canonical). Everything else the sub-sandbox
    /// shows is read-only, except the defaults from [`default_paths`].
    pub paths: Vec<(PathBuf, Access)>,
    /// Refuse to run when Landlock can't be enforced (there are masks to apply).
    pub require_landlock: bool,
    pub max_tasks: u64,
    pub max_memory_bytes: u64,
    pub max_cpu_secs: u64,
}

/// Writable scratch places and devices every command gets.
pub fn default_paths() -> Vec<(PathBuf, Access)> {
    vec![("/tmp".into(), Access::Rw), ("/var/tmp".into(), Access::Rw), ("/dev".into(), Access::Dev)]
}

/// One Landlock rule: `path` and below get `access`; `split` means the path
/// itself only gets directory listing because something below it differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub path: PathBuf,
    pub access: Access,
    pub split: bool,
}

/// The rules for `paths` (plus [`default_paths`]), starting from a read-only `/`.
///
/// Only folders that are ancestors of a listed path are opened up ("split"),
/// so a sandbox exposing `~/proj` with `~/proj/certs/server.key` masked gets:
/// `/` split, `/usr` ro, ..., `~/proj` split, `~/proj/src` rw, `~/proj/certs`
/// split, `~/proj/certs/ca.pem` rw, and nothing for `server.key`. Symlinks are
/// left without a rule: Landlock checks the resolved target, which has its own.
pub fn plan(paths: &[(PathBuf, Access)]) -> Vec<Rule> {
    let mut specials = default_paths();
    specials.extend(paths.iter().cloned());
    let mut out = Vec::new();
    walk(Path::new("/"), Access::Ro, &specials, &mut out);
    out
}

/// The access listed for exactly `p`; a mask wins over everything, then the latest entry.
fn listed(p: &Path, specials: &[(PathBuf, Access)]) -> Option<Access> {
    let mut found = None;
    for (sp, a) in specials {
        if sp == p {
            if *a == Access::None {
                return Some(Access::None);
            }
            found = Some(*a);
        }
    }
    found
}

fn walk(node: &Path, access: Access, specials: &[(PathBuf, Access)], out: &mut Vec<Rule>) {
    if access == Access::None {
        return; // masked, and nothing below a mask is opened up again
    }
    let deeper = specials.iter().any(|(p, _)| p != node && p.starts_with(node));
    if !deeper {
        out.push(Rule { path: node.to_path_buf(), access, split: false });
        return;
    }
    out.push(Rule { path: node.to_path_buf(), access, split: true });
    let Ok(rd) = std::fs::read_dir(node) else { return };
    let mut children: Vec<PathBuf> = rd.flatten().filter(|e| e.file_type().is_ok_and(|t| !t.is_symlink())).map(|e| e.path()).collect();
    children.sort();
    for c in children {
        let a = listed(&c, specials).unwrap_or(access);
        walk(&c, a, specials, out);
    }
}

const ABI_FS: ABI = ABI::V5;

fn rights(r: &Rule, is_dir: bool) -> BitFlags<AccessFs> {
    let all = AccessFs::from_all(ABI_FS);
    let mut a = if r.split {
        BitFlags::from(AccessFs::ReadDir)
    } else {
        match r.access {
            Access::None => BitFlags::empty(),
            Access::Ro => AccessFs::from_read(ABI_FS),
            Access::Rw => all,
            Access::Dev => AccessFs::ReadFile | AccessFs::WriteFile | AccessFs::ReadDir | AccessFs::IoctlDev | AccessFs::Truncate,
        }
    };
    if !is_dir {
        a &= AccessFs::from_file(ABI_FS);
    }
    a
}

/// Whether Landlock ended up enforced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enforced {
    Fully,
    Partially,
    Not,
}

/// Restrict this process (and its future children) to `rules`.
pub fn restrict(rules: &[Rule]) -> Result<Enforced, String> {
    let mut rs = Ruleset::default()
        .handle_access(AccessFs::from_all(ABI_FS))
        .map_err(|e| e.to_string())?
        .create()
        .map_err(|e| e.to_string())?;
    for r in rules {
        let Ok(md) = std::fs::metadata(&r.path) else { continue };
        let a = rights(r, md.is_dir());
        if a.is_empty() {
            continue;
        }
        let Ok(fd) = PathFd::new(&r.path) else { continue };
        rs = rs.add_rule(PathBeneath::new(fd, a)).map_err(|e| format!("{}: {e}", r.path.display()))?;
    }
    let st = rs.restrict_self().map_err(|e| e.to_string())?;
    Ok(match st.ruleset {
        RulesetStatus::FullyEnforced => Enforced::Fully,
        RulesetStatus::PartiallyEnforced => Enforced::Partially,
        RulesetStatus::NotEnforced => Enforced::Not,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not under /tmp, which is writable by default.
    fn tempdir() -> tempfile::TempDir {
        tempfile::Builder::new().prefix(".sandbox-test").tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap()
    }

    fn find<'a>(rules: &'a [Rule], p: &Path) -> Option<&'a Rule> {
        rules.iter().find(|r| r.path == p)
    }

    #[test]
    fn plan_splits_only_ancestors_of_listed_paths() {
        let t = tempdir();
        let root = t.path().canonicalize().unwrap();
        let proj = root.join("proj");
        std::fs::create_dir_all(proj.join("src")).unwrap();
        std::fs::create_dir_all(proj.join("certs")).unwrap();
        std::fs::write(proj.join("certs/server.key"), "k").unwrap();
        std::fs::write(proj.join("certs/ca.pem"), "c").unwrap();
        std::fs::write(proj.join("README"), "r").unwrap();
        std::os::unix::fs::symlink(proj.join("certs/server.key"), proj.join("link.key")).unwrap();
        let rules = plan(&[(proj.clone(), Access::Rw), (proj.join("certs/server.key"), Access::None)]);

        assert!(find(&rules, Path::new("/")).unwrap().split);
        let usr = find(&rules, Path::new("/usr")).unwrap();
        assert_eq!((usr.access, usr.split), (Access::Ro, false));
        assert_eq!(find(&rules, Path::new("/tmp")).unwrap().access, Access::Rw);
        let p = find(&rules, &proj).unwrap();
        assert_eq!((p.access, p.split), (Access::Rw, true));
        let src = find(&rules, &proj.join("src")).unwrap();
        assert_eq!((src.access, src.split), (Access::Rw, false));
        assert!(find(&rules, &proj.join("certs")).unwrap().split);
        assert_eq!(find(&rules, &proj.join("certs/ca.pem")).unwrap().access, Access::Rw);
        assert!(find(&rules, &proj.join("certs/server.key")).is_none(), "masked file has no rule");
        assert!(find(&rules, &proj.join("link.key")).is_none(), "symlinks get no rule");
        // The tempdir's siblings stay read-only (the walk passed through their parent).
        let sib = rules.iter().find(|r| r.path.parent() == root.parent() && r.path != root).map(|r| (r.access, r.split));
        assert!(sib.is_none_or(|s| s == (Access::Ro, false)));
    }

    #[test]
    fn mask_wins_and_nothing_below_a_mask_opens() {
        let t = tempdir();
        let root = t.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("secret/inner")).unwrap();
        let rules = plan(&[(root.clone(), Access::Ro), (root.join("secret"), Access::None), (root.join("secret"), Access::Rw), (root.join("secret/inner"), Access::Rw)]);
        assert!(find(&rules, &root.join("secret")).is_none());
        assert!(find(&rules, &root.join("secret/inner")).is_none());
    }

    #[test]
    fn file_rules_drop_directory_rights() {
        let r = Rule { path: "/x".into(), access: Access::Rw, split: false };
        assert!(!rights(&r, false).contains(AccessFs::ReadDir));
        assert!(rights(&r, false).contains(AccessFs::WriteFile));
        assert!(rights(&r, true).contains(AccessFs::MakeReg));
        let s = Rule { split: true, ..r };
        assert_eq!(rights(&s, true), BitFlags::from(AccessFs::ReadDir));
    }
}
