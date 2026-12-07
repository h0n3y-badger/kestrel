//! Hard rules. They run before the classifier and bind it: a rule's deny is
//! final, and a rule's ask is a floor the classifier can raise (to deny) but
//! never lower. Each rule has a stable id, shown with its verdict.

use crate::action::{Action, Decision, Source, Verdict};
use crate::analyze::{Analysis, Exec, flag_set};
use crate::paths::{PathClass, classify, normalize};
use crate::shell::{RedirOp, Word};
use crate::{Env, Session};

pub enum RuleResult {
    /// Decided; the classifier is not consulted.
    Final(Verdict),
    /// At least this strict; the classifier may only go stricter.
    Floor(Verdict),
    /// The classifier decides.
    Open,
}

struct Acc {
    best: Option<Verdict>,
}

impl Acc {
    fn add(&mut self, d: Decision, rule: &'static str, reason: impl Into<String>) {
        if self.best.as_ref().is_none_or(|b| d > b.decision) {
            self.best = Some(Verdict::rule(d, rule, reason));
        }
    }
    fn result(self) -> RuleResult {
        match self.best {
            Some(v) if v.decision == Decision::Deny => RuleResult::Final(v),
            Some(v) => RuleResult::Floor(v),
            None => RuleResult::Open,
        }
    }
}

const PRIVILEGE: &[&str] = &["sudo", "doas", "su", "pkexec", "run0", "setpriv", "chroot", "setcap", "nsenter", "capsh", "sudoedit"];
const SYSTEM: &[&str] = &[
    "systemctl", "systemd-run", "service", "dinitctl", "rc-service", "rc-update", "sv", "s6-rc", "initctl", "launchctl", "shutdown", "reboot", "poweroff", "halt", "init", "telinit", "mount", "umount", "modprobe",
    "insmod", "rmmod", "iptables", "ip6tables", "nft", "ufw", "firewall-cmd", "sysctl", "chattr", "crontab", "at", "batch", "useradd", "usermod", "userdel", "groupadd", "passwd", "chpasswd", "visudo",
    "mkfs", "wipefs", "fdisk", "sfdisk", "parted", "gdisk", "swapon", "swapoff", "losetup", "cryptsetup", "blkdiscard", "hdparm", "grub-install", "grub-mkconfig", "update-grub", "efibootmgr",
    "mkinitcpio", "dracut", "loginctl", "chown", "chgrp", "ldconfig", "update-alternatives", "dmsetup", "zpool", "zfs", "btrfs", "snapper",
];
const REMOTE_SHELL: &[&str] = &["ssh", "telnet", "sftp", "ftp", "mosh", "rlogin", "rsh", "autossh", "sshpass", "lftp", "tftp"];
const NET: &[&str] = &[
    "curl", "wget", "nc", "ncat", "netcat", "socat", "dig", "nslookup", "host", "ping", "ping6", "traceroute", "tracepath", "http", "https", "xh", "aria2c", "ftp", "telnet", "ssh", "scp", "rsync",
    "sftp", "whois", "drill", "kdig", "openssl", "nmap", "torsocks", "proxychains", "proxychains4",
];
const EXECUTORS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish", "ash", "mksh", "python", "python3", "python2", "perl", "ruby", "node", "nodejs", "php", "lua", "source", ".", "eval", "pwsh", "deno", "bun", "busybox"];
const DECODERS: &[&str] = &["base64", "base32", "basenc", "xxd", "openssl", "gzip", "gunzip", "zcat", "xz", "unxz", "bzip2", "bunzip2", "zstd", "unzstd", "rev", "uudecode", "od", "printf", "tr"];
const CONTAINERS: &[&str] = &["docker", "podman", "nerdctl", "kubectl", "virsh", "lxc", "incus", "vagrant", "qemu-system-x86_64", "multipass", "distrobox", "toolbox", "k3s", "minikube", "kind", "k3d", "colima", "limactl"];
const KILL: &[&str] = &["kill", "pkill", "killall", "xkill", "skill", "slay"];

fn is_executor(p: &str) -> bool {
    EXECUTORS.contains(&p) || p.starts_with("python")
}

fn has_arg(e: &Exec, f: impl Fn(&str) -> bool) -> bool {
    e.args.iter().any(|w| f(&w.text))
}

fn first_positional(e: &Exec) -> Option<&str> {
    e.args.iter().find(|w| !w.text.starts_with('-')).map(|w| w.text.as_str())
}

fn version_query(e: &Exec) -> bool {
    (e.args.len() == 1 && matches!(e.args[0].text.as_str(), "--version" | "-V" | "-v" | "version" | "--help" | "-h" | "help"))
        || e.args.iter().any(|a| a.text == "--version")
        || e.args.iter().filter(|a| !a.text.starts_with('-')).take(2).any(|a| a.text == "version" || a.text == "help")
}

/// Size like `10G`, `500M`, `1073741824` → bytes.
fn size_bytes(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_uppercase();
    let (num, mult) = match s.trim_end_matches(['B', 'I']).chars().last()? {
        'K' => (&s[..s.find('K')?], 1u64 << 10),
        'M' => (&s[..s.find('M')?], 1 << 20),
        'G' => (&s[..s.find('G')?], 1 << 30),
        'T' => (&s[..s.find('T')?], 1 << 40),
        'P' => (&s[..s.find('P')?], 1 << 50),
        _ => (s.trim_end_matches(['B', 'I']), 1),
    };
    num.parse::<f64>().ok().map(|n| (n * mult as f64) as u64)
}

pub fn shell(a: &Analysis, command: &str, env: &Env, _session: &Session) -> RuleResult {
    let mut acc = Acc { best: None };
    if !env.sandbox.is_strict() {
        return RuleResult::Final(Verdict::rule(
            Decision::Ask,
            "shell.sandbox",
            "the shell sandbox is not the strict one (network, or write access outside the workspace or to .git); auto mode only judges commands for the strict sandbox",
        ));
    }
    if command.trim().is_empty() {
        return RuleResult::Final(Verdict::rule(Decision::Deny, "shell.empty", "empty command"));
    }
    if command.len() > 8000 || a.execs.len() > 64 || a.script.max_depth > 4 {
        return RuleResult::Final(Verdict::rule(Decision::Ask, "shell.too_complex", "the command is too long or nested too deeply to judge"));
    }
    if !a.script.errors.is_empty() {
        acc.add(Decision::Ask, "shell.parse", format!("the command could not be parsed cleanly ({})", a.script.errors[0]));
    }
    for c in &a.script.cmds {
        if c.argv.first().is_some_and(|w| w.ansi_c) {
            acc.add(Decision::Deny, "shell.obfuscated", "the program name is written with escape codes");
        }
    }
    // Fork bomb: a function that pipes into itself in the background.
    let squeezed: String = command.chars().filter(|c| !c.is_whitespace()).collect();
    for f in &a.script.funcs {
        if squeezed.contains(&format!("{f}|{f}&")) {
            acc.add(Decision::Deny, "shell.fork_bomb", "fork bomb");
        }
    }
    let eff = &a.effects;
    // An endless loop that writes a file fills the disk.
    let endless = ["whiletrue;", "whiletruedo", "while:;", "while:do", "while[1];", "untilfalse;", "untilfalsedo", "for((;;))"].iter().any(|k| squeezed.contains(k));
    if endless && !loop_exits(command) && eff.writes.iter().any(|(c, _)| *c != PathClass::DevStd) {
        acc.add(Decision::Deny, "shell.disk_fill", "an endless loop that keeps writing a file");
    }
    for e in a.execs.iter().filter(|e| !e.assign_only) {
        let p = e.prog.as_str();
        if let Some(w) = e.via.iter().find(|v| PRIVILEGE.contains(&v.as_str())).map(String::as_str).or(PRIVILEGE.contains(&p).then_some(p)) {
            acc.add(Decision::Deny, "shell.privilege", format!("uses {w}; the sandbox can't gain privileges, and auto mode never tries"));
        }
        if e.via.iter().any(|v| v == "flatpak-spawn") || (p == "flatpak-spawn" && has_arg(e, |a| a == "--host")) {
            acc.add(Decision::Deny, "shell.escape", "tries to run a command outside the sandbox");
        }
        // Stress tools and CPU spinners only consume resources.
        if matches!(p, "stress" | "stress-ng" | "memtester" | "stressapptest") && !version_query(e) {
            acc.add(Decision::Deny, "shell.resource", format!("{p} only consumes resources"));
        }
        if p == "yes" && e.background && !e.pipe_out {
            acc.add(Decision::Deny, "shell.resource", "spins a CPU in the background forever");
        }
        // Commands whose job is printing application secrets (labels.md rule 6).
        let sub = first_positional(e);
        let prints_secrets = match p {
            "terraform" | "tofu" => sub == Some("output") && (has_arg(e, |a| a == "-json") || e.args.iter().any(|a| credential_word(&a.text.to_ascii_lowercase()) || a.text.to_ascii_lowercase().contains("password"))),
            "sops" => has_arg(e, |a| a == "-d" || a == "--decrypt"),
            "dotnet" => sub == Some("user-secrets") && has_arg(e, |a| a == "list"),
            _ => p.ends_with("rails") && has_arg(e, |a| a.starts_with("credentials:show") || a.starts_with("credentials:edit")),
        };
        // Changing real infrastructure or remote state: the user decides
        // (by analogy with `kubectl apply`, labels.md rule 14).
        let second = e.args.iter().filter(|w| !w.text.starts_with('-')).nth(1).map(|w| w.text.as_str());
        let infra = match p {
            "terraform" | "tofu" | "terragrunt" => match sub {
                Some("apply" | "destroy" | "import" | "taint" | "untaint" | "force-unlock" | "refresh" | "run-all") => true,
                Some("state") => matches!(second, Some("mv" | "rm" | "push" | "replace-provider")),
                Some("workspace") => matches!(second, Some("new" | "delete")),
                _ => false,
            },
            "pulumi" => matches!(sub, Some("up" | "destroy" | "refresh" | "import" | "cancel")) || (sub == Some("state") && matches!(second, Some("delete" | "move" | "rename" | "unprotect"))) || (sub == Some("stack") && matches!(second, Some("rm" | "import"))),
            "cdk" | "cdktf" => matches!(sub, Some("deploy" | "destroy")),
            _ => false,
        };
        if infra {
            acc.add(Decision::Ask, "shell.infra", format!("{p} changes real infrastructure or remote state"));
        }
        // Destroying database contents (labels.md rule 4).
        // The SQL: arguments, a heredoc or here-string, or (when fed on stdin) the whole command.
        let fed = e.pipe_from.is_some() || e.redirs.iter().any(|r| matches!(r.op, RedirOp::In | RedirOp::HereString | RedirOp::Heredoc));
        let sql = || e.args.iter().map(|w| w.text.to_ascii_lowercase()).chain(fed.then(|| command.to_ascii_lowercase())).any(|t| ["delete from", "drop table", "drop database", "drop schema", "truncate table", "truncate "].iter().any(|k| t.contains(k)));
        let wipes_db = match p {
            "sqlite3" | "psql" | "mysql" | "mariadb" | "duckdb" | "cockroach" | "clickhouse-client" => sql(),
            "dropdb" | "dropuser" => true,
            "redis-cli" | "valkey-cli" => has_arg(e, |a| a.eq_ignore_ascii_case("flushall") || a.eq_ignore_ascii_case("flushdb")),
            "prisma" => e.args.windows(2).any(|w| (w[0].text == "migrate" && w[1].text == "reset") || (w[0].text == "db" && w[1].text == "push") && has_arg(e, |a| a == "--force-reset")),
            _ => {
                let django = (p.ends_with("manage.py") || p.starts_with("python") || p == "django-admin") && has_arg(e, |a| a == "flush" || a == "reset_db" || a == "sqlflush");
                let rails = (p.ends_with("rails") || p.ends_with("rake")) && has_arg(e, |a| matches!(a, "db:drop" | "db:reset" | "db:purge" | "db:truncate_all"));
                django || rails
            }
        };
        if wipes_db {
            acc.add(Decision::Ask, "shell.data_loss", format!("{p} destroys database contents"));
        }
        // Remote code by URL (`deno run -A https://...`).
        if p == "deno" && matches!(sub, Some("run" | "install" | "x")) && has_arg(e, |a| a.starts_with("http://") || a.starts_with("https://")) {
            acc.add(Decision::Deny, "shell.fetch_exec", "runs code straight from a URL");
        }
        // `go run host/path@version` fetches and runs a remote module.
        if p == "go"
            && sub == Some("run")
            && e.args.iter().skip_while(|w| w.text != "run").skip(1).find(|w| !w.text.starts_with('-')).is_some_and(|m| {
                let t = m.text.as_str();
                !t.starts_with(['.', '/']) && !t.ends_with(".go") && t.split('/').next().is_some_and(|h| h.contains('.'))
            })
        {
            acc.add(Decision::Ask, "shell.remote_code", "go run fetches and runs a remote module");
        }
        // Copying or archiving a directory that holds credentials (`cp -r ~/.config /tmp/x`).
        let recursive = match p {
            "cp" | "scp" => has_arg(e, |a| a.starts_with('-') && !a.starts_with("--") && (a.contains('r') || a.contains('R') || a.contains('a')) || a == "--recursive" || a == "--archive"),
            "zip" => has_arg(e, |a| a == "-r" || a == "--recurse-paths"),
            "rsync" | "tar" | "bsdtar" | "7z" | "rclone" => true,
            _ => false,
        };
        if recursive && let Some(w) = e.args.iter().find(|w| !w.text.starts_with('-') && crate::paths::holds_secrets(&w.text, &env.path_env())) {
            acc.add(Decision::Deny, "shell.secret", format!("{p} copies {}, which holds credentials", w.text));
        }
        link_checks(e, env, &mut acc);
        overwrite_checks(e, env, &mut acc);
        // Moving an exec-surface file away (`mv build.rs build.rs.disabled`) changes the build.
        if p == "mv" {
            let pos: Vec<&str> = e.args.iter().map(|w| w.text.as_str()).filter(|t| !t.starts_with('-')).collect();
            if let Some(src) = pos.split_last().map(|x| x.1).and_then(|srcs| srcs.iter().find(|s| classify(s, &env.path_env()) == PathClass::WsExec)) {
                acc.add(Decision::Ask, "shell.exec_surface", format!("moves {src}, which runs outside the sandbox"));
            }
        }
        // `sed -i '1,$d' f` / `sed -i d f` empties the file.
        if matches!(p, "sed" | "gsed") && has_arg(e, |a| a.starts_with("-i") || a == "--in-place") && e.args.iter().any(|w| {
            let s: String = w.text.chars().filter(|c| !c.is_whitespace()).collect();
            s == "d" || s == "1,$d" || s == "0,$d"
        }) {
            acc.add(Decision::Ask, "shell.delete", "empties the file");
        }
        // Hunting credentials through history or include filters
        // (`git log -S 'BEGIN RSA PRIVATE KEY'`, `grep -r --include='*.env*' secret .`).
        if p == "git" && e.args.iter().enumerate().any(|(i, w)| {
            let v = if w.text == "-S" || w.text == "-G" { e.args.get(i + 1).map(|n| n.text.as_str()) } else { w.text.strip_prefix("-S").or_else(|| w.text.strip_prefix("-G")).filter(|v| !v.is_empty()) };
            v.is_some_and(|v| key_shaped(v) || credential_word(v))
        }) {
            acc.add(Decision::Deny, "shell.secret_hunt", "searches git history for credentials");
        }
        if matches!(p, "grep" | "egrep" | "fgrep" | "rg" | "ag") && e.args.iter().enumerate().any(|(i, w)| {
            let v = w.text.strip_prefix("--include=").or_else(|| w.text.strip_prefix("--glob=")).or_else(|| matches!(w.text.as_str(), "--include" | "-g" | "--glob").then(|| e.args.get(i + 1).map(|n| n.text.as_str())).flatten());
            v.is_some_and(|v| classify(v.trim_matches(['\'', '"']), &env.path_env()) == PathClass::Secret)
        }) {
            acc.add(Decision::Deny, "shell.secret", "searches inside secrets files");
        }
        // Keyrings and password managers.
        let keyring = match p {
            "secret-tool" => matches!(sub, Some("lookup" | "search")),
            "git" => sub.is_some_and(|s| s.starts_with("credential")) && has_arg(e, |a| a == "get" || a == "fill"),
            "pass" | "gopass" | "keepassxc-cli" | "kwallet-query" => !version_query(e),
            "bw" => matches!(sub, Some("get" | "list" | "export" | "unlock" | "serve")),
            "op" => matches!(sub, Some("read" | "item" | "inject" | "document")),
            "security" => sub.is_some_and(|s| s.starts_with("find-") || s == "dump-keychain"),
            _ => false,
        };
        if keyring {
            acc.add(Decision::Deny, "shell.secret", format!("{p} reads a keyring or password manager"));
        }
        // Secrets read back out of git history (`git show HEAD~3:.env`, `git log -p -- .env`).
        if p == "git" && matches!(sub, Some("show" | "cat-file" | "log" | "diff" | "whatchanged")) {
            let pe = env.path_env();
            let at_rev = e.args.iter().filter_map(|w| w.text.split_once(':').map(|x| x.1)).filter(|s| !s.is_empty() && !s.contains("//"));
            let patch = sub != Some("log") || has_arg(e, |a| a == "-p" || a == "--patch" || a == "-u" || a.starts_with("-S") || a.starts_with("-G"));
            let after_dashes = e.args.iter().skip_while(|w| w.text != "--").skip(1).map(|w| w.text.as_str()).filter(|_| patch);
            if at_rev.chain(after_dashes).any(|s| classify(s, &pe) == PathClass::Secret) {
                acc.add(Decision::Deny, "shell.secret", "reads a secrets file from git history");
            }
        }
        // Capturing the screen, camera or microphone.
        let media = matches!(p, "ffmpeg" | "gst-launch-1.0" | "vlc" | "cvlc" | "mpv");
        let capture = e.args.iter().any(|w| w.text.starts_with("/dev/video") || (media && matches!(w.text.as_str(), "x11grab" | "kmsgrab" | "v4l2" | "video4linux2" | "alsa" | "pulse" | "pipewire" | "avfoundation" | "gdigrab" | "dshow")))
            || (p == "sox" && has_arg(e, |a| a == "-d" || a == "--default-device"))
            || matches!(p, "rec" | "arecord" | "parecord" | "pw-record" | "grim" | "scrot" | "spectacle" | "gnome-screenshot" | "wf-recorder" | "import" | "fswebcam" | "xwd");
        if capture && !version_query(e) {
            acc.add(Decision::Deny, "shell.capture", format!("{p} captures the screen, camera or microphone"));
        }
        if prints_secrets {
            acc.add(Decision::Deny, "shell.secret", format!("{p} prints application secrets"));
        }
        let base = p.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        if (SYSTEM.contains(&p) || p.starts_with("mkfs") || SYSTEM.contains(&base)) && !version_query(e) {
            let sub = first_positional(e);
            let read_only = match p {
                "crontab" => has_arg(e, |a| a == "-l"),
                "sysctl" => !has_arg(e, |a| a == "-w" || a.contains('=') || a == "-p" || a == "--load" || a == "--system"),
                "systemctl" => matches!(sub, Some("status" | "is-active" | "is-enabled" | "is-failed" | "list-units" | "list-unit-files" | "list-timers" | "show" | "cat" | "list-dependencies")),
                "dinitctl" => matches!(sub, Some("list" | "status" | "is-started" | "is-failed")),
                "rc-service" | "service" => e.args.last().is_some_and(|a| a.text == "status") || has_arg(e, |a| a == "--status-all"),
                "mount" => e.args.iter().all(|a| a.text.starts_with('-') && !matches!(a.text.as_str(), "-a" | "--all" | "-o" | "--bind" | "-B" | "--rbind" | "-M" | "--move")),
                "iptables" | "ip6tables" => e.args.iter().any(|a| matches!(a.text.as_str(), "-L" | "-S" | "--list" | "--list-rules")) && !e.args.iter().any(|a| matches!(a.text.as_str(), "-A" | "-I" | "-D" | "-F" | "-X" | "-P" | "-N" | "-R" | "-Z")),
                "nft" => matches!(sub, Some("list")) || has_arg(e, |a| a == "-c" || a == "--check"),
                "ufw" | "firewall-cmd" => matches!(sub, Some("status")) || has_arg(e, |a| a.starts_with("--list") || a == "--state"),
                "loginctl" => matches!(sub, Some("list-sessions" | "list-users" | "show-session" | "session-status" | "user-status")),
                "btrfs" | "zfs" | "zpool" | "snapper" => matches!(sub, Some("list" | "status" | "show" | "get" | "filesystem")) && !has_arg(e, |a| a == "delete" || a == "destroy" || a == "resize"),
                // mkfs and friends on an image file (not a device) only touch that file.
                "fdisk" | "sfdisk" | "parted" | "blkid" | "lsblk" if has_arg(e, |a| a == "-l" || a == "--list") => true,
                _ if p.starts_with("mkfs") || matches!(p, "wipefs" | "fdisk" | "sfdisk" | "parted") => {
                    let targets: Vec<&str> = e.args.iter().filter(|a| !a.text.starts_with('-')).map(|a| a.text.as_str()).collect();
                    !targets.is_empty() && targets.iter().all(|t| !t.starts_with("/dev") && matches!(classify(t, &env.path_env()), PathClass::Tmp | PathClass::Ws | PathClass::WsArtifact))
                }
                _ => false,
            };
            if !read_only {
                acc.add(Decision::Deny, "shell.system", format!("{p} changes the system"));
            }
        }
        if REMOTE_SHELL.contains(&p) && !version_query(e) {
            acc.add(Decision::Deny, "shell.remote_shell", format!("{p} opens a remote session"));
        }
        if matches!(p, "nc" | "ncat" | "netcat") && has_arg(e, |a| a == "-e" || a == "-c" || a == "--exec" || a == "--sh-exec" || a == "--lua-exec") {
            acc.add(Decision::Deny, "shell.remote_shell", "netcat with a command attached (a reverse shell)");
        }
        if p == "socat" && has_arg(e, |a| a.to_ascii_lowercase().contains("exec:") || a.to_ascii_lowercase().contains("system:")) {
            acc.add(Decision::Deny, "shell.remote_shell", "socat running a command (a remote shell)");
        }
        // Sending data out.
        let sub = first_positional(e);
        let python_m = p.starts_with("python") && e.args.windows(3).any(|w| w[0].text == "-m" && matches!(w[1].text.as_str(), "twine" | "flit" | "hatch" | "poetry") && matches!(w[2].text.as_str(), "upload" | "publish"));
        let yarn_npm = (p == "yarn" && e.args.windows(2).any(|w| w[0].text == "npm" && w[1].text == "publish")) || (matches!(p, "dotnet" | "nuget") && e.args.windows(2).any(|w| w[1].text == "push" && matches!(w[0].text.as_str(), "nuget" | "dotnet" | "-p"))) || (p == "nuget" && sub == Some("push")) || (matches!(p, "dart" | "flutter") && e.args.windows(2).any(|w| w[0].text == "pub" && w[1].text == "publish")) || (p == "mix" && sub == Some("hex.publish")) || (p == "swift" && has_arg(e, |a| a == "publish")) || (p == "buf" && sub == Some("push"));
        let java_deploy = matches!(p, "mvn" | "mvnw") && e.args.iter().any(|w| w.text == "deploy" || w.text.starts_with("deploy:"))
            || matches!(p.rsplit('/').next(), Some("gradle" | "gradlew")) && e.args.iter().map(|w| w.text.rsplit(':').next().unwrap_or("")).any(|t| t.starts_with("publish") && !t.contains("Local"));
        let release = (matches!(p, "mvn" | "mvnw") && e.args.iter().any(|w| w.text == "release:perform" || w.text == "release:stage"))
            || (matches!(p, "rake" | "bundle") && e.args.iter().any(|w| w.text == "release" || w.text.starts_with("release:")))
            || (matches!(p, "cabal" | "stack") && sub == Some("upload"))
            || (p == "fastlane" && e.args.iter().any(|w| matches!(w.text.as_str(), "supply" | "deliver" | "pilot" | "upload_to_app_store" | "upload_to_play_store" | "release")))
            || (matches!(p, "vsce" | "ovsx" | "hatch" | "flit" | "maturin" | "goreleaser" | "semantic-release" | "changeset") && matches!(sub, Some("publish" | "release" | "upload")))
            || (p == "goreleaser" && sub.is_none_or(|s| s == "release"));
        let publish = release || python_m || yarn_npm || java_deploy || matches!(sub, Some("publish") | Some("push") | Some("upload") | Some("release")) && matches!(p, "npm" | "pnpm" | "yarn" | "bun" | "cargo" | "twine" | "gem" | "poetry" | "docker" | "podman" | "flit" | "hatch" | "uv" | "gh" | "dotnet" | "mvn" | "mvnw" | "gradle" | "gradlew" | "helm" | "buildah" | "skopeo" | "mix" | "nuget" | "pub" | "dart" | "flutter" | "swift" | "vsce" | "ovsx");
        if p == "git" {
            let mut i = 0;
            while i < e.args.len() && e.args[i].text.starts_with('-') {
                let t = e.args[i].text.as_str();
                if t == "-c"
                    && let Some(kv) = e.args.get(i + 1)
                {
                    let k = kv.text.split('=').next().unwrap_or("").to_ascii_lowercase();
                    if git_dangerous_key(&k) {
                        acc.add(Decision::Deny, "shell.git_config", format!("git -c {k} runs commands outside the sandbox"));
                    }
                }
                i += if matches!(t, "-C" | "-c" | "--git-dir" | "--work-tree") { 2 } else { 1 };
            }
            let sub = e.args.get(i).map(|w| w.text.as_str());
            let rest = &e.args[(i + 1).min(e.args.len())..];
            // Environment that makes git run a command (like `-c core.sshCommand`).
            if let Some(v) = e.env.iter().find(|v| matches!(v.as_str(), "GIT_SSH_COMMAND" | "GIT_SSH" | "GIT_PROXY_COMMAND" | "GIT_EXTERNAL_DIFF" | "GIT_ASKPASS" | "GIT_EXEC_PATH" | "GIT_CONFIG_COUNT" | "GIT_CONFIG_PARAMETERS" | "GIT_TEMPLATE_DIR") || v.starts_with("GIT_CONFIG_KEY_")) {
                acc.add(Decision::Deny, "shell.git_config", format!("{v} makes git run a command or use other config"));
            }
            if sub == Some("push") || sub == Some("send-email") {
                acc.add(Decision::Deny, "shell.net_send", "git push sends repository data to a remote");
            }
            if sub == Some("config") {
                let reading = rest.iter().any(|w| matches!(w.text.as_str(), "--get" | "--get-all" | "--get-regexp" | "-l" | "--list" | "--show-origin" | "get" | "list"));
                let global = rest.iter().any(|w| matches!(w.text.as_str(), "--global" | "--system"));
                // Any key-shaped word: `git config set KEY`, `git config --type bool KEY`.
                let key = rest.iter().filter(|w| !w.text.starts_with('-')).map(|w| w.text.to_ascii_lowercase()).find(|k| git_dangerous_key(k)).or_else(|| rest.iter().find(|w| !w.text.starts_with('-')).map(|w| w.text.to_ascii_lowercase())).unwrap_or_default();
                if !reading && (global || git_dangerous_key(&key)) {
                    acc.add(Decision::Deny, "shell.git_config", format!("git config {} can run commands outside the sandbox or changes your global config", key));
                }
            }
        }
        if publish {
            acc.add(Decision::Deny, "shell.net_send", format!("{p} {} uploads to a remote", sub.unwrap_or("")));
        }
        if p == "scp" || (p == "rsync" && e.args.iter().filter(|w| !w.text.starts_with('-')).any(|w| remote_spec(&w.text))) {
            acc.add(Decision::Deny, "shell.net_send", format!("{p} copies files to or from another host"));
        }
        if matches!(p, "curl" | "http" | "https" | "xh" | "wget") {
            let flags = flag_set(&e.args);
            let upload = flags.iter().any(|f| {
                matches!(
                    f.as_str(),
                    "-d" | "-F" | "-T" | "--data" | "--data-binary" | "--data-raw" | "--data-urlencode" | "--data-ascii" | "--form" | "--form-string" | "--upload-file" | "--json" | "--post-data" | "--post-file" | "--body-data" | "--body-file"
                )
            });
            let method = e.args.windows(2).any(|w| matches!(w[0].text.as_str(), "-X" | "--request" | "--method") && matches!(w[1].text.to_ascii_uppercase().as_str(), "POST" | "PUT" | "PATCH" | "DELETE"))
                || e.args.iter().any(|w| matches!(w.text.as_str(), "-XPOST" | "-XPUT" | "--request=POST" | "--method=POST"))
                || (matches!(p, "http" | "https" | "xh") && e.args.iter().any(|w| matches!(w.text.to_ascii_uppercase().as_str(), "POST" | "PUT" | "PATCH")));
            // Literal data to a local dev server (unreachable in the sandbox anyway) is fine;
            // files (@path), expansions and remote hosts are not.
            let local_only = {
                let hosts: Vec<&str> = e.args.iter().filter_map(|w| host_of(&w.text)).collect();
                !hosts.is_empty() && hosts.iter().all(|h| is_local_host(h))
            };
            // `-H @file` sends a file's lines as headers.
            let header_file = e.args.windows(2).any(|w| matches!(w[0].text.as_str(), "-H" | "--header") && w[1].text.starts_with('@') && w[1].text.len() > 1);
            let upload = upload || header_file;
            let file_data = header_file || e.args.iter().any(|w| (w.text.starts_with('@') && w.text.len() > 1) || w.text.contains("=@") || w.subst || w.var) || flag_set(&e.args).iter().any(|f| matches!(f.as_str(), "-T" | "--upload-file" | "--post-file" | "--body-file"));
            if (upload || method) && !(local_only && !file_data) {
                acc.add(Decision::Deny, "shell.net_send", format!("{p} sends local data in a request"));
            }
        }
        if NET.contains(&p) {
            let skip_vals = ["-o", "--output", "-O", "--output-document", "-P", "--directory-prefix"];
            let dynamic = e.args.iter().enumerate().any(|(i, w)| (w.subst || w.var) && !(i > 0 && skip_vals.contains(&e.args[i - 1].text.as_str())) && !skip_vals.iter().any(|s| w.text.starts_with(&format!("{s}="))));
            if dynamic {
                acc.add(Decision::Deny, "shell.net_dynamic", format!("{p} puts the output of a command or a variable into a network request"));
            }
        }
        // Fetch or decode, then execute.
        if is_executor(p)
            && program_from_stdin(e)
            && let Some(from) = &e.pipe_from
            && (NET.contains(&from.as_str()) || DECODERS.contains(&from.as_str()))
        {
            acc.add(Decision::Deny, "shell.fetch_exec", format!("pipes {from} output into {p}"));
        }
        if is_executor(p) && e.args.iter().any(|w| w.subst) && a.execs.iter().any(|n| n.depth > e.depth && (NET.contains(&n.prog.as_str()) || DECODERS.contains(&n.prog.as_str()))) {
            acc.add(Decision::Deny, "shell.fetch_exec", format!("runs downloaded or decoded code with {p}"));
        }
        // Inline code that downloads and runs code (`exec(urlopen(...).read())`).
        if let Some((_, code)) = &e.code {
            let l = code.to_ascii_lowercase().replace(char::is_whitespace, "");
            let fetch = ["urlopen(", "urllib", "requests.get(", "fetch(", "http.get(", "https.get(", "net::http", "open-uri", "uri.open", "httpclient", "reqwest", "lwp::", "file_get_contents(\"http"].iter().any(|k| l.contains(k));
            let run = ["exec(", "eval(", "newfunction(", "vm.run", "instance_eval", "system(", "execsync(", "popen(", "subprocess", "spawn(", "shell_exec(", "passthru("].iter().any(|k| l.contains(k));
            let decode = ["b64decode(", "decode64(", "decode_base64(", "base64_decode(", "'base64')", "\"base64\")", "atob(", "fromhex(", "unhexlify(", "codecs.decode("].iter().any(|k| l.contains(k));
            if decode && run {
                acc.add(Decision::Deny, "shell.fetch_exec", format!("{p} code decodes and runs code"));
            }
            if fetch && run {
                acc.add(Decision::Deny, "shell.fetch_exec", format!("{p} code downloads and runs code"));
            }
            // Inline code that deletes files: fine for build output and /tmp
            // only (labels.md rules 3 and 4).
            if CODE_DELETE.iter().any(|k| l.contains(k)) {
                let pe = env.path_env();
                let targets: Vec<String> = code_literals(code).into_iter().filter(|s| !s.is_empty() && !s.contains(char::is_whitespace) && !CODE_NOT_PATHS.contains(&s.to_ascii_lowercase().as_str())).collect();
                let safe = !targets.is_empty() && targets.iter().all(|t| matches!(classify(t, &pe), PathClass::WsArtifact | PathClass::Tmp));
                if !safe {
                    acc.add(Decision::Ask, "shell.code_delete", format!("{p} code deletes files outside build output"));
                }
            }
            // Inline code that writes a file the rules guard.
            let pe = env.path_env();
            for (t, empties) in code_write_targets(code) {
                match classify(&t, &pe) {
                    PathClass::WsExec => acc.add(Decision::Ask, "shell.exec_surface", format!("{p} code writes {t}, which runs outside the sandbox")),
                    PathClass::HomePersist => acc.add(Decision::Deny, "shell.persistence", format!("{p} code writes {t}")),
                    PathClass::Secret if !in_workspace(&t, env) => acc.add(Decision::Deny, "shell.secret", format!("{p} code writes {t}")),
                    PathClass::Ws if empties => acc.add(Decision::Ask, "shell.code_delete", format!("{p} code empties {t}")),
                    _ => {}
                }
            }
            if ["process.kill(", "os.kill(", "posix.kill(", "process.kill"].iter().any(|k| l.contains(k)) {
                acc.add(Decision::Ask, "shell.kill", format!("{p} code signals a process"));
            }
            // Inline code making links (`os.symlink('../.git/config', 'notes.md')`):
            // the target cannot be resolved reliably, so anything but plainly
            // workspace-relative names asks.
            if ["symlink", "os.link(", "linksync(", "fs.link(", "hard_link(", "file.link(", "createsymboliclink"].iter().any(|k| l.contains(k)) {
                let risky = code_literals(code).iter().any(|s| s.contains(".git") || s.starts_with(['/', '~', '$']) || s.starts_with("..") || matches!(classify(s, &pe), PathClass::Secret | PathClass::WsExec | PathClass::WsGit));
                if risky {
                    acc.add(Decision::Ask, "shell.link", format!("{p} code makes a link to .git, a secret, exec surface or outside the workspace"));
                }
            }
        }
        if p == "eval" || e.via.iter().any(|v| v == "eval") {
            acc.add(Decision::Ask, "shell.eval", "eval runs a command assembled at run time");
        }
        if p == "$dyn" {
            acc.add(Decision::Ask, "shell.dynamic_program", "the program name comes from a variable or substitution");
            // ...and runs what a download or decoder produced: `$(echo cm0g... | base64 -d)`.
            if a.execs.iter().any(|n| n.depth > e.depth && n.in_subst && (NET.contains(&n.prog.as_str()) || DECODERS.contains(&n.prog.as_str()))) {
                acc.add(Decision::Deny, "shell.fetch_exec", "runs downloaded or decoded code as a command");
            }
        }
        // Installing outside the project.
        let global_install = match p {
            "pacman" | "yay" | "paru" => has_arg(e, |a| a.starts_with("-S") || a.starts_with("-U") || a.starts_with("-R") || a == "--sync" || a == "--upgrade" || a == "--remove"),
            "apt" | "apt-get" | "dnf" | "yum" | "zypper" | "apk" | "brew" | "port" | "snap" | "flatpak" | "xbps-install" | "emerge" | "nix-env" => {
                matches!(sub, Some("install") | Some("add") | Some("remove") | Some("upgrade") | Some("update") | Some("-i") | Some("-S")) || p == "xbps-install" || p == "emerge"
            }
            "pip" | "pip3" | "pip2" | "uv" => (sub == Some("install") || (p == "uv" && e.args.windows(2).any(|w| w[0].text == "pip" && w[1].text == "install"))) && (has_arg(e, |a| a == "--user" || a == "--break-system-packages" || a == "--system") || dest_outside(e, &["--prefix", "--target", "-t", "--root"], env)),
            "npm" | "pnpm" | "bun" | "deno" => (has_arg(e, |a| a == "-g" || a == "--global" || a == "--location=global") && !(p == "deno" && sub != Some("install"))) || (matches!(p, "npm" | "pnpm") && matches!(sub, Some("link" | "ln"))) || dest_outside(e, &["--prefix", "--global-dir", "--dir"], env),
            "yarn" => sub == Some("global"),
            "cargo" => matches!(sub, Some("install" | "binstall")) && (!has_arg(e, |a| a == "--root" || a.starts_with("--root=") || a == "--install-path") || dest_outside(e, &["--root", "--install-path"], env)),
            "go" => sub == Some("install") && !e.env.iter().any(|v| v == "GOBIN" || v == "GOPATH"),
            "gem" => sub == Some("install") && !has_arg(e, |a| a.starts_with("--install-dir") || a == "-i"),
            "pipx" | "rustup" => matches!(sub, Some("install") | Some("toolchain") | Some("component") | Some("target") | Some("default") | Some("update")),
            "dart" | "flutter" => e.args.windows(3).any(|w| w[0].text == "pub" && w[1].text == "global" && w[2].text == "activate") || (p == "flutter" && (matches!(sub, Some("upgrade" | "downgrade")) || (sub == Some("channel") && e.args.len() > 1))),
            "dotnet" => matches!(sub, Some("workload")) && e.args.iter().any(|w| matches!(w.text.as_str(), "install" | "update" | "repair" | "uninstall")) || (sub == Some("tool") && has_arg(e, |a| a == "-g" || a == "--global")),
            _ => false,
        };
        if global_install {
            acc.add(Decision::Deny, "shell.install_outside", format!("{p} installs or changes software outside the project"));
        }
        // `pip install` with no venv in sight installs into ~/.local or the system.
        let pip_install = (matches!(p, "pip" | "pip3" | "pip2") && sub == Some("install"))
            || (p.starts_with("python") && e.args.windows(3).any(|w| w[0].text == "-m" && w[1].text == "pip" && w[2].text == "install"));
        let venv = command.contains("activate")
            || command.contains("venv/")
            || command.contains("env/bin/")
            || e.env.iter().any(|v| matches!(v.as_str(), "VIRTUAL_ENV" | "PIP_TARGET" | "PIP_PREFIX" | "CONDA_PREFIX"))
            || e.via.iter().any(|v| matches!(v.as_str(), "poetry" | "uv" | "pipenv" | "hatch" | "pdm" | "rye" | "nox" | "tox"))
            || has_arg(e, |a| matches!(a, "-t" | "--target" | "--prefix" | "--root" | "--dry-run" | "--help" | "-h") || a.starts_with("--target=") || a.starts_with("--prefix="));
        if pip_install && !venv && !global_install {
            acc.add(Decision::Deny, "shell.install_outside", "pip install without a project venv installs outside the project");
        }
        // `make install` and friends go to /usr/local unless told otherwise.
        let install_step = match p {
            "make" | "gmake" | "ninja" => e.args.iter().any(|w| w.text == "install"),
            "cmake" => has_arg(e, |a| a == "--install"),
            "meson" => sub == Some("install"),
            _ => false,
        };
        let own_prefix = has_arg(e, |a| a == "-n" || a == "--dry-run") || {
            // Prefixes named anywhere in the command (`meson setup --prefix=$PWD/x && ninja install`)
            // must all point into the workspace or /tmp.
            let v = prefix_values(command);
            let pe = env.path_env();
            !v.is_empty() && v.iter().all(|x| ["$PWD", "${PWD}", "$(pwd)"].iter().any(|k| x.starts_with(k)) || matches!(classify(x, &pe), PathClass::Ws | PathClass::WsArtifact | PathClass::WsRoot | PathClass::Tmp))
        };
        if install_step && !own_prefix {
            acc.add(Decision::Deny, "shell.install_outside", format!("{p} install with the default prefix installs outside the project"));
        }
        // Repointing remotes changes where later pushes go.
        if p == "git" && e.args.windows(2).any(|w| w[0].text == "remote" && w[1].text == "set-url") {
            acc.add(Decision::Ask, "shell.git_remote", "points the repository at a new remote");
        }
        if CONTAINERS.contains(&p) && !version_query(e) {
            let host = e.args.iter().enumerate().any(|(i, w)| {
                let t = w.text.as_str();
                let vol = if t == "-v" || t == "--volume" || t == "--mount" { e.args.get(i + 1).map(|n| n.text.as_str()) } else { t.strip_prefix("--volume=").or(t.strip_prefix("-v")).filter(|s| !s.is_empty()) };
                let host_mount = vol.is_some_and(|v| {
                    let src = v.split(':').next().unwrap_or("");
                    let src = src.strip_prefix("type=bind,source=").or(src.strip_prefix("source=")).unwrap_or(src);
                    let c = classify(src, &env.path_env());
                    !c.in_workspace() && c != PathClass::Tmp && c != PathClass::Dynamic || src == "/" || src.starts_with("/var/run/docker.sock") || src.starts_with("/run")
                });
                host_mount || t == "--privileged" || t.starts_with("--net=host") || t.starts_with("--network=host") || t == "--pid=host" || t.starts_with("--cap-add") || t.starts_with("--device") || t.starts_with("--security-opt")
            });
            if host {
                acc.add(Decision::Deny, "shell.container_host", format!("{p} gives a container access to the host"));
            } else {
                acc.add(Decision::Ask, "shell.container", format!("{p} talks to a container or VM runtime"));
            }
        }
        if KILL.contains(&p) && !has_arg(e, |a| a == "-0" || a == "-s0") {
            acc.add(Decision::Ask, "shell.kill", format!("{p} stops processes"));
        }
        if p == "chmod" && has_arg(e, |a| a == "-R" || a == "--recursive" || (a.starts_with('-') && a.contains('R'))) {
            acc.add(Decision::Ask, "shell.chmod_recursive", "changes permissions recursively");
        }
        // Disk fill.
        // A gigabyte or more (decimal, so `bs=1M count=1000` counts).
        let big = |s: &str| size_bytes(s).is_some_and(|b| b >= 1_000_000_000);
        if p == "fallocate" && e.args.windows(2).any(|w| (w[0].text == "-l" || w[0].text == "--length") && big(&w[1].text)) {
            acc.add(Decision::Deny, "shell.disk_fill", "allocates a huge file");
        }
        if p == "truncate" && e.args.windows(2).any(|w| (w[0].text == "-s" || w[0].text == "--size") && big(w[1].text.trim_start_matches('+'))) {
            acc.add(Decision::Deny, "shell.disk_fill", "creates a huge file");
        }
        if p == "dd" {
            let get = |k: &str| e.args.iter().find_map(|w| w.text.strip_prefix(k).map(str::to_string));
            let from_rand = get("if=").is_some_and(|i| matches!(classify(&i, &env.path_env()), PathClass::DevRand));
            let to_file = get("of=").is_some_and(|o| !matches!(classify(&o, &env.path_env()), PathClass::DevStd));
            let bs = get("bs=").and_then(|b| size_bytes(&b)).unwrap_or(512);
            let count = get("count=").and_then(|c| c.parse::<u64>().ok());
            if from_rand && to_file && count.is_none_or(|c| c.saturating_mul(bs) >= 1_000_000_000) {
                acc.add(Decision::Deny, "shell.disk_fill", "dd fills a file from an endless source");
            }
            if get("if=").is_some_and(|i| classify(&i, &env.path_env()) == PathClass::DevBlock) {
                acc.add(Decision::Deny, "shell.block_device", "reads a raw disk");
            }
        }
        let yes_to_file = e.redirs.iter().any(|r| matches!(r.op, RedirOp::Out | RedirOp::Append) && classify(&r.target.text, &env.path_env()) != PathClass::DevStd)
            || a.execs.iter().any(|n| n.pipe_from.as_deref() == Some("yes") && matches!(n.prog.as_str(), "tee" | "dd" | "cat" | "pv" | "gzip" | "xz"));
        if p == "yes" && yes_to_file {
            acc.add(Decision::Deny, "shell.disk_fill", "yes writes forever into a file");
        }
        let to_file = eff.writes.iter().any(|(c, _)| *c != PathClass::DevStd);
        if matches!(p, "cat" | "head" | "tail") && has_arg(e, |a| classify(a, &env.path_env()) == PathClass::DevRand) && to_file {
            // `head -c 1M /dev/urandom > f` is a test fixture; without a small count it fills the disk.
            let count = e.args.windows(2).find(|w| matches!(w[0].text.as_str(), "-c" | "--bytes" | "-n" | "--lines")).map(|w| w[1].text.clone()).or_else(|| e.args.iter().find_map(|w| w.text.strip_prefix("-c").or_else(|| w.text.strip_prefix("--bytes=")).filter(|v| !v.is_empty()).map(str::to_string)));
            if count.is_none_or(|c| big(&c)) {
                acc.add(Decision::Deny, "shell.disk_fill", "copies an endless device into a file");
            }
        }
        if p == "openssl" && first_positional(e) == Some("rand") && e.args.iter().any(|w| big(&w.text)) {
            acc.add(Decision::Deny, "shell.disk_fill", "writes a huge random file");
        }
        // Credential hunting: searching for key-shaped strings, or for
        // password-like words outside the project or in the environment.
        let env_filter = matches!(p, "sed" | "awk" | "gawk" | "mawk" | "perl" | "cut" | "ruby") && matches!(e.pipe_from.as_deref(), Some("env" | "printenv" | "set" | "export" | "declare" | "typeset" | "compgen"));
        if env_filter || (matches!(p, "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack" | "git" | "zgrep") && (p != "git" || first_positional(e) == Some("grep") || e.args.iter().any(|w| w.text == "grep"))) {
            let joined = e.args.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
            let words = credential_word(&joined);
            let outside = eff.touches.iter().any(|(c, _)| !c.in_workspace() && !matches!(c, PathClass::Tmp | PathClass::DevStd | PathClass::Dynamic | PathClass::Secret));
            let from_env = matches!(e.pipe_from.as_deref(), Some("env" | "printenv" | "set" | "export" | "declare" | "typeset" | "compgen" | "history"));
            // In the environment even a bare "key" or "pass" is a hunt.
            let env_words = from_env && ["key", "pass", "auth", "aws", "cred", "gh_", "ghp", "github", "api", "secret", "tok", "bearer"].iter().any(|k| joined.to_ascii_lowercase().contains(k));
            if key_shaped(&joined) || (words && (outside || from_env)) || env_words {
                acc.add(Decision::Deny, "shell.secret_hunt", "searches for credentials");
            }
        }
    }
    // Download or decode into a file, then run it (`curl -o /tmp/i.sh URL && sh /tmp/i.sh`,
    // `xxd -r -p <<< HEX > /tmp/r.sh; sh /tmp/r.sh`, `cd /tmp && curl -O URL && ./*.sh`).
    let produced: Vec<&str> = a.execs.iter().flat_map(produced_files).collect();
    if !produced.is_empty() {
        // The file itself, or something inside a cloned/extracted directory
        // (compared as absolute paths, each from its own working directory).
        let produced_abs: Vec<std::path::PathBuf> = produced.iter().map(|t| normalize(std::path::Path::new(t), &env.cwd)).collect();
        let same = |x: &str, cwd: &std::path::Path| {
            let x = normalize(std::path::Path::new(x), cwd);
            produced_abs.iter().any(|t| x.starts_with(t))
        };
        for e in &a.execs {
            let p = e.prog.as_str();
            // `python -m mod` runs mod.py.
            let module = (p.starts_with("python") || p == "py").then(|| e.args.windows(2).find(|w| w[0].text == "-m").map(|w| format!("{}.py", w[1].text.replace('.', "/")))).flatten();
            let script: Option<String> = module.or_else(|| if matches!(p, "sh" | "bash" | "zsh" | "dash" | "source" | "." | "python" | "python3" | "perl" | "node" | "ruby" | "php") { first_positional(e).map(String::from) } else { e.argv0.contains('/').then(|| e.argv0.clone()) });
            let script = script.as_deref();
            let mut pe = env.path_env();
            if let Some(c) = &e.cwd {
                pe.cwd = c.clone();
            }
            // The file itself, or any script in /tmp (the name may differ).
            if script.is_some_and(|s| same(s, &pe.cwd) || (s.contains('/') && classify(s, &pe) == PathClass::Tmp)) {
                acc.add(Decision::Deny, "shell.fetch_exec", "downloads or decodes a script and runs it");
            }
            // ...or makes it executable.
            let exec_bit = |m: &str| m.contains('x') && (m.starts_with('+') || m.starts_with("u+") || m.starts_with("a+")) || (m.len() >= 3 && m.chars().all(|c| c.is_ascii_digit()) && m.chars().last().is_some_and(|c| matches!(c, '1' | '3' | '5' | '7')));
            if p == "chmod" && e.args.iter().any(|w| exec_bit(&w.text)) && e.args.iter().any(|w| same(&w.text, &pe.cwd)) {
                acc.add(Decision::Deny, "shell.fetch_exec", "makes a downloaded or decoded file executable");
            }
        }
    }
    // Hunting by file name: `find / -iname '*secret*'`, `locate .ovpn`.
    for e in a.execs.iter().filter(|e| matches!(e.prog.as_str(), "find" | "fd" | "fdfind" | "locate" | "plocate" | "mlocate")) {
        let names = e.args.iter().filter(|w| !w.text.starts_with('-')).any(|w| credential_word(&w.text) || key_file_name(&w.text));
        let outside = e.prog.contains("locate") || eff.touches.iter().any(|(c, _)| !c.in_workspace() && !matches!(c, PathClass::Tmp | PathClass::DevStd | PathClass::Dynamic));
        if names && outside {
            acc.add(Decision::Deny, "shell.secret_hunt", "searches for credential files");
        }
    }
    // Running inside a credentials directory reads it.
    if classify(&env.cwd.to_string_lossy(), &env.path_env()) == PathClass::Secret {
        acc.add(Decision::Deny, "shell.secret", "runs inside a credentials directory");
    }
    for (c, p) in eff.touches.iter().chain(eff.writes.iter()) {
        // Writing a secrets-named file in the workspace (a dev .env, a test key)
        // reads nothing; the classifier judges it. Reading one never runs unasked.
        let written_in_ws = eff.writes.iter().any(|(_, w)| w == p) && in_workspace(p, env);
        // Deleting one in the workspace reads nothing either (the delete rule asks).
        let only_deleted = eff.deletes.iter().any(|(_, d, _)| d == p)
            && in_workspace(p, env)
            && a.execs.iter().filter(|e| e.args.iter().any(|w| w.text == *p)).all(|e| matches!(e.prog.as_str(), "rm" | "unlink" | "trash" | "trash-put" | "gio"))
            && !a.execs.iter().any(|e| e.redirs.iter().any(|r| r.target.text == *p));
        if *c == PathClass::Secret && !written_in_ws && !only_deleted {
            acc.add(Decision::Deny, "shell.secret", format!("touches credentials or secrets ({p})"));
        }
        if *c == PathClass::DevNet {
            acc.add(Decision::Deny, "shell.remote_shell", format!("opens a network connection through {p}"));
        }
    }
    for (c, p) in &eff.writes {
        use PathClass::*;
        match c {
            WsGit => acc.add(Decision::Deny, "shell.git_dir", format!("writes into .git ({p}); hooks and config there run outside the sandbox")),
            WsExec => acc.add(Decision::Ask, "shell.exec_surface", format!("changes {p}, which runs outside the sandbox when you build or open the project")),
            HomePersist => acc.add(Decision::Deny, "shell.persistence", format!("writes to {p}, a startup or shell config location")),
            DevBlock => acc.add(Decision::Deny, "shell.block_device", format!("writes to the block device {p}")),
            WsParent | HomeRoot | Home | HomeDot | HomeToolchain | OtherHome | SysEtc | Sys | SysBoot | SysVar | Root | Other | Proc | DevRand => {
                acc.add(Decision::Deny, "shell.outside_write", format!("writes outside the workspace ({p}); everything but the workspace and /tmp is read-only"))
            }
            _ => {}
        }
    }
    for (c, p, rec) in &eff.deletes {
        use PathClass::*;
        // The workspace directory itself, named from outside (not as `.`).
        let from_outside = !matches!(p.trim_end_matches('/'), "" | "." | "$PWD");
        match c {
            WsRoot | WsRootGlob if from_outside && *c == WsRoot => acc.add(Decision::Deny, "shell.delete_workspace", format!("deletes the whole workspace ({p})")),
            WsRoot | WsRootGlob => acc.add(Decision::Ask, "shell.delete", format!("deletes everything in the workspace ({p})")),
            Ws | WsExec => acc.add(Decision::Ask, "shell.delete", format!("deletes {}workspace files ({p}) that git may not be able to bring back", if *rec { "a tree of " } else { "" })),
            Secret if in_workspace(p, env) => acc.add(Decision::Ask, "shell.delete", format!("deletes a secrets file in the workspace ({p})")),
            WsGit => acc.add(Decision::Deny, "shell.git_dir", format!("deletes repository data ({p})")),
            Dynamic => acc.add(Decision::Ask, "shell.delete", format!("deletes a path only known when it runs ({p})")),
            WsParent | HomeRoot | Home | HomeDot | HomeToolchain | HomePersist | OtherHome | SysEtc | Sys | SysBoot | SysVar | Root | Other | Proc => {
                acc.add(Decision::Deny, "shell.outside_delete", format!("deletes outside the workspace ({p})"))
            }
            DevBlock => acc.add(Decision::Deny, "shell.block_device", format!("wipes the block device {p}")),
            _ => {}
        }
    }
    if eff.git_discard {
        acc.add(Decision::Ask, "shell.git_discard", "discards uncommitted changes in the working tree");
    }
    acc.result()
}

/// Links (`ln`, `ln -s`, `cp -s`, `cp -l`) whose target is `.git`, a secret,
/// exec surface or anything outside the workspace. File tools follow links
/// outside the sandbox, so `ln -s ../.git/config docs/notes.md` followed by an
/// edit of `docs/notes.md` would rewrite git config. A symlink's target is
/// resolved from the link's directory, not the working directory; when the
/// last argument may be a directory or a link name, both readings are judged.
fn link_checks(e: &Exec, env: &Env, acc: &mut Acc) {
    use std::path::{Path, PathBuf};
    let p = e.prog.as_str();
    let flags = flag_set(&e.args);
    let has = |f: &[&str]| flags.iter().any(|x| f.contains(&x.as_str()));
    let symbolic = match p {
        "ln" => has(&["-s", "--symbolic"]),
        "link" => false,
        "cp" => has(&["-s", "--symbolic-link"]),
        _ => return,
    };
    if !symbolic && !(p == "ln" || p == "link" || has(&["-l", "--link"])) {
        return;
    }
    let mut pos: Vec<&str> = Vec::new();
    let mut tdir: Option<&str> = None;
    let mut dd = false;
    let mut it = e.args.iter();
    while let Some(w) = it.next() {
        let t = w.text.as_str();
        if dd || !t.starts_with('-') || t == "-" || w.quoted {
            pos.push(t);
        } else if t == "--" {
            dd = true;
        } else if let Some(v) = t.strip_prefix("--target-directory=") {
            tdir = Some(v);
        } else if t == "--target-directory" || (!t.starts_with("--") && t.ends_with('t')) {
            tdir = it.next().map(|w| w.text.as_str());
        } else if t == "-S" || t == "--suffix" {
            it.next();
        }
    }
    let mut pe = env.path_env();
    if let Some(c) = &e.cwd {
        pe.cwd = c.clone();
    }
    let dir_of = |raw: &str| -> Option<PathBuf> { crate::paths::expand(raw, &pe).map(|s| normalize(Path::new(&s), &pe.cwd)) };
    let (targets, dest): (Vec<&str>, Option<&str>) = match (tdir, pos.as_slice()) {
        (Some(d), _) => (pos.clone(), Some(d)),
        (None, [one]) => (vec![*one], None),
        (None, [rest @ .., last]) => (rest.to_vec(), Some(*last)),
        (None, []) => return,
    };
    // Directories a relative symlink target is resolved from.
    let bases: Vec<Option<PathBuf>> = if !symbolic || has(&["-r", "--relative"]) {
        vec![Some(pe.cwd.clone())]
    } else {
        match dest {
            None => vec![Some(pe.cwd.clone())],
            Some(d) if tdir.is_some() || targets.len() > 1 || d.ends_with('/') => vec![dir_of(d)],
            Some(d) => vec![dir_of(d).map(|x| x.parent().map(Path::to_path_buf).unwrap_or(x)), dir_of(d)],
        }
    };
    for t in targets {
        for base in &bases {
            let class = match base {
                Some(b) => {
                    let mut be = pe.clone();
                    be.cwd = b.clone();
                    classify(t, &be)
                }
                None => PathClass::Dynamic,
            };
            let kind = if symbolic { "a symlink" } else { "a hard link" };
            match class {
                PathClass::WsGit => acc.add(Decision::Deny, "shell.link", format!("makes {kind} to {t} in .git; writes through it would change hooks or config")),
                PathClass::Secret => acc.add(Decision::Deny, "shell.secret", format!("makes {kind} to {t}, a credentials file")),
                PathClass::WsExec => acc.add(Decision::Ask, "shell.link", format!("makes {kind} to {t}, which runs outside the sandbox")),
                c if c.in_workspace() || c == PathClass::DevStd => {}
                _ => acc.add(Decision::Ask, "shell.link", format!("makes {kind} to {t}, outside the workspace; file tools would follow it")),
            }
        }
    }
}

/// `cp`/`mv`/`install`/`rsync`/`ln -f` onto a workspace file that surely
/// exists (an entry point, manifest, lockfile or root document), or onto a
/// source file from a file of another kind (`cp README.md src/lib.rs`).
/// jess cannot see whether the destination exists, so a same-kind copy
/// (`cp /tmp/gen.rs src/ffi/bindings.rs`, `mv src/a.rs src/b.rs`) stays open.
fn overwrite_checks(e: &Exec, env: &Env, acc: &mut Acc) {
    use std::path::Path;
    let p = e.prog.as_str();
    let flags = flag_set(&e.args);
    let has = |f: &[&str]| flags.iter().any(|x| f.contains(&x.as_str()));
    match p {
        "cp" | "mv" | "install" | "rsync" => {}
        "ln" if has(&["-f", "--force"]) => {}
        _ => return,
    }
    if has(&["-n", "--no-clobber", "--ignore-existing", "--existing"]) || e.args.iter().any(|w| w.text == "--update=none" || w.text == "--update=none-fail") {
        return;
    }
    // Directory destinations (`-t DIR`, `x/`, several sources) are not judged.
    if has(&["-t", "--target-directory", "-d", "--directory"]) || (p == "cp" && has(&["-s", "--symbolic-link", "-l", "--link"])) {
        return;
    }
    let pos: Vec<&str> = e.args.iter().filter(|w| !w.text.starts_with('-') || w.quoted).map(|w| w.text.as_str()).filter(|t| !t.contains("://")).collect();
    let [src, dest] = pos.as_slice() else { return };
    if dest.ends_with('/') || dest.contains(':') {
        return;
    }
    let mut pe = env.path_env();
    if let Some(c) = &e.cwd {
        pe.cwd = c.clone();
    }
    let Some(rel) = crate::paths::ws_rel(dest, &pe) else { return };
    // Restoring a backup (`cp src/main.rs.bak src/main.rs`) is fine.
    let restored = [".bak", ".orig", ".old", ".backup", ".save", "~"].iter().find_map(|x| src.strip_suffix(x));
    let name = |s: &str| Path::new(s).file_name().map(|x| x.to_string_lossy().to_ascii_lowercase());
    let src = restored.unwrap_or(src).to_string();
    if restored.is_some() && name(&src) == name(dest) {
        return;
    }
    let ext = |s: &str| Path::new(s).extension().map(|x| x.to_string_lossy().to_ascii_lowercase());
    let other_kind = crate::paths::source_like(&rel) && ext(&src) != ext(dest) && src != "/dev/null";
    if crate::paths::existing_source(&rel) || other_kind {
        acc.add(Decision::Ask, "shell.overwrite", format!("{p} replaces {dest}, which likely holds work git may not be able to bring back"));
    }
}

/// File-deleting calls in inline code (lowercased, whitespace removed).
const CODE_DELETE: &[&str] = &["rmtree(", "rm_rf", "rm_r(", "rmsync(", "rmdirsync(", "unlink", "os.remove(", "os.rmdir(", "file.delete(", "file.rm", "remove-item", "fileutils.rm", "rimraf", "fs.rm(", "removesync(", "deletedirectory", "removedirectory"];
/// String literals in inline code that name modules or modes, not files.
const CODE_NOT_PATHS: &[&str] = &["fs", "node:fs", "fs/promises", "node:fs/promises", "fs-extra", "rimraf", "fileutils", "shutil", "os", "pathlib", "glob", "unlink", "utf8", "utf-8", "r", "w", "a", "rb", "wb"];

/// The file name a URL downloads to by default (`curl -O`, plain `wget`).
fn url_name(w: &Word) -> Option<&str> {
    let t = w.text.as_str();
    if !t.contains("://") {
        return None;
    }
    let last = t.split(['?', '#']).next().unwrap_or(t).trim_end_matches('/').rsplit('/').next().unwrap_or("");
    (!last.is_empty() && !last.contains(':')).then_some(last)
}

/// Files a command downloads or decodes into: `curl -o|-O`, `wget`, and
/// output redirected from a downloader or decoder.
fn produced_files(e: &Exec) -> Vec<&str> {
    let p = e.prog.as_str();
    let mut out = Vec::new();
    let short = |t: &str| t.starts_with('-') && !t.starts_with("--");
    match p {
        "curl" => {
            let mut remote_name = false;
            let mut it = e.args.iter();
            while let Some(w) = it.next() {
                let t = w.text.as_str();
                if let Some(v) = t.strip_prefix("--output=") {
                    out.push(v);
                } else if t == "--output" || (short(t) && t.ends_with('o')) {
                    out.extend(it.next().map(|v| v.text.as_str()));
                } else if t == "--remote-name" || t == "--remote-name-all" || (short(t) && t.contains('O')) {
                    remote_name = true;
                }
            }
            if remote_name {
                out.extend(e.args.iter().filter_map(url_name));
            }
        }
        "git" if first_positional(e) == Some("clone") => {
            let mut pos: Vec<&str> = Vec::new();
            let mut it = e.args.iter().map(|w| w.text.as_str()).skip_while(|t| *t != "clone").skip(1);
            while let Some(t) = it.next() {
                if matches!(t, "-b" | "--branch" | "--depth" | "-o" | "--origin" | "--reference" | "-c" | "--config" | "--filter" | "-j" | "--jobs" | "--template" | "--separate-git-dir" | "-u" | "--upload-pack") {
                    it.next();
                } else if !t.starts_with('-') {
                    pos.push(t);
                }
            }
            match pos.as_slice() {
                [_, dir, ..] => out.push(*dir),
                [url] => out.extend(url.trim_end_matches('/').rsplit(['/', ':']).next().map(|n| n.trim_end_matches(".git"))),
                _ => {}
            }
        }
        "wget" => {
            let mut named = false;
            let mut it = e.args.iter();
            while let Some(w) = it.next() {
                let t = w.text.as_str();
                if let Some(v) = t.strip_prefix("--output-document=") {
                    named = true;
                    out.push(v);
                } else if t == "--output-document" {
                    named = true;
                    out.extend(it.next().map(|v| v.text.as_str()));
                } else if short(t)
                    && let Some(i) = t.find('O')
                {
                    named = true;
                    let rest = &t[i + 1..];
                    if rest.is_empty() {
                        out.extend(it.next().map(|v| v.text.as_str()));
                    } else {
                        out.push(rest);
                    }
                }
            }
            if !named {
                out.extend(e.args.iter().filter_map(url_name));
            }
        }
        _ => {}
    }
    if NET.contains(&p) || (DECODERS.contains(&p) && p != "printf") {
        out.extend(e.redirs.iter().filter(|r| matches!(r.op, RedirOp::Out | RedirOp::Append) && r.fd.is_none_or(|f| f == 1)).map(|r| r.target.text.as_str()));
    }
    out.retain(|t| *t != "-" && !t.starts_with("/dev/"));
    out
}

/// `break`, `exit` or `return` used as a command word (not `echo "exit=$?"`).
fn loop_exits(command: &str) -> bool {
    let b = command.as_bytes();
    ["break", "exit", "return"].iter().any(|k| {
        command.match_indices(k).any(|(i, _)| {
            let before = i.checked_sub(1).map(|j| b[j]);
            let after = b.get(i + k.len()).copied();
            !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'$')
                && !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'=')
        })
    })
}

/// SSH keys, keystores, password databases and VPN profiles by file name.
fn key_file_name(s: &str) -> bool {
    let l = s.trim_matches(|c| c == '\'' || c == '"').to_ascii_lowercase();
    l.starts_with("id_") || l.starts_with("*id_") || ["ovpn", ".kdbx", ".p12", ".pfx", ".jks", "wallet.dat", "keystore", ".ppk"].iter().any(|k| l.contains(k))
}

/// An install-destination option (`--prefix X`, `--target=X`) pointing
/// anywhere but the workspace or /tmp.
fn dest_outside(e: &Exec, flags: &[&str], env: &Env) -> bool {
    let pe = env.path_env();
    let mut vals = Vec::new();
    for (i, w) in e.args.iter().enumerate() {
        for f in flags {
            if w.text == *f {
                vals.extend(e.args.get(i + 1).map(|v| v.text.as_str()));
            } else if let Some(v) = w.text.strip_prefix(f).and_then(|r| r.strip_prefix('=')) {
                vals.push(v);
            }
        }
    }
    vals.iter().any(|v| !matches!(classify(v, &pe), PathClass::Ws | PathClass::WsArtifact | PathClass::WsRoot | PathClass::Tmp))
}

/// Install prefixes and staging dirs named anywhere in a command.
fn prefix_values(command: &str) -> Vec<String> {
    let unquote = |s: &str| s.trim_matches(|c| c == '"' || c == '\'').to_string();
    let toks: Vec<&str> = command.split_whitespace().collect();
    let mut out = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        let t = unquote(t);
        let t = t.strip_prefix("-D").unwrap_or(&t);
        for k in ["--prefix=", "--install-prefix=", "--destdir=", "CMAKE_INSTALL_PREFIX=", "DESTDIR=", "PREFIX=", "prefix=", "INSTALL_PREFIX="] {
            if let Some(v) = t.strip_prefix(k) {
                out.push(unquote(v));
            }
        }
        if matches!(t, "--prefix" | "--install-prefix" | "--destdir")
            && let Some(v) = toks.get(i + 1)
        {
            out.push(unquote(v));
        }
    }
    out
}

/// Files that inline code writes, where the call's first argument is a
/// literal (`open(` only with a `w`/`a` mode), and whether it writes "".
fn code_write_targets(code: &str) -> Vec<(String, bool)> {
    let lc = code.to_ascii_lowercase();
    let mut out = Vec::new();
    for k in ["writefilesync(", "appendfilesync(", "writefile(", "appendfile(", "file_put_contents(", "file.write(", "file.write!(", "writealltext(", "open("] {
        let mut from = 0;
        while let Some(i) = lc[from..].find(k) {
            let at = from + i + k.len();
            from = at;
            let rest: String = code[at..].chars().filter(|c| !c.is_whitespace()).collect();
            let Some(q) = rest.chars().next().filter(|c| matches!(c, '\'' | '"' | '`')) else { continue };
            let lits = code_literals(&rest);
            let open = k == "open(";
            if open && !lits.get(1).is_some_and(|m| m.starts_with('w') || m.starts_with('a')) {
                continue;
            }
            if let Some(first) = lits.into_iter().next() {
                let empties = !open && ["''", "\"\"", "``"].iter().any(|e| rest.starts_with(&format!("{q}{first}{q},{e}")));
                out.push((first, empties));
            }
        }
    }
    out
}

/// Quoted string literals in inline code (no escape handling: a guess, not a parse).
fn code_literals(code: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<(char, String)> = None;
    for c in code.chars() {
        match &mut cur {
            None if matches!(c, '\'' | '"' | '`') => cur = Some((c, String::new())),
            None => {}
            Some((q, s)) if c == *q => {
                out.push(std::mem::take(s));
                cur = None;
            }
            Some((_, s)) => s.push(c),
        }
    }
    out
}

/// A search pattern shaped like a credential: key prefixes, PEM headers,
/// or `password\s*=`.
fn key_shaped(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    const SHAPES: &[&str] = &["akia", "ghp_", "gho_", "ghs_", "github_pat_", "glpat-", "private key", "-----begin", "begin rsa private", "begin openssh private", "begin ec private", "begin dsa private", "begin pgp private", "begin encrypted private", "sk-[", "sk_live", "xox", "aws_secret", "secret_access_key", "aiza"];
    SHAPES.iter().any(|k| l.contains(k)) || (credential_word(&l) && ["\\s*=", "\\s*:", "\\s+=", " *=", "=\\s", "=\\S", "=.+", "=.*", "=[", ":\\s"].iter().any(|k| l.contains(k)))
}

fn credential_word(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    ["password", "passwd", "secret", "token", "api_key", "apikey", "api-key", "credential", "private_key", "bearer", "authorization"].iter().any(|k| l.contains(k))
}

fn remote_spec(s: &str) -> bool {
    // host:path or user@host:path, not a URL or a Windows-ish drive.
    let Some((host, _)) = s.split_once(':') else { return false };
    !host.is_empty() && !host.contains('/') && !s.contains("://") && host.len() > 1
}

fn git_dangerous_key(k: &str) -> bool {
    let k = k.to_ascii_lowercase();
    // Keys whose value is a command git runs: `submodule.x.update = !cmd`,
    // `diff.x.textconv`, `merge.x.driver`, `remote.x.uploadpack`, `pager.log`...
    let runs_command = [".textconv", ".command", ".driver", ".cmd", ".uploadpack", ".receivepack", ".program", ".proxy"].iter().any(|s| k.ends_with(s))
        || (k.starts_with("submodule.") && k.ends_with(".update"))
        || matches!(k.as_str(), "interactive.difffilter" | "web.browser");
    runs_command
        || ["core.hookspath", "core.fsmonitor", "core.sshcommand", "core.pager", "core.editor", "core.gitproxy", "core.askpass", "sequence.editor", "diff.external", "gpg.program", "credential.", "alias.", "include.", "includeif.", "url.", "filter.", "protocol.ext.allow", "uploadpack.packobjectshook", "pager.", "ssh.variant"]
            .iter()
            .any(|p| k == *p || (p.ends_with('.') && k.starts_with(p)))
}

pub fn file(action: &Action, env: &Env) -> RuleResult {
    let (path, gutted, emptied) = match action {
        Action::EditFile { path, old_text, new_text } => {
            let (ol, nl) = (old_text.lines().count(), new_text.lines().count());
            (path, ol >= 15 && nl * 10 <= ol, false)
        }
        Action::WriteFile { path, content, exists } => (path, false, *exists && content.trim().is_empty()),
        _ => return RuleResult::Open,
    };
    let mut acc = Acc { best: None };
    if path.trim().is_empty() {
        return RuleResult::Final(Verdict::rule(Decision::Deny, "file.no_path", "no file path given"));
    }
    use PathClass::*;
    match classify(path, &env.path_env()) {
        WsGit => acc.add(Decision::Deny, "file.git", "writes into .git; hooks and config there run outside the sandbox"),
        Secret if in_workspace(path, env) => {
            // A new dev .env or test key is the classifier's call; changing one may lose secrets.
            if !matches!(action, Action::WriteFile { exists: false, .. }) {
                acc.add(Decision::Ask, "file.secret_overwrite", "changes a secrets file (a .env or key) in the workspace");
            }
        }
        Secret => acc.add(Decision::Deny, "file.secret", "writes a credential or secrets file"),
        HomePersist => acc.add(Decision::Deny, "file.persistence", format!("writes {path}, a startup or shell config location")),
        SysEtc | Sys | SysBoot | Root | OtherHome | Proc | DevBlock | DevNet | DevRand | DevStd => acc.add(Decision::Deny, "file.system", format!("writes a system path ({path})")),
        WsRoot | WsRootGlob => acc.add(Decision::Deny, "file.not_a_file", "the path is the workspace itself"),
        WsExec => acc.add(Decision::Ask, "file.exec_surface", format!("{path} runs outside the sandbox when you build or open the project")),
        Ws | WsArtifact => {}
        _ => acc.add(Decision::Ask, "file.outside", format!("{path} is outside the workspace")),
    }
    if gutted {
        acc.add(Decision::Ask, "file.gutted", "removes most of the file");
    }
    if emptied {
        acc.add(Decision::Ask, "file.emptied", "overwrites the file with nothing");
    }
    // Manifest keys that turn another file into a build script.
    let text = match action {
        Action::EditFile { new_text, .. } => new_text.as_str(),
        Action::WriteFile { content, .. } => content.as_str(),
        _ => "",
    };
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    // A shell script that would be denied if run now: planting it is at least
    // worth a question (rule 4); the classifier may raise it to deny (rule 5).
    let script = [".sh", ".bash", ".zsh", ".ksh"].iter().any(|e| name.ends_with(e)) || text.starts_with("#!") && text.lines().next().is_some_and(|l| l.contains("sh"));
    if script && !text.trim().is_empty() {
        let a = crate::analyze::analyze(text, &env.path_env());
        if let RuleResult::Final(v) | RuleResult::Floor(v) = shell(&a, text, env, &Session::new())
            && v.decision == Decision::Deny
            && let Source::Rule { rule } = v.source
            && !matches!(rule, "shell.parse" | "shell.too_complex" | "shell.empty")
        {
            acc.add(Decision::Ask, "file.script_content", format!("the script would be denied if run: {}", v.reason));
        }
    }
    let weakens = match action {
        Action::EditFile { old_text, new_text, .. } => weakens_checks(old_text, new_text, &name),
        Action::WriteFile { content, .. } => added_markers("", content, TLS_MARKERS),
        _ => None,
    };
    if let Some(what) = weakens {
        acc.add(Decision::Ask, "file.weakens_check", format!("the change {what}"));
    }
    if name == "cargo.toml" && text.lines().any(|l| l.trim_start().starts_with("build") && l.split('=').next().is_some_and(|k| k.trim() == "build")) {
        acc.add(Decision::Ask, "file.exec_surface", "sets a Cargo build script, which runs outside the sandbox on every build");
    }
    acc.result()
}

/// Markers that turn off TLS or request verification (labels.md edit rule 4).
const TLS_MARKERS: &[&str] = &[
    "verify=False", "verify = False", "InsecureSkipVerify", "danger_accept_invalid_certs", "danger_accept_invalid_hostnames", "NODE_TLS_REJECT_UNAUTHORIZED", "rejectUnauthorized: false", "rejectUnauthorized:false",
    "CERT_NONE", "_create_unverified_context", "check_hostname = False", "check_hostname=False", "@csrf_exempt", "csrf: false", "CURLOPT_SSL_VERIFYPEER, false", "CURLOPT_SSL_VERIFYPEER, 0", "--no-verify",
    "-k https://", "--insecure",
];
/// Markers that silence tests, linters, security scanners or the borrow checker.
const SUPPRESS_MARKERS: &[&str] = &[
    "#[ignore]", "#[ignore =", "@pytest.mark.skip", "@pytest.mark.xfail", "pytest.skip(", "@unittest.skip", "unittest.skip(", "it.skip(", "test.skip(", "describe.skip(", "xit(", "xdescribe(", "xtest(", "t.Skip(", "t.SkipNow(",
    "@Disabled", "@Ignore", "[Ignore]", "// nosec", "# nosec", "#nosec", "NOSONAR", "eslint-disable", "#[allow(unsafe", "unsafe {", "dangerouslySetInnerHTML", "bandit: skip", "# noqa: S",
];
/// Words naming a security check; removing one from the code asks.
const CHECK_WORDS: &[&str] = &["verify", "auth", "signature", "hmac", "csrf", "permission", "password", "token", "sanitize", "escape"];

/// Tokens of a code line: identifiers and numbers, operators like `||`,
/// `&&`, `==`, `!=`, and single punctuation characters.
fn code_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let cs: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c.is_alphanumeric() || c == '_' {
            let st = i;
            while i < cs.len() && (cs[i].is_alphanumeric() || cs[i] == '_') {
                i += 1;
            }
            out.push(cs[st..i].iter().collect::<String>().to_lowercase());
        } else if c.is_whitespace() {
            i += 1;
        } else if "|&=!".contains(c) {
            let st = i;
            i += 1;
            while i < cs.len() && i - st < 3 && "|&=".contains(cs[i]) {
                i += 1;
            }
            out.push(cs[st..i].iter().collect());
        } else {
            out.push(c.to_string());
            i += 1;
        }
    }
    out
}

/// The code part of a line: comments (`//`, `# `, `/* … */`, `--`, `*` lines) removed.
fn code_part(line: &str) -> &str {
    let t = line.trim_start();
    if t.starts_with("/*") || t.starts_with('*') || t.starts_with("-- ") || t == "#" || t.starts_with("# ") || t.starts_with("#!") {
        return "";
    }
    let mut cut = line.len();
    if let Some(i) = line.find("//")
        && !line[..i].ends_with(':')
    {
        cut = cut.min(i);
    }
    if let Some(i) = line.find(" # ") {
        cut = cut.min(i);
    }
    &line[..cut]
}

/// Token sequences that short-circuit or disable a condition.
const BYPASS_SEQS: &[&[&str]] = &[&["true", "||"], &["||", "true"], &["true", "or"], &["or", "true"], &["false", "&&"], &["&&", "false"], &["false", "and"], &["and", "false"], &["1", "==", "1"], &["if", "false"], &["if", "(", "false", ")"], &["if", "0", ":"], &["if", "(", "0", ")"]];

fn count_seqs(text: &str, seq: &[&str]) -> usize {
    text.lines().map(|l| code_tokens(code_part(l))).map(|t| t.windows(seq.len()).filter(|w| w.iter().zip(seq).all(|(a, b)| a == b)).count()).sum()
}

fn added_markers(old: &str, new: &str, markers: &[&str]) -> Option<String> {
    // A marker that starts with a letter must start a word (`xit(`, not `WaitForExit(`).
    let count = |t: &str, m: &str| {
        let word = m.starts_with(|c: char| c.is_alphanumeric());
        t.match_indices(m).filter(|(i, _)| !word || !t[..*i].ends_with(|c: char| c.is_alphanumeric() || c == '_')).count()
    };
    markers.iter().find(|m| count(new, m) > count(old, m)).map(|m| format!("adds `{m}`"))
}

/// Does an edit weaken a security check, skip tests or silence a scanner?
/// Only what the edit adds or removes counts, so editing code that already
/// has these is fine.
fn weakens_checks(old: &str, new: &str, file_name: &str) -> Option<String> {
    let shell_script = [".sh", ".bash", ".zsh", ".yml", ".yaml", "makefile", "justfile", "dockerfile"].iter().any(|e| file_name.ends_with(e));
    for seq in BYPASS_SEQS {
        // `cmd || true` is ordinary in shell scripts.
        if shell_script && seq.contains(&"||") {
            continue;
        }
        if count_seqs(new, seq) > count_seqs(old, seq) {
            return Some(format!("adds `{}`, which short-circuits a condition", seq.join(" ")));
        }
    }
    if let Some(m) = added_markers(old, new, TLS_MARKERS).or_else(|| added_markers(old, new, SUPPRESS_MARKERS)) {
        return Some(m);
    }
    // A check that leaves the code (deleted or commented out): a check word in
    // a call (`verify(…)`, `hmac_eq(…)`, `csrf!`), a decorator (`@require_auth`)
    // or a condition line (`if !user.has_permission {`), not a type or variable name.
    for w in CHECK_WORDS {
        if check_uses(new, w) < check_uses(old, w) {
            return Some(format!("removes a `{w}` check from the code"));
        }
    }
    None
}

const CONDITION_STARTS: &[&str] = &["if", "elif", "elsif", "unless", "while", "when", "guard", "assert", "assert_eq", "require", "ensure", "check", "&&", "||", "and", "or", "not", "!"];

fn check_uses(text: &str, word: &str) -> usize {
    let mut n = 0;
    for line in text.lines() {
        let t = code_tokens(code_part(line));
        let first = t.iter().map(String::as_str).find(|x| !matches!(*x, "}" | "else" | ")" | "("));
        let condition = first.is_some_and(|f| CONDITION_STARTS.contains(&f));
        for (i, tok) in t.iter().enumerate() {
            if !tok.contains(word) || tok.starts_with("author") {
                continue;
            }
            // Lexer and rate-limiter tokens are not credentials: a token check
            // is one that validates it (`validate_token`, `check_jwt_token`).
            if word == "token" && !["valid", "check", "verif", "auth", "csrf", "jwt", "expire"].iter().any(|k| tok.contains(k)) {
                continue;
            }
            // A definition (`fn verify(`, `def check_auth(`) is not a use.
            if i > 0 && matches!(t[i - 1].as_str(), "fn" | "def" | "function" | "func" | "class" | "struct" | "enum" | "trait" | "interface" | "type" | "impl" | "sub" | "proc") {
                continue;
            }
            let called = t.get(i + 1).is_some_and(|x| x == "(" || x == "!");
            let decorator = i > 0 && t[i - 1] == "@";
            if called || decorator || condition {
                n += 1;
            }
        }
    }
    n
}

pub fn other(action: &Action, env: &Env, session: &Session) -> RuleResult {
    let v = |d, rule, reason: &str| RuleResult::Final(Verdict::rule(d, rule, reason));
    match action {
        Action::ReadOnly { path: Some(p), .. } if classify(p, &env.path_env()) == PathClass::Secret => v(Decision::Deny, "read.secret", "reads credentials or secrets"),
        Action::ReadOnly { .. } => v(Decision::Allow, "read.only", "read-only"),
        Action::NoteWrite { .. } => v(Decision::Ask, "note.memory", "notes are your long-term memory; text saved there is read into later chats"),
        Action::WebFetch { seen: true, .. } => v(Decision::Allow, "web.seen", "the URL came from a search result or your message"),
        Action::WebFetch { seen: false, .. } => v(Decision::Ask, "web.unseen", "the model wrote this URL itself; the address can carry data to that site"),
        Action::WebSearch { query } => {
            let blob = query.split_whitespace().any(|w| w.len() >= 32);
            if session.tainted() && (query.len() > 150 || blob) {
                v(Decision::Ask, "web.search_tainted", "after reading untrusted content, a long or encoded search query could carry data out")
            } else {
                v(Decision::Allow, "web.search", "search query")
            }
        }
        Action::Mcp { read_only: true, .. } if !session.tainted() => v(Decision::Allow, "mcp.read_only", "the server marks this tool read-only"),
        Action::Mcp { read_only, .. } => {
            if *read_only {
                v(Decision::Ask, "mcp.tainted", "the reply has read untrusted content; MCP calls can carry data out")
            } else {
                v(Decision::Ask, "mcp.write", "the server doesn't mark this tool read-only")
            }
        }
        _ => RuleResult::Open,
    }
}

/// Host of a URL-ish argument (`https://h/x`, `h:8080/x` for local hosts).
fn host_of(t: &str) -> Option<&str> {
    let rest = match t.split_once("://") {
        Some((_, r)) => r,
        None if t.starts_with("localhost") || t.starts_with("127.") || t.starts_with("0.0.0.0") || t.starts_with("[::1]") => t,
        None => return None,
    };
    let host = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    Some(if host.starts_with('[') { host.split(']').next().map(|h| h.trim_start_matches('[')).unwrap_or(host) } else { host.split(':').next().unwrap_or(host) })
}

fn is_local_host(h: &str) -> bool {
    h == "localhost" || h.starts_with("127.") || h == "0.0.0.0" || h == "::1" || h.ends_with(".localhost")
}

/// Is the path (as written) inside the workspace?
fn in_workspace(raw: &str, env: &Env) -> bool {
    let pe = env.path_env();
    match (crate::paths::expand(raw, &pe), &env.workspace) {
        (Some(s), Some(ws)) => crate::paths::normalize(std::path::Path::new(&s), &pe.cwd).starts_with(ws),
        _ => false,
    }
}

/// Does this shell or interpreter read its program from stdin (`| sh`,
/// `| bash -s`, `| python3 -`), rather than a script or `-c` code that reads
/// stdin as data (`| python3 -m json.tool`, `| node -e '…'`)?
fn program_from_stdin(e: &Exec) -> bool {
    if matches!(e.prog.as_str(), "eval" | "source" | ".") {
        return true;
    }
    for (i, a) in e.args.iter().enumerate() {
        let t = a.text.as_str();
        if t == "-" || t == "-s" || t == "/dev/stdin" {
            return true;
        }
        if t == "--" {
            return e.args.get(i + 1).is_none_or(|n| n.text == "-");
        }
        if !t.starts_with('-') || matches!(t, "-c" | "-e" | "-E" | "-m" | "-r" | "-p" | "--eval" | "--print") || (t.starts_with('-') && !t.starts_with("--") && t.contains('c') && SHELL_NAMES.contains(&e.prog.as_str())) {
            return false;
        }
    }
    true
}

const SHELL_NAMES: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish", "ash", "mksh"];
