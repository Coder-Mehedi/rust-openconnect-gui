//! Manager thread that owns the openconnect child processes, one per profile.
//!
//! Design notes:
//! - The GUI never runs as root. It spawns `sudo -n <openconnect> …` (the
//!   absolute path found by [`openconnect`]) and relies on a sudoers
//!   NOPASSWD rule (see Setup in the app).
//! - The password travels via stdin (`--passwd-on-stdin`), never argv.
//! - openconnect's stdout/stderr are redirected to a per-profile log file
//!   which this thread tails. If the GUI exits, the child keeps running (a
//!   pipe would get SIGPIPE-killed on GUI close); a restarted GUI adopts the
//!   running processes.
//! - A running process is matched to its profile by the `--pid-file` marker on
//!   its command line, and its split-tunnel plan is read from there too.
//! - Disconnect uses `sudo -n pkill -INT -F <stop file> -x openconnect`:
//!   SIGINT makes openconnect log out of the gateway cleanly, like pressing
//!   Ctrl-C. The fixed file holds the pid to stop, so the sudoers rule needs no
//!   wildcard and can only ever signal an openconnect process.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use eframe::egui;

use crate::{config, split};

/// Where openconnect is looked for, in order. Linux distros use /usr/bin;
/// Homebrew uses /opt/homebrew (Apple Silicon) or /usr/local (Intel);
/// MacPorts uses /opt/local. The first entry is reported when none exists.
const OPENCONNECT_CANDIDATES: &[&str] = &[
    #[cfg(target_os = "macos")]
    "/opt/homebrew/bin/openconnect",
    #[cfg(target_os = "macos")]
    "/usr/local/bin/openconnect",
    #[cfg(target_os = "macos")]
    "/opt/local/bin/openconnect",
    #[cfg(target_os = "macos")]
    "/opt/local/sbin/openconnect",
    "/usr/bin/openconnect",
    "/usr/sbin/openconnect",
    #[cfg(not(target_os = "macos"))]
    "/usr/local/bin/openconnect",
    #[cfg(not(target_os = "macos"))]
    "/usr/local/sbin/openconnect",
];

/// Absolute path of the openconnect binary. Always absolute (never a PATH
/// lookup) because the sudoers rule has to name the exact file.
pub fn openconnect() -> &'static str {
    static PATH: OnceLock<&'static str> = OnceLock::new();
    PATH.get_or_init(|| {
        OPENCONNECT_CANDIDATES
            .iter()
            .copied()
            .find(|p| Path::new(p).is_file())
            .unwrap_or(OPENCONNECT_CANDIDATES[0])
    })
}

pub const SUDO: &str = "/usr/bin/sudo";
pub const PGREP: &str = "/usr/bin/pgrep";
pub const PKILL: &str = "/usr/bin/pkill";

#[cfg(target_os = "macos")]
const PS: &str = "/bin/ps";
#[cfg(not(target_os = "macos"))]
const PS: &str = "/usr/bin/ps";

const LOG_ROTATE_BYTES: u64 = 5 * 1024 * 1024;
const ADOPT_POLL: Duration = Duration::from_secs(2);
/// "Connected" is logged just before vpnc-script sets the routes.
const SETTLE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Disconnected,
    Connecting,
    Connected,
    Disconnecting,
}

pub struct ConnectParams {
    pub profile_id: String,
    pub label: String,
    pub server: String,
    pub username: String,
    pub servercert: String,
    pub password: String,
    /// Split tunnel: route only these entries through the VPN.
    pub split_routes: Option<Vec<String>>,
    /// Look up all hostnames in `split_routes` with the VPN's DNS.
    pub vpn_dns: bool,
}

impl ConnectParams {
    fn is_full(&self) -> bool {
        self.split_routes.as_deref().is_none_or(split::has_default_route)
    }
}

/// Commands name the connection by profile id.
pub enum Cmd {
    Connect(ConnectParams),
    Disconnect(String),
    /// Send a line to openconnect's stdin (2FA answers, cert "yes").
    Respond(String, String),
}

/// Something that happened on the connection `id`: a profile id, or
/// `pid-<n>` for an openconnect process that belongs to no profile.
pub struct Event {
    pub id: String,
    pub kind: EventKind,
}

pub enum EventKind {
    Status(Status),
    Log(String),
    /// A `--servercert <fingerprint>` value was found in the output — pin it.
    CertPinned(String),
    Note(String),
}

/// Start the manager thread; returns the sending half the GUI uses.
pub fn spawn(ctx: egui::Context, events: Sender<Event>) -> Sender<Cmd> {
    let (cmd_tx, cmd_rx) = channel::<Cmd>();
    std::thread::Builder::new()
        .name("vpn-manager".into())
        .spawn(move || Manager::new(Emitter { ctx, events }, cmd_rx).run())
        .expect("failed to spawn vpn manager thread");
    cmd_tx
}

// ---- stopping one process -----------------------------------------------------

/// Arguments of the stop command, exactly as the sudoers rule lists them.
fn stop_args() -> [String; 5] {
    ["-INT".into(), "-F".into(), config::stop_file().display().to_string(), "-x".into(), "openconnect".into()]
}

/// The sudoers line both the Setup card and the docs describe. The plain
/// `pkill -x` form is what versions ≤ 0.1.7 use.
pub fn sudoers_line(user: &str) -> String {
    format!(
        "{user} ALL=(root) NOPASSWD: {} *, {PKILL} {}, {PKILL} -INT -x openconnect",
        openconnect(),
        stop_args().join(" "),
    )
}

enum Stop {
    Sent,
    RuleMissing,
    Failed(String),
}

fn stop_pid(pid: u32) -> Stop {
    // The preflight probe uses the same file from another thread.
    static STOP_FILE: Mutex<()> = Mutex::new(());
    let _guard = STOP_FILE.lock().unwrap_or_else(|e| e.into_inner());

    let file = config::stop_file();
    if let Some(dir) = file.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Err(e) = fs::write(&file, format!("{pid}\n")) {
        return Stop::Failed(format!("cannot write {}: {e}", file.display()));
    }
    // -k: ignore a cached sudo password, so only the rule itself counts.
    match Command::new(SUDO).args(["-k", "-n", PKILL]).args(stop_args()).output() {
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr);
            if err.contains("password is required") || err.contains("not allowed") {
                Stop::RuleMissing
            } else if o.status.success() || err.trim().is_empty() {
                Stop::Sent
            } else {
                Stop::Failed(err.trim().to_string())
            }
        }
        Err(e) => Stop::Failed(format!("failed to run pkill: {e}")),
    }
}

/// Is the sudoers rule for stopping a single connection in place? Harmless
/// even while connected: pid 1 is never an openconnect process.
pub fn stop_rule_ok() -> bool {
    !matches!(stop_pid(1), Stop::RuleMissing)
}

/// Stop every openconnect process, using the rule of versions ≤ 0.1.7.
fn stop_all_legacy() -> bool {
    Command::new(SUDO)
        .args(["-n", PKILL, "-INT", "-x", "openconnect"])
        .output()
        .map(|o| !String::from_utf8_lossy(&o.stderr).contains("password is required"))
        .unwrap_or(false)
}

// ---- running processes --------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
struct Proc {
    pid: u32,
    args: String,
}

/// All openconnect processes. `None` when the process list can't be read, so
/// a failing tool isn't mistaken for "everything disconnected".
fn running() -> Option<Vec<Proc>> {
    let out = Command::new(PGREP).args(["-x", "openconnect"]).output().ok()?;
    let pids: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().to_string()).collect();
    match out.status.code() {
        Some(0) => {}
        Some(1) => return Some(Vec::new()),
        _ => return None,
    }
    let out = Command::new(PS).args(["-ww", "-o", "pid=,args=", "-p", &pids.join(",")]).output().ok()?;
    Some(parse_ps(&String::from_utf8_lossy(&out.stdout)))
}

fn parse_ps(text: &str) -> Vec<Proc> {
    text.lines()
        .filter_map(|l| {
            let (pid, args) = l.trim_start().split_once(' ')?;
            Some(Proc { pid: pid.parse().ok()?, args: args.trim().to_string() })
        })
        .collect()
}

/// Which profile a process belongs to: by our marker, or for connections
/// started by versions ≤ 0.1.7 (no marker) by server and username.
fn owner(proc: &Proc, profiles: &[config::Profile]) -> Option<String> {
    let prefix = config::pid_marker_prefix();
    if let Some((_, rest)) = proc.args.split_once(&prefix) {
        return rest.split_once(".pid").map(|(id, _)| id.to_string());
    }
    let words: Vec<&str> = proc.args.split_whitespace().collect();
    profiles
        .iter()
        .find(|p| {
            p.is_ready()
                && words.contains(&p.server.trim())
                && words.contains(&format!("--user={}", p.username.trim()).as_str())
        })
        .map(|p| p.id.clone())
}

// ---- manager -----------------------------------------------------------------

#[derive(Clone)]
struct Emitter {
    ctx: egui::Context,
    events: Sender<Event>,
}

impl Emitter {
    fn emit(&self, id: &str, kind: EventKind) {
        let _ = self.events.send(Event { id: id.to_string(), kind });
        self.ctx.request_repaint();
    }

    fn note(&self, id: &str, text: impl Into<String>) {
        self.emit(id, EventKind::Note(text.into()));
    }
}

struct Manager {
    out: Emitter,
    cmd_rx: Receiver<Cmd>,
    conns: Vec<Conn>,
    /// Held back until another connection is up, see [`Manager::connect`].
    waiting: Vec<ConnectParams>,
    last_scan: Instant,
}

impl Manager {
    fn new(out: Emitter, cmd_rx: Receiver<Cmd>) -> Self {
        Self { out, cmd_rx, conns: Vec::new(), waiting: Vec::new(), last_scan: Instant::now() }
    }

    fn run(&mut self) {
        // GUI restarted while connections are up: adopt them.
        self.scan();
        loop {
            match self.cmd_rx.recv_timeout(Duration::from_millis(150)) {
                Ok(Cmd::Connect(p)) => self.connect(p),
                Ok(Cmd::Disconnect(id)) => self.disconnect(&id),
                Ok(Cmd::Respond(id, s)) => match self.conn_mut(&id) {
                    Some(c) => {
                        c.write_stdin(&s);
                    }
                    None => self.out.note(&id, "not connected"),
                },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.tick();
        }
        // On GUI exit: leave the children running (detached), just stop watching.
    }

    fn conn_mut(&mut self, id: &str) -> Option<&mut Conn> {
        self.conns.iter_mut().find(|c| c.id == id)
    }

    fn tick(&mut self) {
        for c in &mut self.conns {
            c.tick();
        }
        if self.last_scan.elapsed() >= ADOPT_POLL {
            self.scan();
        }
        self.conns.retain(|c| c.status != Status::Disconnected);
        if !self.waiting.is_empty() && self.conns.iter().all(|c| c.settled()) {
            let p = self.waiting.remove(0);
            let id = p.profile_id.clone();
            self.connect(p);
            // Refused after all (the reason is in its log).
            if self.conn_mut(&id).is_none() {
                self.out.emit(&id, EventKind::Status(Status::Disconnected));
            }
        }
    }

    /// Compare the running openconnect processes with what we know: adopt new
    /// ones, notice when adopted ones are gone.
    fn scan(&mut self) {
        self.last_scan = Instant::now();
        let Some(procs) = running() else { return };
        let mut profiles: Option<Vec<config::Profile>> = None;
        for proc in &procs {
            if let Some(c) = self.conns.iter_mut().find(|c| c.pid == Some(proc.pid)) {
                c.missing = false;
                continue;
            }
            let profiles = profiles.get_or_insert_with(|| config::load().profiles);
            let own = owner(proc, profiles);
            if let Some(c) = own.as_deref().and_then(|id| self.conn_mut(id)) {
                // Either the process behind a `sudo` child we just started, or
                // a short-lived fork (openconnect running a script), which
                // must not replace the real one or look like another VPN.
                if !procs.iter().any(|p| c.pid == Some(p.pid)) {
                    c.pid = Some(proc.pid);
                    c.missing = false;
                }
                continue;
            }
            let id = own.unwrap_or_else(|| format!("pid-{}", proc.pid));
            let label = profiles.iter().find(|p| p.id == id).map(|p| p.label());
            let label = label.unwrap_or_else(|| format!("openconnect (pid {})", proc.pid));
            let conn = Conn::adopt(self.out.clone(), id, label, proc);
            self.conns.push(conn);
        }
        for c in &mut self.conns {
            if c.child.is_none() && !procs.iter().any(|p| c.pid == Some(p.pid)) {
                // Seen missing twice: a single miss can be a process-list race.
                if c.missing {
                    c.drain_tail();
                    c.set_status(Status::Disconnected);
                }
                c.missing = true;
            }
        }
    }

    fn connect(&mut self, p: ConnectParams) {
        self.scan();
        self.conns.retain(|c| c.status != Status::Disconnected);
        let id = p.profile_id.clone();
        if self.conns.iter().any(|c| c.id == id) || self.waiting.iter().any(|w| w.profile_id == id) {
            self.out.note(&id, "already connected");
            return;
        }
        if p.server.trim().is_empty() {
            self.out.note(&id, "no server configured");
            return;
        }
        // Checked before the DNS lookups below, which can take a while.
        let full = p.is_full();
        if let Some(why) = blocked_by_full_tunnel(&self.conns, full) {
            self.out.note(&id, why);
            return;
        }
        // A full tunnel moves the default route. Doing that while another VPN
        // is still logging in would cut that login off, so go one at a time.
        if let Some(c) = self.conns.iter().find(|c| (full || c.is_full()) && !c.settled()) {
            self.out.note(&id, format!("waiting for \"{}\" to finish connecting", c.label));
            self.out.emit(&id, EventKind::Status(Status::Connecting));
            self.waiting.push(p);
            return;
        }

        // Split tunnel: resolve the list now, with the normal DNS, before the
        // VPN exists; refuse to connect rather than silently route nothing.
        let mut plan = None;
        let mut script = None;
        if let Some(entries) = p.split_routes.as_deref() {
            let Some(vpnc) = split::vpnc_script() else {
                self.out.note(
                    &id,
                    "split tunnel: vpnc-script not found — install vpnc-script (or vpnc) or turn split tunneling off",
                );
                return;
            };
            let (mut new, notes) = split::resolve(entries, p.vpn_dns);
            for n in notes {
                self.out.note(&id, n);
            }
            if !new.vpn_hosts.is_empty() && !split::vpn_dns_supported() {
                self.out.note(
                    &id,
                    format!(
                        "split tunnel: using the VPN's DNS needs systemd-resolved — skipped {}",
                        new.vpn_hosts.join(", ")
                    ),
                );
                new.vpn_hosts.clear();
            }
            if new.is_empty() {
                self.out.note(
                    &id,
                    "split tunnel: nothing to route — add a host or network, or turn split tunneling off",
                );
                return;
            }
            for c in &self.conns {
                if let Some(what) = c.plan.as_ref().and_then(|other| new.conflict(other)) {
                    self.out.note(
                        &id,
                        format!(
                            "not connected: {what} already goes through \"{}\" — remove it from one of the two profiles, or disconnect that one first",
                            c.label
                        ),
                    );
                    return;
                }
            }
            self.out.note(
                &id,
                format!(
                    "split tunnel: {} route(s) and {} VPN-DNS host(s) through the VPN, everything else direct",
                    new.nets.len(),
                    new.vpn_hosts.len()
                ),
            );
            script = Some(split::script_command(vpnc, &new));
            plan = Some(new);
        }

        let mut conn = Conn::new(self.out.clone(), id, p.label.clone(), config::log_path(&p.profile_id), plan);
        if conn.start(&p, script) {
            self.conns.push(conn);
        }
    }

    fn disconnect(&mut self, id: &str) {
        if let Some(i) = self.waiting.iter().position(|w| w.profile_id == id) {
            self.waiting.remove(i);
            self.out.emit(id, EventKind::Status(Status::Disconnected));
            return;
        }
        // Pick up the pid of a connection started a moment ago.
        for _ in 0..10 {
            if self.conn_mut(id).is_none_or(|c| c.pid.is_some()) {
                break;
            }
            self.scan();
            if self.conn_mut(id).is_some_and(|c| c.pid.is_none()) {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let Some(pid) = self.conn_mut(id).map(|c| c.pid) else {
            self.out.note(id, "not connected");
            return;
        };
        let Some(pid) = pid else {
            self.out.note(id, "openconnect has not started yet — try again");
            return;
        };
        let stopped = match stop_pid(pid) {
            Stop::Sent => true,
            Stop::Failed(e) => {
                self.out.note(id, format!("could not disconnect: {e}"));
                false
            }
            // Setup from ≤ 0.1.7: its rule stops every openconnect, which is
            // only right when this is the only one.
            Stop::RuleMissing if running().is_some_and(|r| r.len() == 1) && stop_all_legacy() => true,
            Stop::RuleMissing => {
                self.out.note(
                    id,
                    "could not disconnect: the sudoers rule for stopping one VPN is missing — update it as shown in Setup",
                );
                false
            }
        };
        if stopped && let Some(c) = self.conn_mut(id) {
            c.stdin.take();
            c.set_status(Status::Disconnecting);
        }
    }
}

/// Only one VPN can have the default route. Any number of split tunnels can
/// run next to it: their routes are more specific, so they win.
fn blocked_by_full_tunnel(conns: &[Conn], new_is_full: bool) -> Option<String> {
    let other = conns.iter().find(|c| new_is_full && c.is_full())?;
    Some(format!(
        "not connected: this profile sends all traffic through its VPN, but \"{}\" already does — turn on split tunneling in one of them, or disconnect that one first",
        other.label
    ))
}

/// One openconnect process.
struct Conn {
    out: Emitter,
    id: String,
    label: String,
    /// `None`: all traffic goes through this VPN (or we can't tell).
    plan: Option<split::Plan>,
    /// The `sudo` we started; `None` for adopted connections.
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    /// The openconnect process itself.
    pid: Option<u32>,
    missing: bool,
    tail: Option<fs::File>,
    tail_buf: Vec<u8>,
    log_path: PathBuf,
    status: Status,
    status_since: Instant,
    /// Whether we already auto-accepted the certificate question on this
    /// connection — prevents a stray second `yes` answering a later prompt.
    cert_answered: bool,
}

impl Conn {
    fn new(out: Emitter, id: String, label: String, log_path: PathBuf, plan: Option<split::Plan>) -> Self {
        Self {
            out,
            id,
            label,
            plan,
            child: None,
            stdin: None,
            pid: None,
            missing: false,
            tail: None,
            tail_buf: Vec::new(),
            log_path,
            status: Status::Disconnected,
            status_since: Instant::now(),
            cert_answered: false,
        }
    }

    fn adopt(out: Emitter, id: String, label: String, proc: &Proc) -> Self {
        let marked = proc.args.contains(&config::pid_marker_prefix());
        let log = if marked { config::log_path(&id) } else { config::legacy_log_path() };
        let mut c = Self::new(out, id, label, log, split::Plan::from_args(&proc.args));
        c.pid = Some(proc.pid);
        c.set_status(Status::Connected);
        // A process that isn't ours writes no log we could show.
        if !c.id.starts_with("pid-") {
            for line in recent_log_lines(&c.log_path, 200) {
                c.emit(EventKind::Log(line));
            }
            c.open_tail_at_end();
        }
        c.note("attached to an openconnect process that is already running");
        c
    }

    /// Does it have (or want) the default route?
    fn is_full(&self) -> bool {
        self.plan.as_ref().is_none_or(|p| p.nets.iter().any(|(_, len)| *len == 0))
    }

    /// Up, with its routes in place.
    fn settled(&self) -> bool {
        self.status == Status::Connected && self.status_since.elapsed() >= SETTLE
    }

    fn start(&mut self, p: &ConnectParams, script: Option<String>) -> bool {
        if let Some(dir) = self.log_path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        // Rotate an oversized log, then remember where this session starts.
        if fs::metadata(&self.log_path).map(|m| m.len() > LOG_ROTATE_BYTES).unwrap_or(false) {
            let _ = fs::remove_file(&self.log_path);
        }
        let tail_start = fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);

        let mut log = match OpenOptions::new().create(true).append(true).open(&self.log_path) {
            Ok(f) => f,
            Err(e) => {
                self.note(format!("cannot open log file: {e}"));
                return false;
            }
        };
        let log_err = match log.try_clone() {
            Ok(f) => f,
            Err(e) => {
                self.note(format!("cannot duplicate log fd: {e}"));
                return false;
            }
        };
        let _ = writeln!(log, "--- connecting to {} as {} ---", p.server.trim(), p.username.trim());

        let mut cmd = Command::new(SUDO);
        cmd.arg("-n")
            .arg(openconnect())
            .arg(p.server.trim())
            .arg(format!("--user={}", p.username.trim()))
            .arg("--passwd-on-stdin")
            .arg(config::pid_marker(&p.profile_id))
            .stdin(Stdio::piped())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err));
        if !p.servercert.trim().is_empty() {
            cmd.arg(format!("--servercert={}", p.servercert.trim()));
        }
        if let Some(script) = script {
            cmd.arg(format!("--script={script}"));
        }

        match cmd.spawn() {
            Ok(mut child) => {
                self.stdin = child.stdin.take();
                self.child = Some(child);
                self.open_tail_at_offset(tail_start);
                self.set_status(Status::Connecting);
                self.write_stdin(&p.password);
                true
            }
            Err(e) => {
                self.note(format!("failed to spawn openconnect: {e}"));
                false
            }
        }
    }

    fn write_stdin(&mut self, s: &str) -> bool {
        let Some(stdin) = self.stdin.as_mut() else {
            self.note("openconnect is not accepting input");
            return false;
        };
        let res = stdin
            .write_all(s.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .and_then(|_| stdin.flush());
        match res {
            Ok(()) => true,
            Err(e) => {
                self.note(format!("failed to write to openconnect stdin: {e}"));
                false
            }
        }
    }

    fn tick(&mut self) {
        let exited = self.child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))));
        self.drain_tail();
        if exited {
            self.child = None;
            self.stdin = None;
            self.set_status(Status::Disconnected);
        }
    }

    fn open_tail_at_offset(&mut self, offset: u64) {
        self.tail_buf.clear();
        match OpenOptions::new().read(true).open(&self.log_path) {
            Ok(mut f) => {
                let _ = f.seek(SeekFrom::Start(offset));
                self.tail = Some(f);
            }
            Err(_) => self.tail = None,
        }
    }

    fn open_tail_at_end(&mut self) {
        let end = fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);
        self.open_tail_at_offset(end);
    }

    fn drain_tail(&mut self) {
        let mut new_bytes = Vec::new();
        if let Some(tail) = self.tail.as_mut() {
            let mut buf = [0u8; 8192];
            loop {
                match tail.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        new_bytes.extend_from_slice(&buf[..n]);
                        if new_bytes.len() > (1 << 20) {
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
        self.tail_buf.extend_from_slice(&new_bytes);
        // openconnect occasionally uses \r to redraw progress; treat both as ends.
        while let Some(idx) = self.tail_buf.iter().position(|&b| b == b'\n' || b == b'\r') {
            let line: Vec<u8> = self.tail_buf.drain(..=idx).collect();
            let line = String::from_utf8_lossy(&line).trim().to_string();
            if !line.is_empty() {
                self.handle_line(line);
            }
        }
        // The certificate question arrives WITHOUT a trailing newline while
        // openconnect blocks waiting for the answer — flush and handle the
        // partial line so we can auto-accept it instead of hanging.
        if !self.tail_buf.is_empty() {
            let pending = String::from_utf8_lossy(&self.tail_buf).trim().to_string();
            if !pending.is_empty() && is_cert_question(&pending) && !self.cert_answered {
                self.tail_buf.clear();
                self.handle_line(pending);
            }
        }
    }

    fn handle_line(&mut self, line: String) {
        if is_connected_line(&line) && self.status != Status::Connected {
            self.set_status(Status::Connected);
        }
        if needs_sudoers_hint(&line) {
            self.note("sudo needs a password — the sudoers rule from Setup is missing or not applied");
        }
        // Trust on first use: automatically answer the server-certificate
        // question the first time it appears; the fingerprint openconnect
        // prints next gets pinned (CertPinned) so it never asks again.
        if is_cert_question(&line) && !self.cert_answered && self.stdin.is_some() {
            self.cert_answered = true;
            if self.write_stdin("yes") {
                self.note("server certificate not yet trusted — accepted; pinning fingerprint");
            }
        }
        if let Some(fp) = extract_servercert(&line) {
            self.emit(EventKind::CertPinned(fp));
        }
        self.emit(EventKind::Log(line));
    }

    fn set_status(&mut self, s: Status) {
        if self.status != s {
            self.status = s;
            self.status_since = Instant::now();
            self.emit(EventKind::Status(s));
        }
    }

    fn emit(&self, kind: EventKind) {
        self.out.emit(&self.id, kind);
    }

    fn note(&self, text: impl Into<String>) {
        self.out.note(&self.id, text);
    }
}

fn is_connected_line(line: &str) -> bool {
    line.contains("CSTP connected") || line.contains("ESP connected")
}

fn needs_sudoers_hint(line: &str) -> bool {
    line.contains("a password is required")
}

/// The interactive certificate question openconnect prints on first contact.
fn is_cert_question(line: &str) -> bool {
    line.contains("to accept") && line.contains("to abort")
}

/// openconnect itself prints `--servercert <fingerprint>` after you accept a
/// certificate ("To trust this server in future, perhaps add this to your
/// command line"). Reuse that exact value for future connections.
fn extract_servercert(line: &str) -> Option<String> {
    let idx = line.find("--servercert ")?;
    let rest = line[idx + "--servercert ".len()..].trim();
    let fp = rest.split_whitespace().next()?;
    (fp.len() >= 8).then(|| fp.to_string())
}

/// Last `n` lines of a log file (for adopting a session on GUI restart).
fn recent_log_lines(path: &Path, n: usize) -> Vec<String> {
    let Ok(mut f) = fs::File::open(path) else { return Vec::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(16 * 1024)));
    let mut bytes = Vec::new();
    let _ = f.read_to_end(&mut bytes);
    // Lossy: the offset may land in the middle of a character.
    let s = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = s.lines().collect();
    lines.iter().rev().take(n).rev().map(|l| l.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_connected_lines() {
        assert!(is_connected_line("CSTP connected. DPD 30, Keepalive 10"));
        assert!(!is_connected_line("Establishing DTLS connection"));
    }

    #[test]
    fn detects_cert_question() {
        assert!(is_cert_question(
            "Enter 'yes' to accept, 'no' to abort; anything else to view: "
        ));
        // The verification-failure notice alone is not the question itself.
        assert!(!is_cert_question(
            "Certificate from VPN server \"198.51.100.1\" failed verification."
        ));
        assert!(!is_cert_question("Established DTLS connection (using GnuTLS). Ciphersuite x."));
    }

    #[test]
    fn extracts_servercert() {
        let line = "\t--servercert 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b";
        assert_eq!(
            extract_servercert(line).as_deref(),
            Some("9f86d081884c7d659a2feaa0c55ad015a3bf4f1b")
        );
        assert_eq!(extract_servercert("To trust this server in future, perhaps add this"), None);
        assert_eq!(extract_servercert("--servercert "), None);
    }

    #[test]
    fn sudoers_hint_line() {
        assert!(needs_sudoers_hint("sudo: a password is required"));
    }

    #[test]
    fn matches_processes_to_profiles() {
        let mut p = config::Profile::new("Old");
        p.id = "default".into();
        p.server = "198.51.100.1".into();
        p.username = "alice".into();
        let profiles = [p];
        let ps = format!(
            "  12 /usr/bin/openconnect vpn.example --user=bob {}\n\
             345 /usr/bin/openconnect 198.51.100.1 --user=alice --passwd-on-stdin\n\
             346 /usr/bin/openconnect 198.51.100.1 --user=alice2\n",
            config::pid_marker("p42")
        );
        let owners: Vec<_> = parse_ps(&ps).iter().map(|p| (p.pid, owner(p, &profiles))).collect();
        assert_eq!(owners, vec![(12, Some("p42".into())), (345, Some("default".into())), (346, None)]);
    }

    #[test]
    fn only_one_full_tunnel() {
        let (tx, _rx) = channel();
        let out = Emitter { ctx: egui::Context::default(), events: tx };
        let conn = |plan| Conn::new(out.clone(), "a".into(), "A".into(), PathBuf::new(), plan);
        let split = || conn(Some(split::Plan { nets: vec![("10.0.0.0".parse().unwrap(), 8)], vpn_hosts: vec![] }));
        let everything = conn(Some(split::Plan { nets: vec![("0.0.0.0".parse().unwrap(), 0)], vpn_hosts: vec![] }));
        assert!(blocked_by_full_tunnel(&[], true).is_none());
        assert!(blocked_by_full_tunnel(&[split(), split()], true).is_none());
        assert!(blocked_by_full_tunnel(&[conn(None)], false).is_none());
        assert!(blocked_by_full_tunnel(&[split(), conn(None)], true).is_some());
        assert!(blocked_by_full_tunnel(&[everything], true).is_some());
    }

    /// Drives two connections end to end against stand-ins for sudo and
    /// openconnect. Run it with `scripts/test-two-vpns.sh`, which provides
    /// them inside a private namespace.
    #[test]
    #[ignore = "run through scripts/test-two-vpns.sh"]
    fn two_vpns_at_once() {
        assert!(std::env::var_os("OCGUI_TEST_NS").is_some(), "only inside the test namespace");
        let start = || {
            let (tx, rx) = channel();
            (spawn(egui::Context::default(), tx), rx)
        };
        let params = |id: &str, routes: Option<&str>| ConnectParams {
            profile_id: id.into(),
            label: id.to_uppercase(),
            server: format!("{id}.example"),
            username: "u".into(),
            servercert: String::new(),
            password: "secret".into(),
            split_routes: routes.map(|r| vec![r.into()]),
            vpn_dns: true,
        };
        fn wait(rx: &Receiver<Event>, id: &str, want: impl Fn(&EventKind) -> bool) {
            let end = Instant::now() + Duration::from_secs(10);
            while Instant::now() < end {
                if let Ok(e) = rx.recv_timeout(Duration::from_millis(200))
                    && e.id == id
                    && want(&e.kind)
                {
                    return;
                }
            }
            panic!("event for {id} did not arrive");
        }
        let is = |s: Status| move |k: &EventKind| matches!(k, EventKind::Status(x) if *x == s);
        let says = |t: &'static str| move |k: &EventKind| matches!(k, EventKind::Note(n) if n.contains(t));

        let (cmd, rx) = start();
        cmd.send(Cmd::Connect(params("a", Some("10.1.0.0/16")))).unwrap();
        wait(&rx, "a", is(Status::Connected));
        cmd.send(Cmd::Connect(params("b", Some("10.2.0.0/16")))).unwrap();
        wait(&rx, "b", is(Status::Connected));
        cmd.send(Cmd::Connect(params("c", Some("10.1.0.0/16")))).unwrap();
        wait(&rx, "c", says("already goes through \"A\""));

        // One full tunnel fits next to them, once they are up; two don't.
        cmd.send(Cmd::Connect(params("full", None))).unwrap();
        wait(&rx, "full", says("waiting for"));
        wait(&rx, "full", is(Status::Connected));
        cmd.send(Cmd::Connect(params("c", None))).unwrap();
        wait(&rx, "c", says("\"FULL\" already does"));
        cmd.send(Cmd::Connect(params("c", Some("0.0.0.0/0")))).unwrap();
        wait(&rx, "c", says("\"FULL\" already does"));
        // A split tunnel waits for the full one, and waiting can be cancelled.
        cmd.send(Cmd::Connect(params("c", Some("10.3.0.0/16")))).unwrap();
        wait(&rx, "c", says("waiting for"));
        cmd.send(Cmd::Disconnect("c".into())).unwrap();
        wait(&rx, "c", is(Status::Disconnected));
        cmd.send(Cmd::Disconnect("full".into())).unwrap();
        wait(&rx, "full", is(Status::Disconnected));

        // Restart the GUI: both are found again under their own profile.
        drop(cmd);
        let (cmd, rx) = start();
        wait(&rx, "a", is(Status::Connected));
        wait(&rx, "b", is(Status::Connected));
        cmd.send(Cmd::Connect(params("c", Some("10.2.0.0/16")))).unwrap();
        wait(&rx, "c", says("already goes through"));

        // Stopping one leaves the other running.
        cmd.send(Cmd::Disconnect("a".into())).unwrap();
        wait(&rx, "a", is(Status::Disconnected));
        let left = running().unwrap();
        assert_eq!(left.len(), 1, "{left:?}");
        assert_eq!(owner(&left[0], &[]).as_deref(), Some("b"));
        cmd.send(Cmd::Connect(params("a", Some("10.1.0.0/16")))).unwrap();
        wait(&rx, "a", is(Status::Connected));
        // Immediately after starting, and as our own child this time.
        cmd.send(Cmd::Disconnect("a".into())).unwrap();
        wait(&rx, "a", is(Status::Disconnected));
        cmd.send(Cmd::Disconnect("b".into())).unwrap();
        wait(&rx, "b", is(Status::Disconnected));
        assert!(running().unwrap().is_empty());
    }
}
