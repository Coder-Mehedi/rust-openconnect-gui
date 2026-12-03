//! System checks: `rust-openconnect-gui --check` runs these headless, and the
//! Preflight button in the GUI runs the same list.

use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::{config, secrets, split, vpn};

#[derive(Debug, Clone)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

pub fn run_checks() -> Vec<Check> {
    vec![
        check_binaries(),
        check_sudoers(),
        check_keyring(),
        #[cfg(target_os = "linux")]
        check_launcher_entry(),
        check_profile(),
        check_split_tunnel(),
        check_config_dir(),
    ]
}

/// Is the NOPASSWD sudoers rule for openconnect in place? Decides whether
/// the Setup card needs to be shown at all.
pub fn sudoers_ok() -> bool {
    Command::new(vpn::SUDO)
        .args(["-n", vpn::openconnect(), "--version"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn check_binaries() -> Check {
    let paths = [vpn::openconnect(), vpn::SUDO, vpn::PGREP, vpn::PKILL];
    let missing: Vec<&str> = paths.iter().copied().filter(|p| !Path::new(p).exists()).collect();
    if missing.is_empty() {
        Check { name: "required tools", ok: true, detail: format!("{} + sudo, pgrep, pkill", vpn::openconnect()) }
    } else {
        Check { name: "required tools", ok: false, detail: format!("missing: {}{}", missing.join(", "), INSTALL_HINT) }
    }
}

#[cfg(target_os = "macos")]
const INSTALL_HINT: &str = " — install it with `brew install openconnect`";
#[cfg(not(target_os = "macos"))]
const INSTALL_HINT: &str = "";

fn check_sudoers() -> Check {
    let mut ok = true;
    let mut detail = String::new();

    // `sudo -n openconnect --version` exercises the NOPASSWD rule harmlessly.
    match Command::new(vpn::SUDO).args(["-n", vpn::openconnect(), "--version"]).output() {
        Ok(o) if o.status.success() => detail.push_str("openconnect can run without a password"),
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr);
            ok = false;
            if err.contains("password is required") {
                detail.push_str("sudoers rule not set up — see Setup in the app");
            } else {
                detail.push_str(&format!("sudo -n failed: {}", err.trim()));
            }
        }
        Err(e) => {
            ok = false;
            detail.push_str(&format!("could not run sudo: {e}"));
        }
    }

    // Probing pkill would kill a live VPN, so only check it when nothing runs.
    // pkill exits 1 when it matched nothing; sudo's auth failure is what we look for.
    if vpn::is_running() {
        detail.push_str("; pkill rule skipped (VPN is running)");
    } else {
        match Command::new(vpn::SUDO)
            .args(["-n", vpn::PKILL, "-INT", "-x", "openconnect"])
            .output()
        {
            Ok(o) => {
                let err = String::from_utf8_lossy(&o.stderr);
                if err.contains("password is required") {
                    ok = false;
                    detail.push_str("; pkill rule missing — add it to the sudoers file");
                } else {
                    detail.push_str("; pkill rule OK");
                }
            }
            Err(e) => {
                ok = false;
                detail.push_str(&format!("; could not probe pkill: {e}"));
            }
        }
    }

    Check { name: "sudoers rules", ok, detail }
}

fn check_keyring() -> Check {
    match secrets::probe(&config::load().active) {
        Ok(detail) => Check { name: "password keyring", ok: true, detail },
        Err(e) => Check { name: "password keyring", ok: false, detail: e },
    }
}

#[cfg(target_os = "linux")]
/// App launchers (KDE Kickoff, GNOME, wofi…) list .desktop entries, not
/// binaries — a binary-only install is invisible to them.
fn check_launcher_entry() -> Check {
    match desktop_entry_path() {
        Some(path) => Check { name: "launcher entry", ok: true, detail: path },
        None => Check {
            name: "launcher entry",
            ok: false,
            detail: "rust-openconnect-gui.desktop not found in any applications \
                     directory — install the .desktop + icon from the release tarball \
                     (README: Prebuilt binary); on KDE run kbuildsycoca6 afterwards"
                .into(),
        },
    }
}

#[cfg(target_os = "linux")]
fn desktop_entry_path() -> Option<String> {
    const FNAME: &str = "rust-openconnect-gui.desktop";
    let mut dirs: Vec<PathBuf> = Vec::new();
    match std::env::var_os("XDG_DATA_HOME") {
        Some(home) => dirs.push(PathBuf::from(home).join("applications")),
        None => {
            if let Some(home) = std::env::var_os("HOME") {
                dirs.push(PathBuf::from(home).join(".local/share/applications"));
            }
        }
    }
    match std::env::var("XDG_DATA_DIRS") {
        Ok(xdd) => {
            for d in xdd.split(':').filter(|s| !s.is_empty()) {
                dirs.push(PathBuf::from(d).join("applications"));
            }
        }
        Err(_) => {
            // Spec default.
            dirs.push(PathBuf::from("/usr/local/share/applications"));
            dirs.push(PathBuf::from("/usr/share/applications"));
        }
    }
    dirs.push(PathBuf::from("/usr/share/applications"));
    dirs.into_iter()
        .map(|d| d.join(FNAME))
        .find(|p| p.is_file())
        .map(|p| p.display().to_string())
}

fn check_profile() -> Check {
    let cfg = config::load();
    let p = cfg.active();
    let others = cfg.profiles.len() - 1;
    let suffix = if others > 0 { format!(" (+{others} other profile(s))") } else { String::new() };
    if p.is_ready() {
        Check {
            name: "profile configured",
            ok: true,
            detail: format!("{}: {} as {}{suffix}", p.label(), p.server, p.username),
        }
    } else {
        Check {
            name: "profile configured",
            ok: false,
            detail: format!("{}: server and/or username not set yet{suffix}", p.label()),
        }
    }
}

/// Split tunneling hands routing to vpnc-script with overridden variables;
/// without the script openconnect can't apply the routes at all.
fn check_split_tunnel() -> Check {
    let cfg = config::load();
    let p = cfg.active();
    let script = split::vpnc_script();
    match (p.split_tunnel, script) {
        (false, Some(s)) => Check { name: "split tunnel", ok: true, detail: format!("off — all traffic uses the VPN ({s} found)") },
        (false, None) => Check { name: "split tunnel", ok: true, detail: "off — all traffic uses the VPN".into() },
        (true, None) => Check {
            name: "split tunnel",
            ok: false,
            detail: "on, but vpnc-script was not found — install vpnc-script (Arch: vpnc)".into(),
        },
        (true, Some(s)) => {
            let bad: Vec<String> = p
                .split_routes
                .iter()
                .filter(|e| !e.trim().is_empty())
                .filter_map(|e| split::parse_entry(e).err())
                .collect();
            let n = p.split_routes.iter().filter(|e| !e.trim().is_empty()).count();
            if n == 0 {
                Check { name: "split tunnel", ok: false, detail: "on, but the route list is empty".into() }
            } else if !bad.is_empty() {
                Check { name: "split tunnel", ok: false, detail: format!("invalid entries: {}", bad.join("; ")) }
            } else {
                Check { name: "split tunnel", ok: true, detail: format!("on — {n} {} via {s}", if n == 1 { "entry" } else { "entries" }) }
            }
        }
    }
}

fn check_config_dir() -> Check {
    let Some(dir) = config::config_path().map(|p| p.parent().map(|d| d.to_path_buf())).flatten() else {
        return Check { name: "config directory", ok: false, detail: "could not determine".into() };
    };
    match std::fs::create_dir_all(&dir) {
        Ok(()) => Check { name: "config directory", ok: true, detail: dir.display().to_string() },
        Err(e) => Check { name: "config directory", ok: false, detail: format!("{e}") },
    }
}
