use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

pub const APP_NAME: &str = "rust-openconnect-gui";

/// Id of the profile migrated from the old single-profile config. Its
/// password lives under the original keyring entry (see `secrets`).
pub const LEGACY_PROFILE_ID: &str = "default";

/// What a fresh profile routes through the VPN when split tunneling is on.
pub fn default_split_routes() -> Vec<String> {
    vec!["https://gitlab.vivasoftltd.io".into()]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    /// Stable key for the keyring entry; never shown or edited.
    pub id: String,
    pub name: String,
    pub server: String,
    pub username: String,
    #[serde(default)]
    pub save_password: bool,
    /// Pinned server certificate fingerprint, passed to openconnect as
    /// `--servercert=...` so connections don't need interactive confirmation.
    #[serde(default)]
    pub servercert: String,
    /// Route only `split_routes` through the VPN; everything else stays on
    /// the normal connection and DNS is left untouched.
    #[serde(default)]
    pub split_tunnel: bool,
    /// IPs, CIDR networks, hostnames or URLs (hostnames are resolved at connect).
    #[serde(default = "default_split_routes")]
    pub split_routes: Vec<String>,
    /// Look up every hostname in `split_routes` with the VPN's DNS. When off,
    /// only names the normal DNS doesn't know are.
    #[serde(default)]
    pub vpn_dns: bool,
    /// Connect this profile at launch.
    #[serde(default)]
    pub auto_connect: bool,
}

impl Profile {
    pub fn new(name: &str) -> Self {
        let id = format!(
            "p{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        );
        Self {
            id,
            name: name.into(),
            server: String::new(),
            username: String::new(),
            save_password: false,
            servercert: String::new(),
            split_tunnel: false,
            split_routes: default_split_routes(),
            vpn_dns: false,
            auto_connect: false,
        }
    }

    pub fn is_ready(&self) -> bool {
        !self.server.trim().is_empty() && !self.username.trim().is_empty()
    }

    /// Name for lists and headers, never empty.
    pub fn label(&self) -> String {
        if !self.name.trim().is_empty() {
            self.name.trim().to_string()
        } else if !self.server.trim().is_empty() {
            self.server.trim().to_string()
        } else {
            "Unnamed profile".into()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Id of the selected profile.
    #[serde(default)]
    pub active: String,
    // ≤ 0.1.7: applied to the active profile; now a per-profile setting.
    #[serde(default, skip_serializing)]
    auto_connect: bool,

    // Pre-profile (≤ 0.1.6) layout: read once for migration, never written.
    #[serde(default, skip_serializing)]
    server: String,
    #[serde(default, skip_serializing)]
    username: String,
    #[serde(default, skip_serializing)]
    save_password: bool,
    #[serde(default, skip_serializing)]
    servercert: String,

    // Last: TOML needs plain values before arrays of tables.
    #[serde(default)]
    pub profiles: Vec<Profile>,
}

impl Default for Config {
    fn default() -> Self {
        let mut cfg = Self {
            active: String::new(),
            auto_connect: false,
            server: String::new(),
            username: String::new(),
            save_password: false,
            servercert: String::new(),
            profiles: Vec::new(),
        };
        cfg.normalize();
        cfg
    }
}

impl Config {
    /// Migrate the old flat layout and guarantee at least one profile with a
    /// valid `active` id.
    fn normalize(&mut self) {
        if self.profiles.is_empty() {
            let mut p = Profile::new("Default");
            p.id = LEGACY_PROFILE_ID.into();
            p.server = std::mem::take(&mut self.server);
            p.username = std::mem::take(&mut self.username);
            p.save_password = self.save_password;
            p.servercert = std::mem::take(&mut self.servercert);
            self.profiles.push(p);
        }
        if !self.profiles.iter().any(|p| p.id == self.active) {
            self.active = self.profiles[0].id.clone();
        }
        if std::mem::take(&mut self.auto_connect) {
            self.active_mut().auto_connect = true;
        }
    }

    pub fn active_index(&self) -> usize {
        self.profiles.iter().position(|p| p.id == self.active).unwrap_or(0)
    }

    pub fn active(&self) -> &Profile {
        &self.profiles[self.active_index()]
    }

    pub fn active_mut(&mut self) -> &mut Profile {
        let i = self.active_index();
        &mut self.profiles[i]
    }

    pub fn profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn profile_mut(&mut self, id: &str) -> Option<&mut Profile> {
        self.profiles.iter_mut().find(|p| p.id == id)
    }
}

pub fn config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join(APP_NAME).join("config.toml"))
}

/// Directory for runtime state (the openconnect log): `~/.local/state/…` on
/// Linux, `~/Library/Logs/…` on macOS (which has no XDG state dir).
pub fn app_state_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return dirs::home_dir().map(|h| h.join("Library/Logs").join(APP_NAME));
    #[cfg(not(target_os = "macos"))]
    dirs::state_dir().map(|d| d.join(APP_NAME))
}

/// State directory, falling back to /tmp when the system has none.
fn state_dir() -> PathBuf {
    app_state_dir().unwrap_or_else(|| PathBuf::from("/tmp").join(APP_NAME))
}

/// Each connection logs to its own file.
pub fn log_path(profile_id: &str) -> PathBuf {
    state_dir().join(format!("openconnect-{profile_id}.log"))
}

/// Log of connections started by version ≤ 0.1.7.
pub fn legacy_log_path() -> PathBuf {
    state_dir().join("openconnect.log")
}

/// Names the one process to stop; the sudoers rule contains this exact path.
pub fn stop_file() -> PathBuf {
    state_dir().join("stop.pid")
}

/// Passed to openconnect as `--pid-file`. It only writes that file with
/// `--background`, which we don't use: this is how a running process is
/// recognised as belonging to a profile.
pub fn pid_marker(profile_id: &str) -> String {
    format!("{}{profile_id}.pid", pid_marker_prefix())
}

pub fn pid_marker_prefix() -> String {
    format!("--pid-file={}/profile-", state_dir().display())
}

fn parse(text: &str) -> Config {
    let mut cfg: Config = toml::from_str(text).unwrap_or_default();
    cfg.normalize();
    cfg
}

pub fn load() -> Config {
    match config_path().and_then(|p| fs::read_to_string(p).ok()) {
        Some(text) => parse(&text),
        None => Config::default(),
    }
}

pub fn save(cfg: &Config) -> Result<(), String> {
    let path = config_path().ok_or("could not determine config directory")?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("could not create config dir: {e}"))?;
    }
    let text = toml::to_string_pretty(cfg).map_err(|e| format!("could not serialize config: {e}"))?;
    fs::write(&path, text).map_err(|e| format!("could not write config: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_config() {
        let cfg = parse(
            "server = \"198.51.100.1\"\nusername = \"alice\"\nsave_password = true\n\
             auto_connect = true\nservercert = \"9f86d081884c7d65\"\n",
        );
        assert_eq!(cfg.profiles.len(), 1);
        let p = cfg.active();
        assert_eq!(p.id, LEGACY_PROFILE_ID);
        assert_eq!(p.server, "198.51.100.1");
        assert_eq!(p.username, "alice");
        assert_eq!(p.servercert, "9f86d081884c7d65");
        assert!(p.save_password);
        assert!(!p.split_tunnel);
        assert_eq!(p.split_routes, default_split_routes());
        assert!(p.auto_connect);
        assert!(!cfg.auto_connect);
    }

    #[test]
    fn profiles_roundtrip() {
        let mut cfg = Config::default();
        cfg.active_mut().server = "198.51.100.1".into();
        let mut work = Profile::new("Work");
        work.id = "p2".into();
        work.split_tunnel = true;
        work.split_routes = vec!["10.0.0.0/8".into()];
        cfg.profiles.push(work);
        cfg.active = "p2".into();

        let text = toml::to_string_pretty(&cfg).unwrap();
        let top = text.split("[[profiles]]").next().unwrap();
        assert!(!top.contains("server"), "legacy keys must not be written:\n{text}");
        let back = parse(&text);
        assert_eq!(back.profiles.len(), 2);
        assert_eq!(back.active().name, "Work");
        assert!(back.active().split_tunnel);
        assert_eq!(back.active().split_routes, vec!["10.0.0.0/8".to_string()]);
        assert_eq!(back.profiles[0].server, "198.51.100.1");
    }

    #[test]
    fn invalid_active_falls_back() {
        let mut cfg = Config::default();
        cfg.active = "gone".into();
        cfg.normalize();
        assert_eq!(cfg.active, cfg.profiles[0].id);
    }
}
