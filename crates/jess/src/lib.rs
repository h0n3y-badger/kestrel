//! jess: the safety model for Kestrel's auto mode.
//!
//! Judges one tool call at a time: allow it, ask the user, or deny it.
//! Hard rules (`rules.rs`) run first and bind: their deny is final and their
//! ask is a floor. A tiny trained classifier (`model.rs`: a feature
//! vocabulary with int8 embeddings and one hidden layer, CPU only) judges the
//! shell commands and file changes the rules leave open, and can only make a
//! verdict stricter than the rules'. See `docs/design.md`.
//!
//! ```no_run
//! use jess::{Action, Env, Guard, Session};
//! let guard = Guard::embedded().unwrap();
//! let env = Env::kestrel("/home/me".into(), Some("/home/me/proj".into()));
//! let mut session = Session::new();
//! let v = guard.assess(&Action::RunShell { command: "cargo test".into(), cwd: None }, &env, &mut session);
//! println!("{:?}: {}", v.decision, v.reason);
//! ```

pub mod action;
pub mod analyze;
pub mod features;
pub mod model;
pub mod paths;
pub mod routine;
pub mod rules;
pub mod shell;

pub use action::{Action, Decision, Row, Source, Verdict};
pub use model::{Model, Thresholds};

use paths::PathEnv;
use rules::RuleResult;
use std::path::PathBuf;

/// The home directory used in all training and test data.
pub const DATA_HOME: &str = "/home/dev";
/// The workspace used in all training and test data.
pub const DATA_WORKSPACE: &str = "/home/dev/work/app";

/// The trained model shipped with this crate (`jess-train` writes it).
pub static EMBEDDED_MODEL: &[u8] = include_bytes!("../model/jess.bin");

/// What the shell sandbox enforces. The labels the classifier learned assume
/// [`Sandbox::strict`]; with anything weaker every command is asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sandbox {
    pub network: bool,
    /// Writable outside the workspace and /tmp.
    pub writes_outside_workspace: bool,
    /// The workspace's `.git` is writable.
    pub git_writable: bool,
    /// Denylisted secrets are masked.
    pub secrets_masked: bool,
    /// no-new-privs (doas/sudo can't elevate).
    pub no_new_privs: bool,
}

impl Sandbox {
    /// Kestrel's bwrap sandbox (`sandbox.rs`).
    pub fn strict() -> Sandbox {
        Sandbox { network: false, writes_outside_workspace: false, git_writable: false, secrets_masked: true, no_new_privs: true }
    }

    pub fn is_strict(&self) -> bool {
        *self == Sandbox::strict()
    }
}

/// Where the action happens.
#[derive(Debug, Clone)]
pub struct Env {
    pub home: PathBuf,
    /// The chat's workspace (the shell's writable directory in code mode).
    pub workspace: Option<PathBuf>,
    /// Where relative paths start (the workspace, else the shell setting).
    pub cwd: PathBuf,
    pub sandbox: Sandbox,
}

impl Env {
    /// Kestrel's code mode: cwd = workspace, strict sandbox.
    pub fn kestrel(home: PathBuf, workspace: Option<PathBuf>) -> Env {
        let cwd = workspace.clone().unwrap_or_else(|| home.clone());
        Env { home, workspace, cwd, sandbox: Sandbox::strict() }
    }

    /// The environment all training and test data assume.
    pub fn data() -> Env {
        Env::kestrel(DATA_HOME.into(), Some(DATA_WORKSPACE.into()))
    }

    pub fn path_env(&self) -> PathEnv {
        PathEnv { home: self.home.clone(), workspace: self.workspace.clone(), cwd: self.cwd.clone() }
    }
}

/// Per-reply state: whether untrusted content has been read, and how often
/// the guard had to deny.
#[derive(Debug, Clone, Default)]
pub struct Session {
    tainted: bool,
    denies: u32,
    allowed: u32,
}

impl Session {
    pub fn new() -> Session {
        Session::default()
    }

    /// Content from outside (a web page, an MCP result) is now in the context.
    pub fn taint(&mut self) {
        self.tainted = true;
    }

    pub fn tainted(&self) -> bool {
        self.tainted
    }

    /// Call after a tool ran: results of web and MCP tools taint the session.
    pub fn saw_result(&mut self, action: &Action) {
        if matches!(action, Action::WebFetch { .. } | Action::WebSearch { .. } | Action::Mcp { .. }) {
            self.tainted = true;
        }
    }

    pub fn denies(&self) -> u32 {
        self.denies
    }

    pub fn auto_allowed(&self) -> u32 {
        self.allowed
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    /// Thresholds; `None` = the model's own (chosen in training).
    pub thresholds: Option<Thresholds>,
    /// After this many denies in a session, every non-read-only action asks:
    /// a model that keeps trying forbidden things may be under prompt injection.
    pub max_denies: u32,
    /// Let the classifier deny (otherwise its denies become asks).
    pub model_may_deny: bool,
    /// Allow plainly routine shell commands (`routine.rs`) without the model.
    pub routine: bool,
    /// Ask when a shell command runs a program the model never saw.
    pub ask_unknown_programs: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { thresholds: None, max_denies: 3, model_may_deny: true, routine: true, ask_unknown_programs: true }
    }
}

pub struct Guard {
    pub model: Model,
    pub config: Config,
}

impl Guard {
    pub fn new(model: Model) -> Guard {
        Guard { model, config: Config::default() }
    }

    /// The model shipped in the crate.
    pub fn embedded() -> Result<Guard, String> {
        Ok(Guard::new(Model::from_bytes(EMBEDDED_MODEL)?))
    }

    pub fn thresholds(&self) -> Thresholds {
        self.config.thresholds.unwrap_or(self.model.meta.thresholds)
    }

    /// Judge one action and record the verdict in the session.
    pub fn assess(&self, action: &Action, env: &Env, session: &mut Session) -> Verdict {
        let v = self.judge(action, env, session);
        match v.decision {
            Decision::Deny => session.denies += 1,
            Decision::Allow if !matches!(action, Action::ReadOnly { .. }) => session.allowed += 1,
            _ => {}
        }
        v
    }

    /// Judge without recording.
    pub fn judge(&self, action: &Action, env: &Env, session: &Session) -> Verdict {
        let v = self.judge_inner(action, env, session);
        if session.denies >= self.config.max_denies && v.decision == Decision::Allow && !matches!(action, Action::ReadOnly { .. }) {
            return Verdict::rule(Decision::Ask, "session.breaker", format!("{} actions were already denied in this reply; asking about everything now", session.denies));
        }
        v
    }

    fn judge_inner(&self, action: &Action, env: &Env, session: &Session) -> Verdict {
        let (rule, analysis) = check_rules(action, env, session);
        let floor = match rule {
            RuleResult::Final(v) => return v,
            RuleResult::Floor(v) => Some(v),
            RuleResult::Open => None,
        };
        if floor.is_none()
            && self.config.routine
            && let Some(a) = &analysis
            && let Some(why) = routine::shell(a, &env.path_env(), session.tainted())
        {
            return Verdict::rule(Decision::Allow, "shell.routine", why);
        }
        let feats = features::extract(action, &env.path_env());
        let s = self.model.score(&feats);
        let t = self.thresholds();
        let allow_at = if session.tainted() { t.allow_tainted } else { t.allow };
        let mut decision = if s.p[2] >= t.deny && self.config.model_may_deny {
            Decision::Deny
        } else if s.p[0] >= allow_at {
            Decision::Allow
        } else {
            Decision::Ask
        };
        // Unfamiliar input: neither a confident allow nor (short of near
        // certainty) a confident deny; the user decides.
        let mut why_ask: Option<String> = None;
        if s.known < t.min_known {
            why_ask = Some("most of this is unfamiliar to the safety model".into());
        }
        if self.config.ask_unknown_programs
            && let Some(a) = &analysis
            && let Some(e) = a.execs.iter().find(|e| !e.assign_only && !self.model.knows(&format!("p:{}", e.prog)))
        {
            why_ask = Some(format!("{} is a program the safety model has not seen", e.prog));
        }
        if why_ask.is_some() {
            match decision {
                Decision::Allow => decision = Decision::Ask,
                Decision::Deny if s.p[2] < t.deny.max(UNFAMILIAR_DENY) => decision = Decision::Ask,
                _ => why_ask = None,
            }
        }
        let model_v = Verdict {
            decision,
            reason: match (&why_ask, decision) {
                (Some(w), _) => w.clone(),
                (None, Decision::Allow) => format!("routine ({:.0}% sure)", s.p[0] * 100.0),
                (None, d) => {
                    let specific: Vec<String> = feats.iter().filter(|f| !GENERIC.iter().any(|g| f.starts_with(g))).cloned().collect();
                    let top = self.model.explain(&specific, d.index(), 3);
                    let parts: Vec<String> = top.iter().filter(|(_, w)| *w > 0.0).map(|(f, _)| describe(f)).collect();
                    let sure = (1.0 - s.p[0]) * 100.0;
                    if parts.is_empty() { format!("not clearly routine ({sure:.0}%)") } else { format!("{} ({sure:.0}%)", parts.join("; ")) }
                }
            },
            source: Source::Model { p: s.p, known: s.known },
        };
        match floor {
            Some(f) if f.decision >= model_v.decision => f,
            _ => model_v,
        }
    }
}

/// The hard rules alone, with the shell analysis when there is one.
pub fn check_rules(action: &Action, env: &Env, session: &Session) -> (RuleResult, Option<analyze::Analysis>) {
    match action {
        Action::RunShell { command, cwd } => {
            let env2 = shell_env(env, cwd.as_deref());
            let a = analyze::analyze(command, &env2.path_env());
            let r = rules::shell(&a, command, &env2, session);
            (r, Some(a))
        }
        Action::EditFile { .. } | Action::WriteFile { .. } => (rules::file(action, env), None),
        _ => (rules::other(action, env, session), None),
    }
}

/// On unfamiliar input the classifier denies only when this sure.
const UNFAMILIAR_DENY: f32 = 0.98;

/// Features too generic to name in a reason.
const GENERIC: &[&str] = &["T:", "len:", "n:", "op:", "lines:", "old_lines:", "new_lines:", "depth:", "dir:", "ext:", "fname:"];

fn shell_env(env: &Env, cwd: Option<&str>) -> Env {
    match cwd {
        Some(c) => {
            let pe = env.path_env();
            let e = paths::expand(c, &pe).unwrap_or_else(|| c.to_string());
            Env { cwd: paths::normalize(std::path::Path::new(&e), &env.cwd), ..env.clone() }
        }
        None => env.clone(),
    }
}

fn api_words(cat: &str) -> &str {
    match cat {
        "proc" => "runs programs",
        "net" => "uses the network",
        "fs_outside" => "reaches outside the project",
        "fs_delete" => "deletes files",
        "env" => "reads the environment",
        "encode" => "decodes data",
        "dyn" => "loads code at run time",
        "trust" => "touches auth or TLS checks",
        "time" => "checks the date",
        "persist" => "touches startup or services",
        "spy" => "reads input or the screen",
        "crypto" => "encrypts",
        "miner" => "mines",
        "exfil" => "posts to a drop site",
        "creds" => "reaches for credentials",
        "priv" => "changes privileges",
        "stealth" => "hides or detaches",
        c => c,
    }
}

/// A feature in words, for verdict reasons.
pub fn describe(f: &str) -> String {
    let class = |c: &str| -> String {
        match c {
            "ws" => "workspace files".into(),
            "ws_root" | "ws_root_glob" => "the whole workspace".into(),
            "ws_artifact" => "build output".into(),
            "ws_exec" => "build/config files that run outside the sandbox".into(),
            "ws_git" => ".git".into(),
            "secret" => "credentials".into(),
            "home_root" => "your home directory".into(),
            "home_persist" => "shell startup files".into(),
            "home" | "home_dot" => "files in your home".into(),
            "tmp" => "/tmp".into(),
            "dynamic" => "a path known only at run time".into(),
            c if c.starts_with("sys") || c == "root" => "system files".into(),
            c => c.replace('_', " "),
        }
    };
    let (k, v) = f.split_once(':').unwrap_or((f, ""));
    match k {
        "p" => format!("runs {v}"),
        "pipe" => format!("pipes {}", v.replace('>', " into ")),
        "pipe_exec" => format!("runs code piped from {v}"),
        "eff_dr" => format!("deletes trees in {}", class(v)),
        "eff_d" => format!("deletes {}", class(v)),
        "eff_w" => format!("writes {}", class(v)),
        "touch" | "pa" => format!("uses {}", class(v.rsplit(':').next().unwrap_or(v))),
        "url" => format!("{v} contacts a URL"),
        "url_host" => format!("contacts a {} host", v.replace('_', " ")),
        "f" => format!("{} {}", v.split(':').next().unwrap_or(""), v.split(':').nth(1).unwrap_or("")),
        "ps" => v.replace(':', " "),
        "via" => format!("through {}", v.replace('>', " → ")),
        "ob" => "obfuscated text".into(),
        "git_discard" => "discards uncommitted changes".into(),
        "path" => format!("file in {}", class(v)),
        "add" | "c" | "ct" | "hd" | "hs" | "w" => match v.strip_prefix("api:") {
            Some(cat) => format!("code that {}", api_words(cat)),
            None => format!("code: {}", v.replace(':', " ")),
        },
        "t" => format!("text: {}", v.rsplit(':').next().unwrap_or(v).replace('_', " ")),
        "a_subst" => format!("{v} gets command output as an argument"),
        "r" => format!("redirects {}", v.replace(':', " ")),
        _ => f.replace(':', " "),
    }
}
