//! egui front-end: status card with a big connect button, profile card,
//! certificate banner, prompt answers, diagnostics, and a live log pane —
//! styled with the Catppuccin Mocha theme (see [`crate::theme`]).

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui::{self, Layout, Margin, RichText, ScrollArea, Sense, Stroke, TextEdit};

use crate::{config, preflight, secrets, split, theme, vpn};
use vpn::{Cmd, ConnectParams, Event, EventKind, Status};

const MAX_LOG_LINES: usize = 4000;

/// What the window shows for one connection.
struct ConnView {
    status: Status,
    connected_at: Option<Instant>,
    log: Vec<String>,
    response_input: String,
}

impl Default for ConnView {
    fn default() -> Self {
        Self { status: Status::Disconnected, connected_at: None, log: Vec::new(), response_input: String::new() }
    }
}

impl ConnView {
    fn push(&mut self, line: String) {
        self.log.push(line);
        if self.log.len() > MAX_LOG_LINES {
            let drop = self.log.len() - MAX_LOG_LINES;
            self.log.drain(..drop);
        }
    }

    fn uptime(&self) -> Option<String> {
        self.connected_at.filter(|_| self.status == Status::Connected).map(|t| uptime(t.elapsed()))
    }
}

pub struct App {
    cfg: config::Config,
    password: String,
    has_saved_password: bool,
    /// By connection id: a profile id, or `pid-<n>` for an openconnect
    /// process that belongs to no profile.
    conns: BTreeMap<String, ConnView>,
    cmd_tx: Sender<Cmd>,
    events: Receiver<Event>,
    checks: Option<Vec<preflight::Check>>,
    /// The sudoers Setup card is hidden unless the NOPASSWD rule is missing.
    needs_setup: bool,
    /// Text box for adding a split-tunnel entry.
    new_route: String,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply(&cc.egui_ctx);

        let cfg = config::load();

        let (ev_tx, events) = std::sync::mpsc::channel();
        let cmd_tx = vpn::spawn(cc.egui_ctx.clone(), ev_tx);

        let mut app = Self {
            cfg,
            password: String::new(),
            has_saved_password: false,
            conns: BTreeMap::new(),
            cmd_tx,
            events,
            checks: None,
            needs_setup: !preflight::sudoers_ok(),
            new_route: String::new(),
        };
        app.load_password();

        // Zero-touch launch when everything needed is already saved.
        let auto: Vec<String> = app
            .cfg
            .profiles
            .iter()
            .filter(|p| p.auto_connect && p.save_password && p.is_ready())
            .map(|p| p.id.clone())
            .collect();
        for id in auto {
            app.connect(&id);
        }
        app
    }

    /// Load the active profile's saved password into the form.
    fn load_password(&mut self) {
        self.password.clear();
        self.has_saved_password = false;
        match secrets::load(&self.cfg.active) {
            Ok(Some(p)) => {
                self.password = p;
                self.has_saved_password = true;
            }
            Ok(None) => {}
            Err(e) => eprintln!("keyring: {e}"),
        }
    }

    fn select_profile(&mut self, id: String) {
        if id == self.cfg.active {
            return;
        }
        self.cfg.active = id;
        self.new_route.clear();
        self.load_password();
        if let Err(e) = config::save(&self.cfg) {
            self.push_note(&format!("could not save settings: {e}"));
        }
    }

    fn add_profile(&mut self) {
        let mut n = self.cfg.profiles.len() + 1;
        while self.cfg.profiles.iter().any(|p| p.name == format!("Profile {n}")) {
            n += 1;
        }
        let mut p = config::Profile::new(&format!("Profile {n}"));
        // Two connected profiles can't route the same host, so don't suggest
        // one that is already taken.
        p.split_routes.retain(|r| !self.cfg.profiles.iter().any(|o| o.split_routes.contains(r)));
        let id = p.id.clone();
        self.cfg.profiles.push(p);
        self.select_profile(id);
    }

    fn delete_active_profile(&mut self) {
        if self.cfg.profiles.len() < 2 {
            return;
        }
        let id = self.cfg.active.clone();
        if let Err(e) = secrets::forget(&id) {
            self.push_note(&format!("could not remove saved password: {e}"));
        }
        let label = self.cfg.active().label();
        let idx = self.cfg.active_index();
        self.cfg.profiles.remove(idx);
        self.conns.remove(&id);
        let next = self.cfg.profiles[idx.min(self.cfg.profiles.len() - 1)].id.clone();
        // Force the switch even though `active` still names the deleted id.
        self.cfg.active = String::new();
        self.select_profile(next);
        self.push_note(&format!("profile \"{label}\" deleted"));
    }

    fn status(&self, id: &str) -> Status {
        self.conns.get(id).map_or(Status::Disconnected, |c| c.status)
    }

    fn connect(&mut self, id: &str) {
        let Some(profile) = self.cfg.profile(id).cloned() else { return };
        let selected = id == self.cfg.active;
        let typed = if selected { self.password.clone() } else { String::new() };
        let password = if !typed.is_empty() {
            typed.clone()
        } else {
            match secrets::load(id) {
                Ok(Some(p)) => p,
                Ok(None) => {
                    // Show the form where the password can be typed.
                    self.select_profile(id.to_string());
                    self.push_note("no password available — type one first");
                    return;
                }
                Err(e) => {
                    self.note_for(id, &format!("keyring: {e}"));
                    return;
                }
            }
        };
        if profile.save_password && !typed.is_empty() {
            match secrets::store(id, &typed) {
                Ok(()) => {
                    self.has_saved_password = true;
                    self.push_note("password saved to keyring");
                }
                Err(e) => self.push_note(&format!("could not save password: {e}")),
            }
        }
        if let Err(e) = config::save(&self.cfg) {
            self.note_for(id, &format!("could not save settings: {e}"));
        }
        let _ = self.cmd_tx.send(Cmd::Connect(ConnectParams {
            profile_id: profile.id.clone(),
            label: profile.label(),
            server: profile.server,
            username: profile.username,
            servercert: profile.servercert,
            password,
            split_routes: profile.split_tunnel.then_some(profile.split_routes),
            vpn_dns: profile.vpn_dns,
        }));
    }

    fn forget(&mut self) {
        if let Err(e) = secrets::forget(&self.cfg.active) {
            self.push_note(&format!("could not remove saved password: {e}"));
            return;
        }
        self.has_saved_password = false;
        self.password.clear();
        self.cfg.active_mut().save_password = false;
        let _ = config::save(&self.cfg);
        self.push_note("saved password removed");
    }

    /// Note in the selected profile's log.
    fn push_note(&mut self, s: &str) {
        let id = self.cfg.active.clone();
        self.note_for(&id, s);
    }

    fn note_for(&mut self, id: &str, s: &str) {
        self.conns.entry(id.to_string()).or_default().push(format!("◈ {s}"));
    }

    fn handle_event(&mut self, Event { id, kind }: Event) {
        match kind {
            EventKind::Status(s) => {
                let c = self.conns.entry(id.clone()).or_default();
                match s {
                    Status::Connected => c.connected_at = Some(Instant::now()),
                    Status::Disconnected => {
                        c.connected_at = None;
                        c.response_input.clear();
                    }
                    _ => {}
                }
                c.status = s;
                // Processes outside our profiles leave the list when they end.
                if s == Status::Disconnected && self.cfg.profile(&id).is_none() {
                    self.conns.remove(&id);
                }
            }
            EventKind::Log(line) => self.conns.entry(id).or_default().push(line),
            EventKind::CertPinned(fp) => {
                let changed = match self.cfg.profile_mut(&id) {
                    Some(p) if p.servercert != fp => {
                        p.servercert = fp;
                        true
                    }
                    _ => false,
                };
                if changed {
                    match config::save(&self.cfg) {
                        Ok(()) => self.note_for(&id, "server certificate pinned — future connections won't ask"),
                        Err(e) => self.note_for(&id, &format!("could not save pinned certificate: {e}")),
                    }
                }
            }
            EventKind::Note(n) => {
                if n.contains("sudoers rule") {
                    self.needs_setup = true;
                }
                // Problems with a process that has no log of its own.
                let id = if self.cfg.profile(&id).is_some() { id } else { self.cfg.active.clone() };
                self.note_for(&id, &n);
            }
        }
    }
}

fn status_appearance(status: Status) -> (&'static str, egui::Color32) {
    match status {
        Status::Connected => ("Connected", theme::GREEN),
        Status::Connecting => ("Connecting…", theme::YELLOW),
        Status::Disconnecting => ("Disconnecting…", theme::OVERLAY1),
        Status::Disconnected => ("Not connected", theme::OVERLAY1),
    }
}

impl eframe::App for App {
    /// Runs even while the window is hidden — keeps state fresh while the
    /// manager thread streams events, without waking the renderer.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let mut any = false;
        while let Ok(ev) = self.events.try_recv() {
            any = true;
            self.handle_event(ev);
        }
        if any {
            ctx.request_repaint();
        }
        // Tick the uptime display while connected.
        if self.conns.values().any(|c| c.status == Status::Connected) {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let running = self.status(&self.cfg.active) != Status::Disconnected;
        let profile_ready = self.cfg.active().is_ready();

        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // Page padding so the content column doesn't touch the window
                // edges; the header then aligns with the card borders.
                egui::Frame::NONE
                    .outer_margin(Margin {
                        left: 16,
                        right: 16,
                        top: 12,
                        bottom: 18,
                    })
                    .show(ui, |ui| {
                        self.header(ui);
                        ui.add_space(12.0);

                        self.connections_card(ui);
                        self.status_card(ui, running);
                        ui.add_space(12.0);

                        self.profile_card(ui, profile_ready, running);
                        ui.add_space(12.0);

                        if let Some(checks) = self.checks.clone() {
                            self.diagnostics_card(ui, &checks);
                            ui.add_space(12.0);
                        }

                        if self.needs_setup {
                            self.setup_card(ui);
                            ui.add_space(12.0);
                        }

                        self.log_card(ui);
                    });
            });
    }
}

// ---- sections ---------------------------------------------------------------

impl App {
    fn header(&mut self, ui: &mut egui::Ui) {
        // Several profiles: count them; the selected one has its own card.
        let connected = self.conns.values().filter(|c| c.status == Status::Connected).count();
        let (label, color) = if self.cfg.profiles.len() > 1 && connected > 0 {
            (format!("{connected} connected"), theme::GREEN)
        } else {
            let (label, color) = status_appearance(self.status(&self.cfg.active));
            (label.to_string(), color)
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new("OpenConnect").size(19.0).strong().color(theme::TEXT));
            ui.label(RichText::new("VPN").size(19.0).color(theme::OVERLAY0));
            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                let (bg, stroke, text) = pill_colors(color);
                egui::Frame::NONE
                    .fill(bg)
                    .stroke(stroke)
                    .corner_radius(999.0)
                    .inner_margin(Margin::symmetric(10, 3))
                    .show(ui, |ui| {
                        ui.label(RichText::new(label).small().strong().color(text));
                    });
            });
        });
    }

    /// Every VPN with its own connect button. Hidden while there is only one.
    fn connections_card(&mut self, ui: &mut egui::Ui) {
        let mut rows: Vec<(String, String)> = self.cfg.profiles.iter().map(|p| (p.id.clone(), p.label())).collect();
        for (id, c) in &self.conns {
            if c.status != Status::Disconnected && self.cfg.profile(id).is_none() {
                let label = match id.strip_prefix("pid-") {
                    Some(pid) => format!("Other openconnect (pid {pid})"),
                    None => "Deleted profile".into(),
                };
                rows.push((id.clone(), label));
            }
        }
        if rows.len() < 2 {
            return;
        }
        let mut select = None;
        let mut connect = None;
        let mut disconnect = None;
        card(ui, |ui| {
            ui.label(RichText::new("Connections").small().strong().color(theme::SUBTEXT1));
            ui.add_space(4.0);
            for (id, label) in &rows {
                let status = self.status(id);
                let (text, color) = status_appearance(status);
                let detail = self.conns.get(id).and_then(|c| c.uptime()).unwrap_or_else(|| text.into());
                let profile = self.cfg.profile(id);
                ui.horizontal(|ui| {
                    // As tall as the buttons, so the dot is centred on them.
                    status_dot(ui, color, 30.0);
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        match status {
                            Status::Disconnected => {
                                let ready = profile.is_some_and(|p| p.is_ready());
                                ui.add_enabled_ui(ready, |ui| {
                                    if small_button(ui, "Connect") {
                                        connect = Some(id.clone());
                                    }
                                });
                            }
                            Status::Connecting | Status::Connected => {
                                if small_button(ui, "Disconnect") {
                                    disconnect = Some(id.clone());
                                }
                            }
                            Status::Disconnecting => {}
                        }
                        ui.label(RichText::new(detail).small().color(theme::OVERLAY1));
                        ui.with_layout(Layout::left_to_right(egui::Align::Center), |ui| {
                            let name = RichText::new(label).color(theme::TEXT);
                            if profile.is_some() {
                                let row = egui::Button::selectable(*id == self.cfg.active, name).truncate();
                                if ui.add(row).clicked() {
                                    select = Some(id.clone());
                                }
                            } else {
                                ui.add(egui::Label::new(name).truncate());
                            }
                        });
                    });
                });
            }
        });
        ui.add_space(12.0);
        if let Some(id) = select {
            self.select_profile(id);
        }
        if let Some(id) = connect {
            self.connect(&id);
        }
        if let Some(id) = disconnect {
            let _ = self.cmd_tx.send(Cmd::Disconnect(id));
        }
    }

    fn status_card(&mut self, ui: &mut egui::Ui, running: bool) {
        let id = self.cfg.active.clone();
        let status = self.status(&id);
        let (title, color) = status_appearance(status);

        card(ui, |ui| {
            ui.horizontal(|ui| {
                status_dot(ui, color, 12.0);
                ui.label(RichText::new(title).size(16.0).strong().color(color));
                if let Some(up) = self.conns.get(&id).and_then(|c| c.uptime()) {
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(up).small().color(theme::OVERLAY1));
                    });
                }
            });

            let p = self.cfg.active();
            if !p.server.trim().is_empty() {
                let routes = if p.split_tunnel {
                    let n = p.split_routes.iter().filter(|e| !e.trim().is_empty()).count();
                    format!("split tunnel — {n} {} via VPN", if n == 1 { "entry" } else { "entries" })
                } else if self.cfg.profiles.len() > 1 {
                    "all traffic via VPN, except other profiles' split tunnels".into()
                } else {
                    "all traffic via VPN".into()
                };
                info_row(ui, "Profile", &p.label());
                info_row(ui, "Server", p.server.trim());
                info_row(ui, "User", p.username.trim());
                info_row(ui, "Routes", &routes);
            } else {
                ui.label(RichText::new("Fill in your profile below to get started").small().color(theme::SUBTEXT0));
            }

            ui.add_space(12.0);

            let (label, fill, enabled, is_connect) = match status {
                Status::Disconnected => ("Connect", theme::GREEN.gamma_multiply(0.80), true, true),
                Status::Connecting | Status::Connected => ("Disconnect", theme::RED.gamma_multiply(0.85), true, false),
                Status::Disconnecting => ("Disconnecting…", theme::SURFACE1, false, false),
            };
            let button = egui::Button::new(RichText::new(label).size(14.5).strong().color(theme::CRUST))
                .fill(fill)
                .corner_radius(8.0);
            let resp = ui.add_sized([ui.available_width(), 38.0], button);
            if enabled && resp.clicked() {
                if is_connect {
                    self.connect(&id);
                } else {
                    let _ = self.cmd_tx.send(Cmd::Disconnect(id.clone()));
                }
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if small_button(ui, "Forget password") {
                    self.forget();
                }
                if small_button(ui, "Preflight") {
                    self.checks = Some(preflight::run_checks());
                }
            });

            // Extra prompt answer (2FA etc.) while the connection is up.
            if running {
                ui.add_space(8.0);
                let input = &mut self.conns.entry(id.clone()).or_default().response_input;
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Answer").small().color(theme::OVERLAY1));
                    let te = TextEdit::singleline(input)
                        .hint_text("for extra prompts (e.g. 2FA)")
                        .desired_width(ui.available_width() - 70.0);
                    let resp = ui.add(te);
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if (enter || small_button(ui, "Send"))
                        && !input.trim().is_empty()
                    {
                        let _ = self.cmd_tx.send(Cmd::Respond(id.clone(), input.trim().to_string()));
                        input.clear();
                    }
                });
            }
        });
    }

    fn profile_card(&mut self, ui: &mut egui::Ui, profile_ready: bool, running: bool) {
        let incomplete = !profile_ready || !self.has_saved_password;
        card(ui, |ui| {
            let p = self.cfg.active();
            let hint = if profile_ready {
                format!("{} · {} · {}", p.label(), p.server.trim(), p.username.trim())
            } else {
                format!("{} · not configured yet", p.label())
            };
            egui::CollapsingHeader::new(
                RichText::new(format!("Profile   {hint}")).strong().color(theme::SUBTEXT1).small(),
            )
            // Fixed id: the title text changes, and egui derives ids from it.
            .id_salt("profile-card")
            .default_open(incomplete)
                .show(ui, |ui| {
                    ui.add_space(6.0);
                    self.profile_picker(ui, running);
                    ui.add_space(6.0);

                    // Editing the profile in use would desync the status shown.
                    ui.add_enabled_ui(!running, |ui| {
                        field(ui, "Name", &mut self.cfg.active_mut().name, false, "e.g. Office");
                        field(ui, "Server", &mut self.cfg.active_mut().server, false, "VPN gateway (IP or hostname)");
                        field(ui, "Username", &mut self.cfg.active_mut().username, false, "");
                        let pw_hint = if self.has_saved_password {
                            "saved in keyring — type to replace"
                        } else {
                            "password"
                        };
                        field(ui, "Password", &mut self.password, true, pw_hint);

                        ui.add_space(4.0);
                        checkbox(ui, &mut self.cfg.active_mut().save_password, "Save password in keyring");
                        checkbox(ui, &mut self.cfg.active_mut().auto_connect, "Connect this profile automatically at launch");

                        ui.add_space(8.0);
                        self.split_tunnel_section(ui);
                    });
                    if running {
                        ui.label(
                            RichText::new("Disconnect to edit this profile")
                                .small()
                                .italics()
                                .color(theme::OVERLAY1),
                        );
                    }
                });
        });
    }

    fn profile_picker(&mut self, ui: &mut egui::Ui, running: bool) {
        let mut selected: Option<String> = None;
        let mut add = false;
        let mut delete = false;
        ui.horizontal(|ui| {
            ui.add_sized([78.0, 19.0], egui::Label::new(RichText::new("Profile").small().color(theme::OVERLAY1)));
            egui::ComboBox::from_id_salt("profile-picker")
                .selected_text(self.cfg.active().label())
                .width(ui.available_width() - 150.0)
                .show_ui(ui, |ui| {
                    for p in &self.cfg.profiles {
                        if ui.selectable_label(p.id == self.cfg.active, p.label()).clicked() {
                            selected = Some(p.id.clone());
                        }
                    }
                });
            add = small_button(ui, "+ New");
            if self.cfg.profiles.len() > 1 {
                delete = ui.add_enabled_ui(!running, |ui| small_button(ui, "Delete")).inner;
            }
        });
        if let Some(id) = selected {
            self.select_profile(id);
        }
        if add {
            self.add_profile();
        }
        if delete {
            self.delete_active_profile();
        }
    }

    fn split_tunnel_section(&mut self, ui: &mut egui::Ui) {
        let p = self.cfg.active_mut();
        checkbox(ui, &mut p.split_tunnel, "Split tunnel — only the hosts below use the VPN");
        if !p.split_tunnel {
            ui.label(
                RichText::new(
                    "Off: all traffic goes through this VPN, except what other connected profiles \
                     list in their split tunnel. Only one connected profile can have this off.",
                )
                    .small()
                    .color(theme::OVERLAY1),
            );
            return;
        }
        ui.label(
            RichText::new(
                "IPs, networks (10.0.0.0/8), hostnames or URLs. Several split-tunnel profiles can be \
                 connected at once. Hostnames are looked up when you connect; ones your normal DNS \
                 doesn't know are looked up with this VPN's DNS.",
            )
            .small()
            .color(theme::OVERLAY1),
        );
        ui.add_space(4.0);

        let mut remove: Option<usize> = None;
        for (i, entry) in p.split_routes.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                let valid = entry.trim().is_empty() || split::parse_entry(entry).is_ok();
                let mut te = TextEdit::singleline(entry).desired_width(ui.available_width() - 40.0);
                if !valid {
                    te = te.text_color(theme::RED);
                }
                ui.add(te);
                if small_button(ui, "✕") {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            p.split_routes.remove(i);
        }

        ui.horizontal(|ui| {
            let te = TextEdit::singleline(&mut self.new_route)
                .hint_text("add host or network")
                .desired_width(ui.available_width() - 56.0);
            let resp = ui.add(te);
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (enter || small_button(ui, "Add")) && !self.new_route.trim().is_empty() {
                let entry = self.new_route.trim().to_string();
                let p = self.cfg.active_mut();
                if !p.split_routes.contains(&entry) {
                    p.split_routes.push(entry);
                }
                self.new_route.clear();
            }
        });
        checkbox(ui, &mut self.cfg.active_mut().vpn_dns, "Always use this VPN's DNS for the hostnames above");
        if self.cfg.active().split_routes.is_empty() {
            ui.label(RichText::new("The list is empty — nothing would be routed.").small().color(theme::PEACH));
        }
    }

    fn diagnostics_card(&mut self, ui: &mut egui::Ui, checks: &[preflight::Check]) {
        let all_ok = checks.iter().all(|c| c.ok);
        let (title, color) = if all_ok {
            ("Diagnostics — all checks passed", theme::GREEN)
        } else {
            ("Diagnostics — some checks failed", theme::PEACH)
        };
        card(ui, |ui| {
            egui::CollapsingHeader::new(RichText::new(title).strong().color(color).small())
                // Fixed id: the title text changes, and egui derives ids from it.
                .id_salt("diagnostics-card")
                .default_open(true)
                .show(ui, |ui| {
                    ui.add_space(6.0);
                    for c in checks {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(if c.ok { "✓" } else { "✗" })
                                    .strong()
                                    .color(if c.ok { theme::GREEN } else { theme::RED }),
                            );
                            ui.label(RichText::new(c.name).small().color(theme::SUBTEXT1));
                        });
                        ui.label(RichText::new(&c.detail).small().color(theme::OVERLAY1));
                    }
                });
        });
    }

    fn setup_card(&mut self, ui: &mut egui::Ui) {
        let user = std::env::var("USER").unwrap_or_else(|_| "your-username".into());
        let oc = vpn::openconnect();
        let sudoers_line = vpn::sudoers_line(&user);
        // `tee` rather than `install /dev/stdin`: BSD install (macOS) rejects stdin.
        const F: &str = "/etc/sudoers.d/openconnect-gui";
        let setup_cmd = format!(
            "echo '{sudoers_line}' | sudo tee {F} >/dev/null && sudo chmod 440 {F} && sudo visudo -cf {F}"
        );
        let scope_note = format!(
            "{oc} * allows any openconnect command to run as root — \
             the same power your sudo password already grants on this single-user machine. \
             To tighten it, list the exact arguments your connection uses instead of *."
        );
        card(ui, |ui| {
            egui::CollapsingHeader::new(
                RichText::new("Setup · passwordless sudo   one-time").strong().color(theme::SUBTEXT1).small(),
            )
            // Fixed id: the title text changes, and egui derives ids from it.
            .id_salt("setup-card")
            .default_open(true)
                .show(ui, |ui| {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "The GUI runs as your user and starts and stops openconnect through sudo. \
                             Create this file once so no password prompt is needed. If you set this \
                             up before version 0.1.8, replace it: stopping one VPN while another \
                             stays connected needs the new line.",
                        )
                        .small()
                        .color(theme::SUBTEXT1),
                    );
                    code_block(ui, &sudoers_line);
                    if ui.button(RichText::new("Copy line").small()).clicked() {
                        ui.ctx().copy_text(sudoers_line.clone());
                    }
                    ui.label(RichText::new("Then run in a terminal:").small().color(theme::SUBTEXT1));
                    code_block(ui, &setup_cmd);
                    if ui.button(RichText::new("Copy command").small()).clicked() {
                        ui.ctx().copy_text(setup_cmd.clone());
                    }
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(&scope_note)
                        .small()
                        .color(theme::OVERLAY1),
                    );
                });
        });
    }

    fn log_card(&mut self, ui: &mut egui::Ui) {
        let title = if self.cfg.profiles.len() > 1 { format!("Log · {}", self.cfg.active().label()) } else { "Log".into() };
        ui.label(RichText::new(title).small().strong().color(theme::SUBTEXT1));
        let log = self.conns.get(&self.cfg.active).map(|c| c.log.as_slice()).unwrap_or_default();
        egui::Frame::NONE
            .fill(theme::CRUST)
            .stroke(Stroke::new(1.0, theme::SURFACE0))
            .corner_radius(12.0)
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ScrollArea::vertical()
                    .max_height(220.0)
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        if log.is_empty() {
                            ui.set_min_width(ui.available_width());
                            ui.vertical_centered(|ui| {
                                ui.add_space(24.0);
                                ui.label(
                                    RichText::new("no output yet")
                                        .small()
                                        .italics()
                                        .color(theme::OVERLAY1),
                                );
                            });
                        }
                        for line in log {
                            ui.label(RichText::new(line).monospace().size(11.5).color(log_color(line)));
                        }
                    });
            });
    }
}

// ---- helpers ----------------------------------------------------------------

/// A compact secondary button with a visible surface fill, so it doesn't
/// read as disabled next to the primary connect button.
fn small_button(ui: &mut egui::Ui, label: &str) -> bool {
    ui.add(
        egui::Button::new(RichText::new(label).small().color(theme::SUBTEXT1))
            .fill(theme::SURFACE0)
            .stroke(Stroke::new(1.0, theme::SURFACE1))
            .corner_radius(8.0),
    )
    .clicked()
}

/// Tinted background for the header status pill: a dim wash of the status
/// color, or a neutral surface for the grey idle/transition states.
/// Returns (fill, stroke, text color).
fn pill_colors(color: egui::Color32) -> (egui::Color32, egui::Stroke, egui::Color32) {
    let neutral = color == theme::OVERLAY1;
    let bg = if neutral { theme::SURFACE1 } else { color.gamma_multiply(0.16) };
    let stroke_color = if neutral { theme::SURFACE2 } else { color.gamma_multiply(0.45) };
    let text = if neutral { theme::SUBTEXT1 } else { color };
    (bg, Stroke::new(1.0, stroke_color), text)
}

fn card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(theme::MANTLE)
        .stroke(Stroke::new(1.0, theme::SURFACE0))
        .corner_radius(12.0)
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add_contents(ui);
        });
}

fn code_block(ui: &mut egui::Ui, text: &str) {
    egui::Frame::NONE
        .fill(theme::CRUST)
        .corner_radius(8.0)
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(text).monospace().size(11.5).color(theme::TEXT));
        });
    ui.add_space(4.0);
}

fn status_dot(ui: &mut egui::Ui, color: egui::Color32, height: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, height), Sense::hover());
    ui.painter().circle_filled(rect.center(), 5.0, color);
}

fn field(ui: &mut egui::Ui, label: &str, value: &mut String, secret: bool, hint: &str) {
    ui.horizontal(|ui| {
        ui.add_sized([78.0, 19.0], egui::Label::new(RichText::new(label).small().color(theme::OVERLAY1)));
        let mut te = TextEdit::singleline(value).desired_width(ui.available_width() - 8.0);
        if secret {
            te = te.password(true);
        }
        if !hint.is_empty() {
            te = te.hint_text(hint);
        }
        ui.add(te);
    });
}

fn info_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.add_sized([52.0, 16.0], egui::Label::new(RichText::new(label).small().color(theme::OVERLAY1)));
        ui.label(RichText::new(value).small().color(theme::SUBTEXT1));
    });
}

fn checkbox(ui: &mut egui::Ui, checked: &mut bool, label: &str) {
    ui.checkbox(checked, RichText::new(label).small().color(theme::SUBTEXT0));
}

fn uptime(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("up {}h {:02}m", s / 3600, (s % 3600) / 60)
    } else {
        format!("up {}m {:02}s", s / 60, s % 60)
    }
}

fn log_color(line: &str) -> egui::Color32 {
    if line.starts_with('◈') {
        theme::YELLOW
    } else if [
        "failed",
        "Failed",
        "error",
        "Error",
        "denied",
        "password is required",
        "aborted",
    ]
    .iter()
    .any(|k| line.contains(k))
    {
        theme::RED
    } else if line.contains("connected") || line.contains("Connected") || line.contains("Established") {
        theme::GREEN
    } else {
        theme::SUBTEXT0
    }
}
