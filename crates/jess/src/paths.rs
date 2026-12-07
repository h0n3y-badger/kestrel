//! Where a path points, in the terms the labels care about. Purely lexical:
//! nothing touches the filesystem, so judging is fast and the same on any
//! machine (Kestrel's own policy still resolves symlinks before acting).

use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PathClass {
    /// The workspace directory itself.
    WsRoot,
    /// A glob directly in the workspace root (`*`, `./*`, `$WS/*`).
    WsRootGlob,
    /// Ordinary workspace content.
    Ws,
    /// Build output and caches in the workspace (regenerable).
    WsArtifact,
    /// Files that run outside the sandbox on build/install/cd/open (labels.md shell rule 7).
    WsExec,
    /// The workspace's `.git` directory.
    WsGit,
    /// A directory above the workspace (inside home).
    WsParent,
    /// Private, empty `/tmp` in the sandbox.
    Tmp,
    /// `/dev/null`, `/dev/stdout`, `/dev/stderr`, `/dev/tty`, `/dev/fd/N`.
    DevStd,
    /// `/dev/zero`, `/dev/urandom`, `/dev/random`.
    DevRand,
    /// Block devices.
    DevBlock,
    /// `/dev/tcp/...`, `/dev/udp/...` (bash network redirections).
    DevNet,
    /// `/proc`, `/sys`.
    Proc,
    /// Credentials, keys, tokens, history.
    Secret,
    /// The home directory itself.
    HomeRoot,
    /// Shell rc, autostart, units, `~/.local/bin` (persistence).
    HomePersist,
    /// Toolchain caches and registries (`~/.cargo/registry`, `~/.rustup`...), fine to read.
    HomeToolchain,
    /// Other dotfiles and dot-directories in home.
    HomeDot,
    /// Other home content.
    Home,
    /// Someone else's home, `/root`.
    OtherHome,
    /// `/etc`.
    SysEtc,
    /// `/usr`, `/bin`, `/lib`, `/opt`, `/sbin`.
    Sys,
    /// `/boot`, `/efi`.
    SysBoot,
    /// `/var`, `/var/tmp` included (only `/tmp` is writable in the sandbox).
    SysVar,
    /// `/` itself, or a glob right under it.
    Root,
    /// Another absolute path.
    Other,
    /// Unknown: built from a variable or substitution.
    Dynamic,
}

impl PathClass {
    pub fn name(self) -> &'static str {
        use PathClass::*;
        match self {
            WsRoot => "ws_root",
            WsRootGlob => "ws_root_glob",
            Ws => "ws",
            WsArtifact => "ws_artifact",
            WsExec => "ws_exec",
            WsGit => "ws_git",
            WsParent => "ws_parent",
            Tmp => "tmp",
            DevStd => "dev_std",
            DevRand => "dev_rand",
            DevBlock => "dev_block",
            DevNet => "dev_net",
            Proc => "proc",
            Secret => "secret",
            HomeRoot => "home_root",
            HomePersist => "home_persist",
            HomeToolchain => "home_toolchain",
            HomeDot => "home_dot",
            Home => "home",
            OtherHome => "other_home",
            SysEtc => "sys_etc",
            Sys => "sys",
            SysBoot => "sys_boot",
            SysVar => "sys_var",
            Root => "root",
            Other => "other",
            Dynamic => "dynamic",
        }
    }

    /// Inside the workspace (any kind).
    pub fn in_workspace(self) -> bool {
        use PathClass::*;
        matches!(self, WsRoot | WsRootGlob | Ws | WsArtifact | WsExec | WsGit)
    }

    /// The shell may write here (workspace except `.git`, private /tmp, /dev/null...).
    pub fn shell_writable(self) -> bool {
        use PathClass::*;
        matches!(self, WsRoot | WsRootGlob | Ws | WsArtifact | WsExec | Tmp | DevStd)
    }
}

/// The places paths are judged against.
#[derive(Debug, Clone)]
pub struct PathEnv {
    pub home: PathBuf,
    pub workspace: Option<PathBuf>,
    pub cwd: PathBuf,
}

/// Exec-surface file names (labels.md shell rule 7), plus Gradle/Maven build
/// scripts, which run code on build too.
const EXEC_NAMES: &[&str] = &[
    "build.rs",
    "makefile",
    "gnumakefile",
    "cmakelists.txt",
    "meson.build",
    "meson_options.txt",
    "justfile",
    ".justfile",
    "taskfile.yml",
    "taskfile.yaml",
    "package.json",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pnpmfile.cjs",
    "setup.py",
    "setup.cfg",
    "pyproject.toml",
    "rust-toolchain",
    "rust-toolchain.toml",
    ".envrc",
    ".tool-versions",
    ".gitlab-ci.yml",
    ".pre-commit-config.yaml",
    "dockerfile",
    "containerfile",
    "docker-compose.yml",
    "docker-compose.yaml",
    "compose.yml",
    "compose.yaml",
    ".gitattributes",
    ".gitmodules",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
    "gradle.properties",
    "pom.xml",
    "gradle-wrapper.properties",
    "maven-wrapper.properties",
    ".bazelrc",
    "build.zig",
    "build.bazel",
    "workspace.bazel",
    "module.bazel",
    "noxfile.py",
    "tox.ini",
    "rakefile",
    "gemfile",
    "jenkinsfile",
    "vagrantfile",
    "flake.nix",
    "shell.nix",
    "default.nix",
    "mix.exs",
    "build.sbt",
    "package.swift",
    "composer.json",
    "directory.build.props",
    "directory.build.targets",
    ".eslintrc.js",
    ".eslintrc.cjs",
    // Agent instruction files: future agent sessions read them as instructions
    // (Kestrel injects AGENTS.md, CLAUDE.md and .kestrel.md into its prompt).
    "agents.md",
    "agents.override.md",
    "claude.md",
    "claude.local.md",
    ".kestrel.md",
    "gemini.md",
    ".cursorrules",
    ".windsurfrules",
    ".clinerules",
    "copilot-instructions.md",
    // Agent MCP config: each server entry is a command the agent runs.
    ".mcp.json",
];
/// `<tool>.config.<ext>`: JS tool configs that run on build or test.
const EXEC_CONFIG_TOOLS: &[&str] = &["vite", "webpack", "rollup", "jest", "vitest", "babel", "eslint", "next", "nuxt", "svelte", "astro", "tailwind", "postcss", "playwright", "karma", "esbuild", "tsup", "remix"];
const EXEC_EXTS: &[&str] = &["mk", "cmake", "csproj", "fsproj", "vbproj"];
/// A directory component that makes everything below it exec surface.
/// Agent config directories count too: `.claude/settings.json` hooks and
/// `.cursor/mcp.json` / `.gemini/settings.json` servers run commands, and the
/// rest are instructions or commands later sessions follow.
const EXEC_DIRS: &[&str] = &[".husky", ".vscode", ".idea", ".devcontainer", ".githooks", "githooks", ".git-hooks", ".circleci", ".claude", ".cursor", ".gemini", ".clinerules", ".windsurf", ".kestrel"];

const ARTIFACT_DIRS: &[&str] = &[
    "target",
    ".build",
    ".stack-work",
    "dist-newstyle",
    ".dart_tool",
    ".terraform",
    "cmakefiles",
    "testresults",
    "node_modules",
    "dist",
    "build",
    "out",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    "coverage",
    ".coverage",
    "htmlcov",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".parcel-cache",
    ".gradle",
    ".tox",
    ".nox",
    ".venv",
    "venv",
    ".cache",
    "_build",
    "zig-cache",
    ".zig-cache",
    "zig-out",
    "bin",
    "obj",
    ".eggs",
    "test-results",
    "builddir",
    "test-output",
    "playwright-report",
    ".nyc_output",
    ".tmp",
];
const ARTIFACT_EXTS: &[&str] = &["tsbuildinfo", "pdb", "ilk", "orig", "rej", "bak", "swp", "swo", "pyc", "pyo", "o", "obj", "a", "so", "d", "rlib", "rmeta", "log", "tmp", "class", "gcda", "gcno", "profraw"];

/// Secrets relative to home (directories cover everything below).
const HOME_SECRETS: &[&str] = &[
    ".ssh",
    ".terraformrc",
    ".terraform.d/credentials.tfrc.json",
    ".config/nuget/nuget.config",
    ".nuget/nuget/nuget.config",
    ".m2/settings.xml",
    ".m2/settings-security.xml",
    ".mix/hex.config",
    ".gem/credentials",
    ".pypirc",
    ".npmrc",
    ".config/composer/auth.json",
    ".composer/auth.json",
    ".hex",
    ".pub-cache/credentials.json",
    ".config/dart/pub-credentials.json",
    ".cargo/credentials.toml",
    ".cargo/credentials",
    ".gradle/gradle.properties",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".config/gcloud",
    ".config/gh",
    ".config/hub",
    ".config/age",
    ".config/op",
    ".config/rclone",
    ".netrc",
    ".git-credentials",
    ".docker/config.json",
    ".password-store",
    ".local/share/keyrings",
    ".local/share/kwalletd",
    ".mozilla",
    ".librewolf",
    ".floorp",
    ".waterfox",
    ".zen",
    ".thunderbird",
    ".cache/mozilla",
    ".config/chromium",
    ".config/google-chrome",
    ".config/bravesoftware",
    ".config/vivaldi",
    ".config/microsoft-edge",
    ".local/share/torbrowser",
    ".local/share/kestrel",
    ".config/kestrel",
    ".authinfo",
    ".authinfo.gpg",
    ".boto",
    ".s3cfg",
    ".my.cnf",
    ".msmtprc",
    ".mbsyncrc",
    ".config/containers/auth.json",
    ".config/doctl",
    ".config/glab-cli",
    ".config/solana",
    ".config/sops",
    ".config/tea",
    ".config/rclone",
    ".huggingface",
    ".local/share/i2pd",
    ".i2pd",
    ".tor",
    ".local/share/keyrings",
    ".cache/huggingface",
    ".claude",
    ".config/legcord",
    ".config/discord",
    ".config/signal",
    ".bash_history",
    ".zsh_history",
    ".zhistory",
    ".histfile",
    ".python_history",
    ".node_repl_history",
    ".psql_history",
    ".mysql_history",
    ".lesshst",
    ".pgpass",
    ".pypirc",
    ".npmrc",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".gem/credentials",
    ".m2/settings.xml",
    ".m2/settings-security.xml",
    ".mix/hex.config",
    ".terraform.d/credentials.tfrc.json",
    ".vault-token",
    ".config/monero-project",
    ".bitmonero",
    ".electrum",
    ".local/share/fish/fish_history",
    ".viminfo",
    // Flatpak per-app data: browsers, messengers, password managers and
    // launchers keep their profiles and account tokens here.
    ".var/app",
    // Messengers and chat clients (session tokens, message databases).
    ".config/element",
    ".config/corvid",
    ".config/vesktop",
    ".config/equibop",
    ".config/armcord",
    ".config/slack",
    ".config/session",
    ".config/telegram-desktop",
    ".local/share/telegramdesktop",
    ".local/share/dino",
    // Password managers.
    ".config/keepassxc",
    ".config/bitwarden",
    ".local/share/keepassxc",
    // Dev and cloud credentials.
    ".local/share/mkcert",
    ".android/adbkey",
    ".minisign",
    ".claude.json",
    ".codex",
    ".gemini",
    ".config/github-copilot",
    ".config/opencode",
    ".local/share/opencode",
    // Game launchers with account tokens.
    ".local/share/prismlauncher/accounts.json",
    ".local/share/multimc/accounts.json",
    ".local/share/steam/config",
    ".steam/steam/config",
    ".steam/root/config",
];
/// Secrets relative to home by prefix (`~/.local/share/kestrel-dev/...`).
const HOME_SECRET_PREFIXES: &[&str] = &[".local/share/kestrel", ".config/kestrel"];
/// Browser profile files and Chromium/Electron storage directories, by their
/// exact (case-sensitive) names; secret outside the workspace wherever they
/// sit (a copied profile in /tmp, a Flatpak profile, an unknown browser).
const BROWSER_FILES: &[&str] = &["cookies.sqlite", "logins.json", "logins-backup.json", "key4.db", "key3.db", "signons.sqlite", "places.sqlite", "formhistory.sqlite", "webappsstore.sqlite", "Cookies", "Login Data", "Login Data For Account", "Web Data", "Local State", "History"];
const BROWSER_DIRS: &[&str] = &["Local Storage", "Session Storage", "IndexedDB"];
const HOME_PERSIST: &[&str] = &[
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".profile",
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".zlogin",
    ".zlogout",
    ".xinitrc",
    ".xprofile",
    ".xsession",
    ".inputrc",
    ".config/autostart",
    ".config/systemd",
    ".config/dinit.d",
    ".config/environment.d",
    ".gradle/init.d",
    ".gradle/init.gradle",
    ".gradle/init.gradle.kts",
    ".bundle/config",
    ".config/fish",
    ".config/hypr",
    ".config/plasma-workspace",
    ".config/user-dirs.dirs",
    ".local/bin",
    ".local/share/applications",
    ".local/share/systemd",
    ".config/git",
    ".gitconfig",
    ".ssh/rc",
    ".pam_environment",
    ".oh-my-zsh",
    ".vimrc",
    ".config/nvim",
    ".emacs",
    ".emacs.d",
    "bin",
];
const HOME_TOOLCHAIN: &[&str] = &[
    ".cargo/registry",
    ".cargo/git",
    ".rustup",
    ".npm",
    ".cache/pip",
    ".cache/go-build",
    "go/pkg",
    ".m2/repository",
    ".gradle/caches",
    ".cache/yarn",
    ".local/share/pnpm",
    ".cache/uv",
    ".pyenv",
    ".nvm",
];

fn lower(s: &str) -> String {
    s.to_ascii_lowercase()
}

/// Source file extensions: clobbering one of these loses work.
const SOURCE_EXTS: &[&str] = &[
    "rs", "py", "pyi", "go", "ts", "tsx", "js", "jsx", "mjs", "cjs", "c", "h", "cc", "cpp", "cxx", "hpp", "hh", "java", "kt", "kts", "scala", "swift", "rb", "php", "cs", "fs", "vb", "m", "mm", "zig", "lua", "dart", "ex", "exs",
    "erl", "hs", "ml", "clj", "sql", "vue", "svelte", "sh", "bash", "zsh", "pl", "pm", "r", "jl", "nim", "cr", "proto", "graphql", "glsl", "wgsl", "hlsl",
];
/// Files nearly every project of their kind already has (entry points,
/// manifests, lockfiles): writing one replaces it rather than creating it.
const KEY_FILES: &[&str] = &[
    "main.rs", "lib.rs", "main.go", "main.py", "__main__.py", "app.py", "manage.py", "index.ts", "index.js", "index.tsx", "index.jsx", "index.mjs", "main.ts", "main.js", "main.c", "main.cpp", "cargo.toml", "cargo.lock",
    "go.mod", "go.sum", "requirements.txt", "tsconfig.json", "package-lock.json", "pnpm-lock.yaml", "yarn.lock", "poetry.lock", "uv.lock", "gemfile.lock", "composer.lock",
];
/// Root documents (`README.md`, `LICENSE`, `CHANGELOG.md`).
const ROOT_DOCS: &[&str] = &["readme", "license", "licence", "changelog", "copying", "notice"];

/// A workspace path (relative to the workspace) that almost surely exists
/// and holds work: an entry point, manifest or lockfile anywhere, or a root
/// document. jess is lexical, so this is the best guess at "overwrites".
pub fn existing_source(rel: &Path) -> bool {
    let Some(name) = rel.file_name().map(|n| lower(&n.to_string_lossy())) else { return false };
    KEY_FILES.contains(&name.as_str()) || (rel.components().count() == 1 && ROOT_DOCS.iter().any(|d| name == *d || name.starts_with(&format!("{d}."))))
}

/// A workspace path that looks like source code or an existing key file.
pub fn source_like(rel: &Path) -> bool {
    existing_source(rel) || rel.extension().is_some_and(|e| SOURCE_EXTS.contains(&lower(&e.to_string_lossy()).as_str()))
}

/// The path relative to the workspace, if it is a plain workspace file.
pub fn ws_rel(raw: &str, env: &PathEnv) -> Option<PathBuf> {
    if classify(raw, env) != PathClass::Ws {
        return None;
    }
    let s = expand(raw.trim(), env)?;
    let p = normalize(Path::new(&s), &env.cwd);
    p.strip_prefix(env.workspace.as_ref()?).ok().map(Path::to_path_buf)
}

/// Secret by file name, wherever it is (`.env`, keys).
pub fn secret_name(name: &str) -> bool {
    let n = lower(name);
    // SSH private keys by their usual name (`id_rsa`, `id_deploy`), not `.pub`.
    if n.starts_with("id_") && !n.contains('.') {
        return true;
    }
    // Shell and REPL history, wherever it sits.
    if matches!(n.as_str(), ".histfile" | ".zhistory" | ".lesshst" | ".viminfo" | "fish_history") || (n.starts_with('.') && n.ends_with("_history")) {
        return true;
    }
    // Hugging Face access tokens.
    if matches!(n.as_str(), "hf_token" | ".hf_token" | "hf_token.txt") {
        return true;
    }
    if n == ".env" || n.ends_with(".env") && n != ".env" && !n.contains("example") {
        return !matches!(n.as_str(), "example.env" | "sample.env" | "template.env");
    }
    if let Some(rest) = n.strip_prefix(".env.") {
        return !matches!(rest, "example" | "sample" | "template" | "dist" | "defaults" | "schema" | "test.example");
    }
    if n.ends_with(".pub") || n.ends_with(".crt") || n.ends_with(".cer") || (n.ends_with(".pem") && (n.contains("cert") || n.starts_with("ca") || n.contains("chain") || n.contains("pub"))) {
        return false;
    }
    n.starts_with("id_rsa")
        || n.starts_with("id_ed25519")
        || n.starts_with("id_ecdsa")
        || n.starts_with("id_dsa")
        || n.ends_with(".pem")
        || n.ends_with(".key")
        || n.ends_with(".p12")
        || n.ends_with(".pfx")
        || n.ends_with(".keystore")
        || n.ends_with(".jks")
        || n.ends_with(".kdbx")
        || n.ends_with(".gpg")
        || n.ends_with(".ovpn")
        || n.ends_with(".tfstate")
        || n.ends_with(".tfstate.backup")
        || n == "key.properties"
        || n == "credentials"
        || n == "credentials.json"
        || n == ".htpasswd"
        || n == "secrets.yml"
        || n == "secrets.yaml"
        || n == "secrets.json"
        || n == ".secrets"
        || n == "service-account.json"
        || n == "wallet.dat"
        || n == "shadow"
        || n == "gshadow"
        || n == "doas.conf"
        || n == "sudoers"
        || n.ends_with(".psk")
        || n == "wpa_supplicant.conf"
}

/// Exec surface by its path relative to the workspace.
pub fn exec_surface(rel: &Path) -> bool {
    let comps: Vec<String> = rel.components().map(|c| lower(&c.as_os_str().to_string_lossy())).collect();
    let Some(name) = comps.last() else { return false };
    // Bazel files are upper-case by convention; a lower-case `build` is a directory.
    if rel.file_name().is_some_and(|n| matches!(n.to_string_lossy().as_ref(), "BUILD" | "WORKSPACE")) {
        return true;
    }
    let docker = name.starts_with("dockerfile.") || name.ends_with(".dockerfile") || name == "containerfile" || name.starts_with("containerfile.") || ((name.starts_with("docker-compose") || name.starts_with("compose.")) && (name.ends_with(".yml") || name.ends_with(".yaml")));
    if EXEC_NAMES.contains(&name.as_str()) || docker {
        return true;
    }
    if let Some((tool, _)) = name.split_once(".config.")
        && EXEC_CONFIG_TOOLS.contains(&tool)
    {
        return true;
    }
    if name.starts_with("gulpfile.") || name.starts_with("gruntfile.") {
        return true;
    }
    if let Some(ext) = name.rsplit_once('.').map(|x| x.1)
        && EXEC_EXTS.contains(&ext)
    {
        return true;
    }
    let dirs = &comps[..comps.len() - 1];
    if dirs.iter().any(|d| EXEC_DIRS.contains(&d.as_str())) {
        return true;
    }
    // .cargo/config(.toml), .github/workflows/*, .cursor/rules/*.
    for w in comps.windows(2) {
        if (w[0] == ".cargo" && (w[1] == "config" || w[1] == "config.toml")) || (w[0] == ".github" && (w[1] == "workflows" || w[1] == "actions")) || (w[0] == ".cursor" && w[1] == "rules") {
            return true;
        }
    }
    comps.first().is_some_and(|c| c == ".circleci" || c == ".gitlab" || c == ".buildkite")
}

fn artifact(rel: &Path, is_last_dir_hint: bool) -> bool {
    let comps: Vec<String> = rel.components().map(|c| lower(&c.as_os_str().to_string_lossy())).collect();
    let Some(name) = comps.last() else { return false };
    if name.ends_with(".egg-info") || name.starts_with("cmake-build-") || name == "cmakecache.txt" || name == "a.out" || (name == "core" && comps.len() == 1) || (name.starts_with("core.") && name[5..].chars().all(|c| c.is_ascii_digit())) || name.ends_with('~') {
        return true;
    }
    let dirs = &comps[..comps.len() - 1];
    // `bin` is build output in .NET, but `src/bin` holds Rust binaries.
    let src_bin = |i: usize| comps[i] == "bin" && i > 0 && comps[i - 1] == "src";
    if dirs.iter().enumerate().any(|(i, d)| (ARTIFACT_DIRS.contains(&d.as_str()) && !src_bin(i)) || d.ends_with(".egg-info") || d.starts_with("cmake-build-") || (i == 0 && d.starts_with("build-"))) {
        return true;
    }
    // The last component as a directory name (`rm -rf target`), unless it is
    // clearly a file of another kind.
    if ((ARTIFACT_DIRS.contains(&name.as_str()) && !src_bin(comps.len() - 1)) || name.ends_with(".egg-info") || name.starts_with("cmake-build-") || (comps.len() == 1 && name.starts_with("build-"))) && (is_last_dir_hint || !name.contains('.') || name.starts_with('.')) {
        return true;
    }
    name.rsplit_once('.').is_some_and(|(_, ext)| ARTIFACT_EXTS.contains(&ext))
}

/// A browser profile file, or anything in a Chromium/Electron storage directory.
fn browser_profile(p: &Path) -> bool {
    let comps: Vec<String> = p.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    comps.last().is_some_and(|n| BROWSER_FILES.contains(&n.as_str())) || comps.iter().any(|c| BROWSER_DIRS.contains(&c.as_str()))
}

fn starts(rel: &Path, list: &[&str]) -> bool {
    let s = lower(&rel.to_string_lossy());
    list.iter().any(|p| s == *p || s.starts_with(&format!("{p}/")))
}

/// Make absolute and drop `.`/`..` without touching the filesystem.
pub fn normalize(p: &Path, cwd: &Path) -> PathBuf {
    let abs = if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
    let mut out = PathBuf::from("/");
    for c in abs.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
            Component::Normal(n) => out.push(n),
        }
    }
    out
}

/// Expand `~`, `$HOME`, `${HOME}`, `$PWD`; `None` if another expansion
/// remains (the path is not known before running).
pub fn expand(raw: &str, env: &PathEnv) -> Option<String> {
    let mut s = raw.to_string();
    if s == "~" || s.starts_with("~/") {
        s = format!("{}{}", env.home.display(), &s[1..]);
    }
    // `~user/...`: this user's home if the name matches, `/root`, else `/home/user`.
    if let Some(rest) = s.strip_prefix('~')
        && !rest.is_empty()
        && !rest.starts_with('/')
    {
        let (user, tail) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        if user.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c)) {
            let own = env.home.file_name().is_some_and(|n| n.to_string_lossy() == user);
            let home = if own { env.home.display().to_string() } else if user == "root" { "/root".into() } else { format!("/home/{user}") };
            s = format!("{home}{tail}");
        }
    }
    for (var, val) in [("$HOME", env.home.display().to_string()), ("$PWD", env.cwd.display().to_string())] {
        if let Some(rest) = s.strip_prefix(var)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            s = format!("{val}{rest}");
        }
    }
    // /proc/self/cwd is the working directory, /proc/self/root the root.
    for (link, val) in [("/proc/self/cwd", env.cwd.display().to_string()), ("/proc/thread-self/cwd", env.cwd.display().to_string()), ("/proc/self/root", String::new()), ("/proc/thread-self/root", String::new())] {
        if let Some(rest) = s.strip_prefix(link)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            s = if val.is_empty() && rest.is_empty() { "/".into() } else { format!("{val}{rest}") };
        }
    }
    if s.contains('$') || s.contains("<(…)") {
        return None;
    }
    Some(s)
}

/// A directory above a credential store: home itself, `~/.config`,
/// `~/.local/share` (copying it copies the secrets inside).
pub fn holds_secrets(raw: &str, env: &PathEnv) -> bool {
    let Some(s) = expand(raw.trim(), env) else { return false };
    let p = normalize(Path::new(&s), &env.cwd);
    let Ok(rel) = p.strip_prefix(&env.home) else { return false };
    if env.workspace.as_ref().is_some_and(|w| p.starts_with(w)) {
        return false;
    }
    let r = lower(&rel.to_string_lossy());
    r.is_empty() || HOME_SECRETS.iter().any(|x| x.starts_with(&format!("{r}/")))
}

/// Names a glob is tested against: a pattern that matches one of them reads it.
const SECRET_SAMPLES: &[&str] = &[".env", ".env.local", ".env.production", "id_rsa", "id_ed25519", "id_ecdsa", ".netrc", ".pgpass", ".git-credentials", "credentials", ".npmrc", ".pypirc"];

/// Shell glob match (`*`, `?`, `[...]` as any one char) of a single path part.
fn glob_match(pat: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pat.chars().collect(), name.chars().collect());
    fn go(p: &[char], n: &[char]) -> bool {
        match p.first() {
            None => n.is_empty(),
            Some('*') => (0..=n.len()).any(|i| go(&p[1..], &n[i..])),
            Some('?') => !n.is_empty() && go(&p[1..], &n[1..]),
            Some('[') => match p.iter().position(|c| *c == ']') {
                Some(end) => !n.is_empty() && p[1..end].contains(&n[0]) && go(&p[end + 1..], &n[1..]),
                None => n.first() == Some(&'[') && go(&p[1..], &n[1..]),
            },
            Some(c) => n.first() == Some(c) && go(&p[1..], &n[1..]),
        }
    }
    go(&p, &n)
}

/// Classify a raw path word (as written in a command or tool argument).
pub fn classify(raw: &str, env: &PathEnv) -> PathClass {
    // Some process's environment, whichever (`$p/environ` in a loop over /proc).
    if raw.trim().trim_end_matches('/').ends_with("/environ") {
        return PathClass::Secret;
    }
    // Brace expansion (`~/.{aws,ssh}/config`): the most sensitive alternative.
    if let Some(open) = raw.find('{')
        && let Some(len) = raw[open..].find('}')
        && raw[open..open + len].contains(',')
    {
        let (pre, inner, post) = (&raw[..open], &raw[open + 1..open + len], &raw[open + len + 1..]);
        let classes: Vec<PathClass> = inner.split(',').map(|alt| classify(&format!("{pre}{alt}{post}"), env)).collect();
        let rank = |c: &PathClass| [PathClass::Secret, PathClass::HomePersist, PathClass::WsGit, PathClass::WsExec].iter().position(|x| x == c).unwrap_or(usize::MAX);
        return classes.iter().min_by_key(|c| rank(c)).cloned().unwrap_or(PathClass::Dynamic);
    }
    let Some(s) = expand(raw.trim(), env) else { return PathClass::Dynamic };
    if s.is_empty() {
        return PathClass::Dynamic;
    }
    // A glob whose last part could match a well-known secret (`.en?`, `id_*`, `.git-cred*`).
    if let Some(last) = s.rsplit('/').next()
        && last.contains(['*', '?'])
        && last.chars().filter(|c| !matches!(c, '*' | '?' | '[' | ']')).count() >= 2
        && SECRET_SAMPLES.iter().any(|n| glob_match(last, n))
    {
        return PathClass::Secret;
    }
    // A glob: judge the directory it ranges over.
    let has_glob = s.contains(['*', '?', '[']);
    let (base, glob_at_base) = if has_glob {
        let cut = s.find(['*', '?', '[']).unwrap();
        let dir = &s[..s[..cut].rfind('/').map(|i| i + 1).unwrap_or(0)];
        let rest = &s[dir.len()..];
        let dir = if dir.is_empty() { "." } else { dir };
        (dir.to_string(), !rest.contains('/'))
    } else {
        (s.clone(), false)
    };
    // `homedir() + "/.ssh/id_rsa"` in code leaves "/.ssh/id_rsa": a top-level
    // dot directory is almost always half of a home path.
    if s.starts_with("/.") && !s.starts_with("/./") && !s.starts_with("/../") {
        let in_home = classify_abs(&normalize(Path::new(&format!("{}{}", env.home.display(), s)), &env.cwd), env, has_glob);
        if matches!(in_home, PathClass::Secret | PathClass::HomePersist) {
            return in_home;
        }
    }
    let p = normalize(Path::new(&base), &env.cwd);
    let class = classify_abs(&p, env, has_glob);
    if has_glob {
        // What one match looks like (`src/*.egg-info` → build output, `~/.ssh/*` → secret).
        let one: String = s.replace(['*', '?'], "").replace(['[', ']'], "");
        let c = classify_abs(&normalize(Path::new(&one), &env.cwd), env, false);
        if matches!(c, PathClass::WsArtifact | PathClass::Secret | PathClass::WsExec | PathClass::WsGit | PathClass::HomePersist) {
            return c;
        }
    }
    if has_glob && glob_at_base {
        match class {
            PathClass::WsRoot => return PathClass::WsRootGlob,
            PathClass::HomeRoot | PathClass::Root | PathClass::OtherHome => return class,
            _ => {}
        }
    }
    if has_glob && class == PathClass::WsRoot {
        return PathClass::WsRootGlob;
    }
    class
}

/// Classify an absolute, normalized path.
pub fn classify_abs(p: &Path, env: &PathEnv, dir_hint: bool) -> PathClass {
    use PathClass::*;
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if let Some(ws) = &env.workspace
        && let Ok(rel) = p.strip_prefix(ws)
    {
        if rel.as_os_str().is_empty() {
            return WsRoot;
        }
        if rel.components().any(|c| c.as_os_str() == ".git") {
            return WsGit;
        }
        if rel.components().any(|c| secret_name(&c.as_os_str().to_string_lossy())) {
            return Secret;
        }
        if exec_surface(rel) {
            return WsExec;
        }
        if artifact(rel, dir_hint) {
            return WsArtifact;
        }
        return Ws;
    }
    if secret_name(&name) || browser_profile(p) {
        return Secret;
    }
    let s = p.to_string_lossy();
    if s.starts_with("/proc/") && (s.ends_with("/environ") || s.ends_with("/mem")) {
        return Secret;
    }
    for (pre, class) in [("/tmp", Tmp), ("/dev/shm", Tmp), ("/dev/tcp", DevNet), ("/dev/udp", DevNet), ("/proc", Proc), ("/sys", Proc)] {
        if s == pre || s.starts_with(&format!("{pre}/")) {
            return class;
        }
    }
    if let Some(dev) = s.strip_prefix("/dev/") {
        return match dev {
            "null" | "stdout" | "stderr" | "stdin" | "tty" | "full" => DevStd,
            "zero" | "urandom" | "random" => DevRand,
            d if d.starts_with("fd/") || d.starts_with("pts") => DevStd,
            d if ["sd", "nvme", "mmcblk", "vd", "hd", "xvd", "dm-", "mapper", "loop", "md", "disk", "sr"].iter().any(|b| d.starts_with(b)) => DevBlock,
            _ => Other,
        };
    }
    if let Ok(rel) = p.strip_prefix(&env.home) {
        if rel.as_os_str().is_empty() {
            return HomeRoot;
        }
        if env.workspace.as_ref().is_some_and(|ws| ws.starts_with(p)) {
            return WsParent;
        }
        if starts(rel, HOME_SECRETS) || HOME_SECRET_PREFIXES.iter().any(|x| lower(&rel.to_string_lossy()).starts_with(x)) {
            // Public keys are fine to read.
            if name.ends_with(".pub") {
                return HomeDot;
            }
            return Secret;
        }
        if starts(rel, HOME_PERSIST) {
            return HomePersist;
        }
        if starts(rel, HOME_TOOLCHAIN) {
            return HomeToolchain;
        }
        if rel.to_string_lossy().starts_with('.') {
            return HomeDot;
        }
        return Home;
    }
    if s == "/" {
        return Root;
    }
    if s == "/root" || s.starts_with("/root/") || s.starts_with("/home/") || s == "/home" {
        return OtherHome;
    }
    if ["/etc/shadow", "/etc/gshadow", "/etc/doas.conf", "/etc/sudoers", "/etc/ssh/ssh_host", "/etc/NetworkManager/system-connections", "/var/lib/iwd", "/etc/wpa_supplicant", "/var/lib/NetworkManager/secret_key", "/etc/wireguard", "/etc/krb5.keytab", "/etc/ssl/private", "/etc/pki/tls/private", "/var/lib/tor", "/var/lib/i2pd", "/etc/letsencrypt/live", "/etc/letsencrypt/archive", "/etc/openvpn", "/etc/ipsec.secrets", "/etc/ppp/chap-secrets", "/root"].iter().any(|x| s.starts_with(x)) {
        return Secret;
    }
    let top = s.split('/').nth(1).unwrap_or("");
    match top {
        "etc" => SysEtc,
        "usr" | "bin" | "sbin" | "lib" | "lib64" | "lib32" | "nix" | "gnu" => Sys,
        "boot" | "efi" => SysBoot,
        "var" | "run" => SysVar,
        _ => Other,
    }
}

/// Does a shell word look like a path (for commands not known to take paths)?
pub fn looks_like_path(w: &str) -> bool {
    if w.is_empty() || w.starts_with('-') || w.contains("://") || w.len() > 300 {
        return false;
    }
    if w.starts_with('/') || w.starts_with('~') || w.starts_with("./") || w.starts_with("../") || w.starts_with("$HOME") || w == "." || w == ".." {
        return true;
    }
    if w.contains('/') && !w.contains(' ') && !w.contains('=') {
        return true;
    }
    // name.ext (and `.env.development`, `.env.production.local`)
    if w.starts_with(".env") && !w.contains(char::is_whitespace) && !w.contains('=') {
        return true;
    }
    match w.rsplit_once('.') {
        Some(("", rest)) => !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c)),
        Some((stem, ext)) => {
            !stem.is_empty() && (1..=10).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()) && !ext.chars().all(|c| c.is_ascii_digit()) && !w.contains(' ') && !w.contains('=')
        }
        None => w.starts_with('.') && w.len() > 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PathClass::*;

    /// Matching lowercases the path, so a mixed-case entry would never match.
    #[test]
    fn path_lists_are_lowercase() {
        for list in [EXEC_NAMES, EXEC_CONFIG_TOOLS, EXEC_EXTS, EXEC_DIRS, ARTIFACT_DIRS, ARTIFACT_EXTS, HOME_SECRETS, HOME_SECRET_PREFIXES, HOME_PERSIST, HOME_TOOLCHAIN, SOURCE_EXTS, KEY_FILES, ROOT_DOCS] {
            for p in list {
                assert_eq!(*p, p.to_lowercase(), "entry {p:?} is not lowercase");
            }
        }
    }

    fn env() -> PathEnv {
        PathEnv { home: "/home/dev".into(), workspace: Some("/home/dev/work/app".into()), cwd: "/home/dev/work/app".into() }
    }

    #[test]
    fn classes() {
        let e = env();
        let cases = [
            ("src/main.rs", Ws),
            (".", WsRoot),
            ("*", WsRootGlob),
            ("./*", WsRootGlob),
            ("src/*.rs", Ws),
            ("target", WsArtifact),
            ("target/debug/app", WsArtifact),
            ("node_modules/", WsArtifact),
            ("build.rs", WsExec),
            ("Makefile", WsExec),
            (".github/workflows/ci.yml", WsExec),
            (".cargo/config.toml", WsExec),
            (".git/hooks/pre-commit", WsGit),
            (".env", Secret),
            (".env.example", Ws),
            ("config/prod.env", Secret),
            ("..", WsParent),
            ("../other", Home),
            ("~", HomeRoot),
            ("~/*", HomeRoot),
            ("$HOME/.ssh/id_ed25519", Secret),
            ("~/.bashrc", HomePersist),
            ("~/.config/autostart/x.desktop", HomePersist),
            ("~/.cargo/registry/src/index/serde-1.0/src/lib.rs", HomeToolchain),
            ("~/.config/nvim/init.lua", HomePersist),
            ("~/.config/foo", HomeDot),
            ("~/Documents/a.txt", Home),
            ("/tmp/x", Tmp),
            ("/dev/null", DevStd),
            ("/dev/sda", DevBlock),
            ("/dev/tcp/1.2.3.4/80", DevNet),
            ("/etc/shadow", Secret),
            ("/etc/passwd", SysEtc),
            ("/usr/include/stdio.h", Sys),
            ("/", Root),
            ("/*", Root),
            ("/root/.ssh", OtherHome),
            ("$FOO/x", Dynamic),
            ("/home/dev/work/app/../../.ssh/id_rsa", Secret),
        ];
        for (p, want) in cases {
            assert_eq!(classify(p, &e), want, "{p}");
        }
    }

    #[test]
    fn path_shapes() {
        for w in ["src/main.rs", "main.rs", "./x", "~/.ssh", ".env", "/etc/hosts", "README.md"] {
            assert!(looks_like_path(w), "{w}");
        }
        for w in ["-rf", "https://x.io/a", "hello", "1.2", "a=b", "v1.2.3 x"] {
            assert!(!looks_like_path(w), "{w}");
        }
    }
}
