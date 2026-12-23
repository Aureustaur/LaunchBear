//! Desktop window for LaunchBear.
//!
//! Four tabs: **Play** starts a version from the local cache, **Server** sets
//! up and runs a local Paper or Vanilla server, **Install** fetches the Mojang
//! version list and downloads the versions you pick, and **Settings** holds
//! launcher settings. The Install tab and server setup use the network; Play
//! and starting a configured local server stay offline.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui;
use mc_offline_launcher::config::{LauncherConfig, LauncherPaths};
use mc_offline_launcher::server::{DEFAULT_SERVER_MOTD, eula_is_accepted};
use mc_offline_launcher::update::UpdateCheck;
use mc_offline_launcher::{
    CachedVersion, DEFAULT_SERVER_NAME, ImportReport, InstallOutcome, JavaRuntime,
    LEGACY_JAVA_MAJOR, LaunchOutcome, LaunchRequest, LocalServerConfig, RemoteVersion,
    RunningServer, ServerKind, ServerSetupReport, ServerSetupRequest, build_launch_plan,
    build_server_plan, check_latest, choose_java, download_and_install_update,
    fetch_paper_versions, find_minecraft_dir, import_minecraft_data, list_cached,
    list_java_runtimes, load_server_config, remote_version_list, remove_unused_java,
    remove_version, restart_self, save_server_config, setup_server, sync_server_properties,
    sync_with_progress, update::current_version, write_eula,
};

/// The logo is compiled into the binary, so the window needs no extra file.
const LOGO_JPEG: &[u8] = include_bytes!("../../LaunchBear_icon.jpeg");
const LOGO_EDGE: u32 = 256;

/// Decode the logo once and scale it down for the texture and the window icon.
fn logo_rgba() -> (u32, u32, Vec<u8>) {
    let decoded = image::load_from_memory(LOGO_JPEG)
        .expect("the bundled logo must be a readable image")
        .resize_exact(LOGO_EDGE, LOGO_EDGE, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let (width, height) = decoded.dimensions();
    (width, height, decoded.into_raw())
}

#[derive(Debug)]
enum Status {
    Idle,
    Running,
    Finished {
        code: i32,
        log_path: PathBuf,
        tail: String,
    },
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Play,
    Server,
    Install,
    Settings,
}

/// Messages from the local server setup thread.
enum ServerSetupEvent {
    Progress(String),
    Done(Result<ServerSetupReport, String>),
}

/// Messages from the in-app update download/install thread.
enum UpdateInstallEvent {
    Progress(String),
    Done(Result<InstallOutcome, String>),
}

/// Messages from the install thread.
enum InstallEvent {
    Progress(String),
    Finished {
        id: String,
        downloaded: usize,
        skipped: usize,
        error: Option<String>,
    },
    Done {
        ok: usize,
        failed: usize,
    },
}

struct GuiApp {
    logo: egui::TextureHandle,
    tab: Tab,
    paths: LauncherPaths,
    config: LauncherConfig,
    username: String,
    server_text: String,
    port_text: String,
    versions: Vec<CachedVersion>,
    selected_version: Option<String>,
    status: Status,
    game: Option<Receiver<Result<LaunchOutcome, String>>>,
    last_refresh: Instant,
    remote_versions: Vec<RemoteVersion>,
    remote_loading: bool,
    remote_error: Option<String>,
    remote_rx: Option<Receiver<Result<Vec<RemoteVersion>, String>>>,
    show_snapshots: bool,
    checked: HashSet<String>,
    /// Installed versions the user unchecked, to delete when they press the button.
    uninstall: HashSet<String>,
    install_busy: bool,
    install_status: String,
    install_rx: Option<Receiver<InstallEvent>>,
    remove_confirm: Option<String>,
    info: Option<String>,
    java_runtimes: Vec<JavaRuntime>,
    needed_majors: HashSet<u32>,
    importing: bool,
    import_rx: Option<Receiver<Result<ImportReport, String>>>,
    update_busy: bool,
    update_rx: Option<Receiver<Result<Option<UpdateCheck>, String>>>,
    /// The last answer of the update check, if there was one.
    update_result: Option<Result<Option<UpdateCheck>, String>>,
    /// A newer release, when the last check found one.
    update_news: Option<UpdateCheck>,
    update_install_busy: bool,
    update_install_status: String,
    update_install_rx: Option<Receiver<UpdateInstallEvent>>,
    update_installed: Option<InstallOutcome>,
    update_install_error: Option<String>,
    /// Saved local server configuration (`servers/local/server.toml`).
    srv_config: Option<LocalServerConfig>,
    srv_kind: ServerKind,
    srv_version_text: String,
    srv_port_text: String,
    srv_ram_text: String,
    srv_motd_text: String,
    srv_offline_mode: bool,
    srv_eula_accepted: bool,
    srv_status: String,
    srv_error: Option<String>,
    srv_setup_busy: bool,
    srv_setup_rx: Option<Receiver<ServerSetupEvent>>,
    paper_versions: Vec<String>,
    paper_loading: bool,
    paper_error: Option<String>,
    paper_rx: Option<Receiver<Result<Vec<String>, String>>>,
    running_server: Option<RunningServer>,
    srv_last_logs: Vec<String>,
    srv_cmd_text: String,
}

/// Dropdown text for one cached version.
fn version_label(version: &CachedVersion) -> String {
    let mut label = version.id.clone();
    if let Some(java) = version.java_major {
        label.push_str(&format!("  (Java {java})"));
    }
    if !version.ready {
        label.push_str("  - no client jar");
    }
    label
}

/// Checkbox text for one version of the Mojang list.
fn remote_label(version: &RemoteVersion, installed: bool, removing: bool) -> String {
    let mut label = version.id.clone();
    if version.kind != "release" {
        label.push_str(&format!("  ({})", version.kind));
    }
    if let Some(date) = version.release_time.as_deref().and_then(|d| d.get(0..10)) {
        label.push_str(&format!("  {date}"));
    }
    if installed {
        label.push_str("  - installed");
    }
    if removing {
        label.push_str("  - will be removed");
    }
    label
}

impl GuiApp {
    fn new(paths: LauncherPaths, logo_data: (u32, u32, &[u8]), ctx: &egui::Context) -> Self {
        let (width, height, rgba) = logo_data;
        let logo = ctx.load_texture(
            "launchbear",
            egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], rgba),
            egui::TextureOptions::LINEAR,
        );
        let config = paths.load_config().unwrap_or_default();
        let srv_config = load_server_config(&paths, DEFAULT_SERVER_NAME)
            .ok()
            .flatten();
        let (
            srv_kind,
            srv_version_text,
            srv_port_text,
            srv_ram_text,
            srv_motd_text,
            srv_offline_mode,
            srv_eula_accepted,
        ) = match &srv_config {
            Some(srv) => {
                let eula = srv.eula_accepted
                    || eula_is_accepted(&paths.server_dir(DEFAULT_SERVER_NAME));
                (
                    srv.kind,
                    srv.version.clone(),
                    srv.port.to_string(),
                    srv.ram_mb.to_string(),
                    srv.motd.clone(),
                    srv.offline_mode,
                    eula,
                )
            }
            None => (
                ServerKind::Paper,
                config.default_version.clone().unwrap_or_default(),
                "25565".to_string(),
                "2048".to_string(),
                DEFAULT_SERVER_MOTD.to_string(),
                true,
                false,
            ),
        };
        let mut app = Self {
            logo,
            tab: Tab::Play,
            paths,
            username: config.username.clone(),
            server_text: config.server_ip.clone().unwrap_or_default(),
            port_text: config.server_port.to_string(),
            config,
            versions: Vec::new(),
            selected_version: None,
            status: Status::Idle,
            game: None,
            last_refresh: Instant::now(),
            remote_versions: Vec::new(),
            remote_loading: false,
            remote_error: None,
            remote_rx: None,
            show_snapshots: false,
            checked: HashSet::new(),
            uninstall: HashSet::new(),
            install_busy: false,
            install_status: String::new(),
            install_rx: None,
            remove_confirm: None,
            info: None,
            java_runtimes: Vec::new(),
            needed_majors: HashSet::new(),
            importing: false,
            import_rx: None,
            update_busy: false,
            update_rx: None,
            update_result: None,
            update_news: None,
            update_install_busy: false,
            update_install_status: String::new(),
            update_install_rx: None,
            update_installed: None,
            update_install_error: None,
            srv_config,
            srv_kind,
            srv_version_text,
            srv_port_text,
            srv_ram_text,
            srv_motd_text,
            srv_offline_mode,
            srv_eula_accepted,
            srv_status: String::new(),
            srv_error: None,
            srv_setup_busy: false,
            srv_setup_rx: None,
            paper_versions: Vec::new(),
            paper_loading: false,
            paper_error: None,
            paper_rx: None,
            running_server: None,
            srv_last_logs: Vec::new(),
            srv_cmd_text: String::new(),
        };
        app.refresh_versions();
        app.load_remote();
        if app.config.check_updates {
            app.start_update_check();
        }
        app
    }

    /// Read the cache again. Local files only.
    fn refresh_versions(&mut self) {
        self.versions = list_cached(&self.paths).unwrap_or_default();
        self.java_runtimes = list_java_runtimes(&self.paths).unwrap_or_default();
        self.needed_majors = self
            .versions
            .iter()
            .map(|version| version.java_major.unwrap_or(LEGACY_JAVA_MAJOR))
            .collect();
        self.last_refresh = Instant::now();

        let still_there = self
            .selected_version
            .as_ref()
            .is_some_and(|id| self.versions.iter().any(|version| &version.id == id));
        if !still_there {
            self.selected_version = self
                .config
                .default_version
                .clone()
                .filter(|id| {
                    self.versions
                        .iter()
                        .any(|version| &version.id == id && version.ready)
                })
                .or_else(|| {
                    self.versions
                        .iter()
                        .find(|version| version.ready)
                        .map(|version| version.id.clone())
                })
                .or_else(|| self.versions.first().map(|version| version.id.clone()));
        }
    }

    fn selected_is_ready(&self) -> bool {
        self.selected_version.as_ref().is_some_and(|id| {
            self.versions
                .iter()
                .any(|version| &version.id == id && version.ready)
        })
    }

    fn can_play(&self) -> bool {
        !self.username.trim().is_empty() && self.selected_is_ready() && self.game.is_none()
    }

    fn play(&mut self) {
        let Some(version) = self.selected_version.clone() else {
            self.status = Status::Failed("No cached version. Install one first.".to_string());
            return;
        };
        let username = self.username.trim().to_string();
        if username.is_empty() {
            self.status = Status::Failed("Enter a username.".to_string());
            return;
        }

        let port_text = self.port_text.trim().to_string();
        let port = if port_text.is_empty() {
            self.config.server_port
        } else {
            match port_text.parse::<u16>() {
                Ok(port) => port,
                Err(_) => {
                    self.status = Status::Failed("Port must be a number.".to_string());
                    return;
                }
            }
        };
        let server_ip = self.server_text.trim().to_string();
        let server = if server_ip.is_empty() {
            None
        } else {
            Some((server_ip.clone(), port))
        };

        let mut request = LaunchRequest {
            version: version.clone(),
            username: username.clone(),
            java: self.config.java_path.clone(),
            ram_mb: self.config.ram_mb,
            server,
            game_dir: self.paths.data_dir().join("game"),
            disable_tutorial: self.config.disable_tutorial,
        };

        let mut plan = match build_launch_plan(&self.paths, &request) {
            Ok(plan) => plan,
            Err(err) => {
                self.status = Status::Failed(err.to_string());
                return;
            }
        };

        // Use a local java of the right major version when the configured one
        // does not match, for example Java 17 for 1.20.1 with Java 27 set.
        if let Some(required) = plan.expected_java_major {
            let choice = choose_java(&self.paths, &request.java, Some(required));
            if choice.java != request.java {
                request.java = choice.java.clone();
                match build_launch_plan(&self.paths, &request) {
                    Ok(next) => plan = next,
                    Err(err) => {
                        self.status = Status::Failed(err.to_string());
                        return;
                    }
                }
                self.info = Some(format!("Using Java {required} from {}", choice.java));
            } else if let Some(note) = choice.note() {
                self.info = Some(format!(
                    "{note}. Run an install again while online to fetch one."
                ));
            }
        }

        self.config.username = username;
        self.config.server_ip = if server_ip.is_empty() {
            None
        } else {
            Some(server_ip)
        };
        self.config.server_port = port;
        self.config.default_version = Some(version);
        let _ = self.paths.save_config(&self.config);

        let log_path = self.paths.data_dir().join("last-launch.log");
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let _ = sender.send(plan.run_logged(&log_path).map_err(|err| err.to_string()));
        });
        self.game = Some(receiver);
        self.status = Status::Running;
    }

    fn poll_game(&mut self) {
        let Some(receiver) = &self.game else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok(outcome)) => {
                self.status = Status::Finished {
                    code: outcome.exit_code,
                    log_path: outcome.log_path,
                    tail: outcome.tail,
                };
                self.game = None;
            }
            Ok(Err(message)) => {
                self.status = Status::Failed(message);
                self.game = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.status = Status::Failed("The launcher thread stopped.".to_string());
                self.game = None;
            }
        }
    }

    /// Ask the network for the Mojang version list, off the UI thread.
    fn load_remote(&mut self) {
        if self.remote_loading {
            return;
        }
        self.remote_loading = true;
        self.remote_error = None;
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let _ = sender.send(remote_version_list().map_err(|err| err.to_string()));
        });
        self.remote_rx = Some(receiver);
    }

    fn poll_remote(&mut self) {
        let Some(receiver) = self.remote_rx.take() else {
            return;
        };
        let mut keep = true;
        match receiver.try_recv() {
            Ok(Ok(list)) => {
                self.remote_versions = list;
                self.remote_loading = false;
                self.remote_error = None;
                keep = false;
            }
            Ok(Err(message)) => {
                self.remote_error = Some(message);
                self.remote_loading = false;
                keep = false;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.remote_error = Some("The version list request stopped.".to_string());
                self.remote_loading = false;
                keep = false;
            }
        }
        if keep {
            self.remote_rx = Some(receiver);
        }
    }

    fn start_install(&mut self) {
        if self.install_busy || self.checked.is_empty() {
            return;
        }
        let mut ids: Vec<String> = self.checked.iter().cloned().collect();
        ids.sort();
        let paths = self.paths.clone();
        let (sender, receiver) = channel();

        std::thread::spawn(move || {
            let mut ok = 0usize;
            let mut failed = 0usize;
            for id in ids {
                let progress_sender = sender.clone();
                let progress = move |message: &str| {
                    let _ = progress_sender.send(InstallEvent::Progress(message.to_string()));
                };
                match sync_with_progress(&paths, &id, 8, false, &progress) {
                    Ok(report) => {
                        let error = if report.failures.is_empty() {
                            None
                        } else {
                            Some(format!("{} file(s) failed", report.failures.len()))
                        };
                        if error.is_none() {
                            ok += 1;
                        } else {
                            failed += 1;
                        }
                        let _ = sender.send(InstallEvent::Finished {
                            id,
                            downloaded: report.downloaded,
                            skipped: report.skipped,
                            error,
                        });
                    }
                    Err(err) => {
                        failed += 1;
                        let _ = sender.send(InstallEvent::Finished {
                            id,
                            downloaded: 0,
                            skipped: 0,
                            error: Some(err.to_string()),
                        });
                    }
                }
            }
            let _ = sender.send(InstallEvent::Done { ok, failed });
        });

        self.install_rx = Some(receiver);
        self.install_busy = true;
        self.install_status = "Starting ...".to_string();
    }

    fn poll_install(&mut self) {
        let Some(receiver) = self.install_rx.take() else {
            return;
        };
        let mut keep = true;
        loop {
            match receiver.try_recv() {
                Ok(InstallEvent::Progress(message)) => {
                    self.install_status = message;
                }
                Ok(InstallEvent::Finished {
                    id,
                    downloaded,
                    skipped,
                    error,
                }) => {
                    self.install_status = match error {
                        None => format!("{id}: {downloaded} downloaded, {skipped} already cached"),
                        Some(err) => format!("{id} failed: {err}"),
                    };
                }
                Ok(InstallEvent::Done { ok, failed }) => {
                    self.install_busy = false;
                    self.install_status = format!("Finished: {ok} installed, {failed} failed.");
                    self.checked.clear();
                    self.uninstall.clear();
                    self.refresh_versions();
                    keep = false;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.install_busy = false;
                    if self.install_status.is_empty() {
                        self.install_status = "Install stopped unexpectedly.".to_string();
                    }
                    keep = false;
                    break;
                }
            }
        }
        if keep {
            self.install_rx = Some(receiver);
        }
    }

    /// Copy name, options, worlds, servers, packs, mods and config from the
    /// old Minecraft folder. This reads local files only.
    /// Ask GitHub for the newest launcher. Needs internet, and only runs when
    /// the user turns the check on or presses the button.
    fn start_update_check(&mut self) {
        if self.update_busy {
            return;
        }
        self.update_busy = true;
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let _ = sender.send(check_latest().map_err(|err| err.to_string()));
        });
        self.update_rx = Some(receiver);
    }

    fn poll_update_check(&mut self) {
        let Some(receiver) = self.update_rx.take() else {
            return;
        };
        let mut keep = true;
        match receiver.try_recv() {
            Ok(answer) => {
                self.update_news = answer.clone().unwrap_or(None);
                self.update_result = Some(answer);
                self.update_busy = false;
                keep = false;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.update_result = Some(Err("The update check stopped.".to_string()));
                self.update_busy = false;
                keep = false;
            }
        }
        if keep {
            self.update_rx = Some(receiver);
        }
    }

    fn can_install_update(&self) -> bool {
        !self.update_install_busy && self.game.is_none() && self.running_server.is_none()
    }

    fn start_update_install(&mut self, news: UpdateCheck) {
        if !self.can_install_update() {
            return;
        }
        self.update_install_busy = true;
        self.update_install_error = None;
        self.update_installed = None;
        self.update_install_status = format!("Downloading LaunchBear v{} ...", news.latest);
        let paths = self.paths.clone();
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let progress = |msg: &str| {
                let _ = sender.send(UpdateInstallEvent::Progress(msg.to_string()));
            };
            let result =
                download_and_install_update(&paths, &news, true, &progress).map_err(|e| e.to_string());
            let _ = sender.send(UpdateInstallEvent::Done(result));
        });
        self.update_install_rx = Some(receiver);
    }

    fn poll_update_install(&mut self, ctx: &egui::Context) {
        let Some(receiver) = self.update_install_rx.take() else {
            return;
        };
        let mut keep = true;
        loop {
            match receiver.try_recv() {
                Ok(UpdateInstallEvent::Progress(message)) => {
                    self.update_install_status = message;
                }
                Ok(UpdateInstallEvent::Done(Ok(outcome))) => {
                    let close_now = outcome.launched_helper;
                    self.update_install_status = outcome.message.clone();
                    self.update_installed = Some(outcome);
                    self.update_install_error = None;
                    self.update_install_busy = false;
                    keep = false;
                    if close_now {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    break;
                }
                Ok(UpdateInstallEvent::Done(Err(message))) => {
                    self.update_install_error = Some(message);
                    self.update_install_status.clear();
                    self.update_install_busy = false;
                    keep = false;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.update_install_error =
                        Some("Update install stopped unexpectedly.".to_string());
                    self.update_install_busy = false;
                    keep = false;
                    break;
                }
            }
        }
        if keep {
            self.update_install_rx = Some(receiver);
        }
    }

    fn restart_for_update(&mut self, ctx: &egui::Context) {
        if self.game.is_some() || self.running_server.is_some() {
            return;
        }
        match restart_self() {
            Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(err) => self.update_install_error = Some(format!("Could not restart: {err}")),
        }
    }

    fn update_actions_ui(&mut self, ui: &mut egui::Ui, news: &UpdateCheck) {
        let busy_reason = if self.game.is_some() || self.running_server.is_some() {
            Some("Close Minecraft and stop any local server first.")
        } else {
            None
        };
        let mut install_clicked = false;
        let mut restart_clicked = false;

        ui.horizontal_wrapped(|ui| {
            if let Some(outcome) = &self.update_installed {
                ui.label(
                    egui::RichText::new(&outcome.message)
                        .color(egui::Color32::from_rgb(130, 190, 130)),
                );
                if outcome.needs_restart && !outcome.launched_helper {
                    let button = ui.add_enabled(
                        busy_reason.is_none(),
                        egui::Button::new("Restart LaunchBear"),
                    );
                    let button = match busy_reason {
                        Some(reason) => button.on_disabled_hover_text(reason),
                        None => button,
                    };
                    if button.clicked() {
                        restart_clicked = true;
                    }
                }
            } else if self.update_install_busy {
                ui.spinner();
                ui.label(&self.update_install_status);
            } else {
                ui.label(
                    egui::RichText::new(format!("LaunchBear {} is out.", news.latest))
                        .color(egui::Color32::from_rgb(130, 190, 130)),
                );
                let button = ui.add_enabled(
                    self.can_install_update(),
                    egui::Button::new("Download & Install"),
                );
                let button = match busy_reason {
                    Some(reason) => button.on_disabled_hover_text(reason),
                    None => button.on_hover_text(
                        "Downloads the matching package, verifies SHA256, and installs it.",
                    ),
                };
                if button.clicked() {
                    install_clicked = true;
                }
                ui.hyperlink_to("Open the release page", &news.url);
            }
        });

        if let Some(err) = &self.update_install_error {
            ui.label(
                egui::RichText::new(err)
                    .small()
                    .color(egui::Color32::from_rgb(220, 80, 80)),
            );
        }

        if install_clicked {
            self.start_update_install(news.clone());
        }
        if restart_clicked {
            self.restart_for_update(ui.ctx());
        }
    }

    fn start_import(&mut self) {
        if self.importing {
            return;
        }
        let Some(source) = find_minecraft_dir() else {
            self.info = Some("No .minecraft folder found on this computer.".to_string());
            return;
        };
        let game_dir = self.paths.data_dir().join("game");
        let (sender, receiver) = channel();
        self.importing = true;
        self.info = Some(format!("Importing from {} ...", source.display()));
        std::thread::spawn(move || {
            let _ = sender
                .send(import_minecraft_data(&source, &game_dir).map_err(|err| err.to_string()));
        });
        self.import_rx = Some(receiver);
    }

    fn poll_import(&mut self) {
        let Some(receiver) = &self.import_rx else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok(report)) => {
                let mut note = format!(
                    "Imported from {}: {} world(s), {} resource pack(s), {} shader pack(s), \
                     {} mod(s), {} config item(s){}.",
                    report.source.display(),
                    report.saves,
                    report.resource_packs,
                    report.shader_packs,
                    report.mods,
                    report.config,
                    if report.options { ", options.txt" } else { "" }
                );
                if report.mods > 0 {
                    note.push_str(
                        " Plain Minecraft does not load mods; they need Fabric or Forge.",
                    );
                }
                if report.skipped > 0 {
                    note.push_str(&format!(" {} item(s) already there.", report.skipped));
                }
                if let Some(name) = report.username {
                    note.push_str(&format!(" Player name: {name}."));
                    self.username = name.clone();
                    self.config.username = name;
                    let _ = self.paths.save_config(&self.config);
                }
                self.info = Some(note);
                self.importing = false;
                self.import_rx = None;
                self.refresh_versions();
            }
            Ok(Err(message)) => {
                self.info = Some(format!("Import failed: {message}"));
                self.importing = false;
                self.import_rx = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.info = Some("Import stopped unexpectedly.".to_string());
                self.importing = false;
                self.import_rx = None;
            }
        }
    }

    fn play_tab(&mut self, ui: &mut egui::Ui) {
        ui.label("Start a version from the local cache. No network needed.");
        ui.add_space(8.0);

        egui::Grid::new("profile")
            .num_columns(2)
            .spacing([10.0, 8.0])
            .show(ui, |ui| {
                ui.label("Username");
                ui.add(egui::TextEdit::singleline(&mut self.username).desired_width(f32::INFINITY));
                ui.end_row();

                ui.label("Version");
                ui.horizontal(|ui| {
                    let selected = self
                        .selected_version
                        .clone()
                        .unwrap_or_else(|| "No cached version".to_string());
                    ui.add_enabled_ui(!self.versions.is_empty(), |ui| {
                        egui::ComboBox::from_id_salt("version")
                            .width(180.0)
                            .selected_text(selected)
                            .show_ui(ui, |ui| {
                                for version in &self.versions {
                                    let id = version.id.clone();
                                    let chosen =
                                        self.selected_version.as_deref() == Some(id.as_str());
                                    let clicked = ui
                                        .add_enabled_ui(version.ready, |ui| {
                                            ui.selectable_label(chosen, version_label(version))
                                        })
                                        .inner
                                        .clicked();
                                    if clicked {
                                        self.selected_version = Some(id);
                                    }
                                }
                            });
                    });
                    if ui
                        .button("Refresh")
                        .on_hover_text("Read the cache again after a sync")
                        .clicked()
                    {
                        self.refresh_versions();
                    }
                });
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.group(|ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Auto join").strong());
                ui.label(egui::RichText::new("(optional)").small().weak());
            });
            ui.add_space(4.0);
            egui::Grid::new("auto_join")
                .num_columns(2)
                .spacing([10.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Server");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.server_text)
                            .hint_text("leave empty for normal start")
                            .desired_width(f32::INFINITY),
                    );
                    ui.end_row();

                    ui.label("Port").on_hover_text(
                        "Port for the optional auto-join server above (default 25565). Ignored \
                         when Server is empty.",
                    );
                    ui.add(egui::TextEdit::singleline(&mut self.port_text).desired_width(80.0))
                        .on_hover_text(
                            "Port for the optional auto-join server above (default 25565). \
                             Ignored when Server is empty.",
                        );
                    ui.end_row();
                });
        });

        ui.add_space(6.0);
        let selected = self.selected_version.clone();
        let confirm = selected
            .as_ref()
            .is_some_and(|id| self.remove_confirm.as_deref() == Some(id.as_str()));
        let mut remove_requested = false;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(selected.is_some(), egui::Button::new("Save as default"))
                .on_hover_text("Write this version to config.toml")
                .clicked()
                && let Some(id) = selected.clone()
            {
                self.config.default_version = Some(id.clone());
                match self.paths.save_config(&self.config) {
                    Ok(()) => self.info = Some(format!("{id} is the default version now.")),
                    Err(err) => self.status = Status::Failed(err.to_string()),
                }
            }
            let text = match (&selected, confirm) {
                (Some(id), true) => format!("Remove {id}? Click again"),
                _ => "Remove version".to_string(),
            };
            if ui
                .add_enabled(
                    selected.is_some() && self.game.is_none(),
                    egui::Button::new(text),
                )
                .on_hover_text("Delete this version; shared libraries and assets stay")
                .clicked()
            {
                remove_requested = true;
            }
            let import_hint = find_minecraft_dir()
                .map(|dir| {
                    format!(
                        "Copy name, options, worlds, packs, mods and config from {}",
                        dir.display()
                    )
                })
                .unwrap_or_else(|| "No .minecraft folder found on this computer".to_string());
            if ui
                .add_enabled(
                    !self.importing && self.game.is_none(),
                    egui::Button::new("Import from .minecraft"),
                )
                .on_hover_text(import_hint)
                .clicked()
            {
                self.start_import();
            }
        });
        if remove_requested {
            match (selected.clone(), confirm) {
                (Some(id), false) => {
                    self.remove_confirm = Some(id);
                    self.info = Some("Click the button again to delete this version.".to_string());
                }
                (Some(id), true) => {
                    self.remove_confirm = None;
                    match remove_version(&self.paths, &id) {
                        Ok(report) => {
                            let mut note = format!(
                                "Removed {}: {} file(s), {} freed.",
                                report.version,
                                report.files,
                                human_size(report.freed_bytes)
                            );
                            if let Ok(removed) = remove_unused_java(&self.paths) {
                                for java in removed {
                                    note.push_str(&format!(
                                        " Java {} runtime freed ({}).",
                                        java.major,
                                        human_size(java.freed_bytes)
                                    ));
                                }
                            }
                            self.info = Some(note);
                            if self.config.default_version.as_deref() == Some(id.as_str()) {
                                self.config.default_version = None;
                                let _ = self.paths.save_config(&self.config);
                            }
                        }
                        Err(err) => self.status = Status::Failed(err.to_string()),
                    }
                    self.refresh_versions();
                }
                _ => {}
            }
        }
        if let Some(text) = &self.info {
            ui.label(egui::RichText::new(text).color(egui::Color32::from_rgb(130, 190, 130)));
        }

        self.disk_use(ui);

        if self.versions.is_empty() {
            ui.add_space(6.0);
            ui.label("No cached version yet. Open the Install tab and add one.");
        }

        ui.add_space(12.0);
        let button_text = if self.game.is_some() {
            "Running ..."
        } else {
            "Play Offline"
        };
        let button = egui::Button::new(egui::RichText::new(button_text).size(22.0))
            .min_size(egui::vec2(ui.available_width(), 46.0));
        if ui.add_enabled(self.can_play(), button).clicked() {
            self.play();
        }
        ui.label(
            egui::RichText::new("Starts from the local cache. No account, no internet.")
                .small()
                .weak(),
        );

        ui.add_space(8.0);
        match &self.status {
            Status::Idle => {
                ui.label(format!("Cache: {}", self.paths.data_dir().display()));
            }
            Status::Running => {
                ui.label("Minecraft started. This window stays open until the game ends.");
            }
            Status::Finished {
                code,
                log_path,
                tail,
            } => {
                if *code == 0 {
                    ui.label("Minecraft closed.");
                } else {
                    ui.label(
                        egui::RichText::new(format!("Minecraft closed with exit code {code}."))
                            .color(egui::Color32::from_rgb(220, 80, 80)),
                    );
                    ui.label(
                        egui::RichText::new(format!("Log: {}", log_path.display()))
                            .small()
                            .weak(),
                    );
                    if !tail.is_empty() {
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("launch_error_tail")
                            .max_height(130.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(tail).monospace().small(),
                                    )
                                    .wrap(),
                                );
                            });
                    }
                }
            }
            Status::Failed(message) => {
                ui.label(egui::RichText::new(message).color(egui::Color32::from_rgb(220, 80, 80)));
            }
        }
    }

    /// Space each cached version and Java runtime takes, before a removal.
    fn disk_use(&mut self, ui: &mut egui::Ui) {
        if self.versions.is_empty() && self.java_runtimes.is_empty() {
            return;
        }
        let versions = self.versions.clone();
        let runtimes = self.java_runtimes.clone();
        let needed = self.needed_majors.clone();
        let selected = self.selected_version.clone();

        ui.add_space(8.0);
        ui.label(egui::RichText::new("Disk use").strong());
        let mut total = 0u64;
        egui::ScrollArea::vertical()
            .id_salt("disk_use")
            .max_height(150.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                egui::Grid::new("disk_rows")
                    .num_columns(2)
                    .spacing([12.0, 4.0])
                    .show(ui, |ui| {
                        for version in &versions {
                            total += version.disk_bytes;
                            let name = if selected.as_deref() == Some(version.id.as_str()) {
                                format!("{} (selected)", version.id)
                            } else {
                                version.id.clone()
                            };
                            ui.label(name);
                            ui.label(human_size(version.disk_bytes));
                            ui.end_row();
                        }
                        for runtime in &runtimes {
                            total += runtime.bytes;
                            let name = if needed.contains(&runtime.major) {
                                format!("Java {}", runtime.major)
                            } else {
                                format!("Java {} (unused)", runtime.major)
                            };
                            ui.label(name);
                            ui.label(human_size(runtime.bytes));
                            ui.end_row();
                        }
                    });
            });
        ui.label(format!("Total: {}", human_size(total)));
    }

    /// Delete the installed versions whose check the user removed.
    fn uninstall_selected(&mut self) {
        if self.install_busy || self.uninstall.is_empty() {
            return;
        }
        let mut ids: Vec<String> = self.uninstall.drain().collect();
        ids.sort();
        let mut removed = 0usize;
        let mut freed = 0u64;
        let mut failed: Vec<String> = Vec::new();
        for id in &ids {
            match remove_version(&self.paths, id) {
                Ok(report) => {
                    removed += 1;
                    freed += report.freed_bytes;
                    if self.config.default_version.as_deref() == Some(id.as_str()) {
                        self.config.default_version = None;
                        let _ = self.paths.save_config(&self.config);
                    }
                }
                Err(err) => failed.push(format!("{id}: {err}")),
            }
        }

        let mut note = format!("Removed {removed} version(s), {} freed.", human_size(freed));
        if let Ok(list) = remove_unused_java(&self.paths) {
            for java in list {
                note.push_str(&format!(
                    " Java {} runtime freed ({}).",
                    java.major,
                    human_size(java.freed_bytes)
                ));
            }
        }
        if !failed.is_empty() {
            note.push_str(&format!(" {} failed: {}", failed.len(), failed.join(", ")));
        }
        self.install_status = note;
        self.checked.clear();
        self.refresh_versions();
    }

    fn install_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.remote_loading, egui::Button::new("Refresh list"))
                .on_hover_text("Get the version list from Mojang (needs internet)")
                .clicked()
            {
                self.load_remote();
            }
            if self.remote_loading {
                ui.spinner();
                ui.label("Loading versions from Mojang ...");
            } else if let Some(message) = &self.remote_error {
                ui.label(egui::RichText::new(message).color(egui::Color32::from_rgb(220, 80, 80)));
            } else if !self.remote_versions.is_empty() {
                ui.label(format!("{} versions", self.remote_versions.len()));
            } else {
                ui.label("No version list yet.");
            }
        });
        ui.add_space(4.0);
        ui.checkbox(&mut self.show_snapshots, "Show snapshots and old builds");
        ui.add_space(4.0);

        let remote = self.remote_versions.clone();
        let show_snapshots = self.show_snapshots;
        let installed: HashSet<String> = self
            .versions
            .iter()
            .filter(|version| version.ready)
            .map(|version| version.id.clone())
            .collect();

        egui::ScrollArea::vertical()
            .max_height(250.0)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for version in remote
                    .iter()
                    .filter(|version| show_snapshots || version.kind == "release")
                {
                    let is_installed = installed.contains(&version.id);
                    let is_removing = self.uninstall.contains(&version.id);
                    // Installed versions start checked. Removing that check
                    // marks the version for deletion.
                    let mut checked = if is_installed {
                        !is_removing
                    } else {
                        self.checked.contains(&version.id)
                    };
                    let label = remote_label(version, is_installed, is_removing);
                    if ui.checkbox(&mut checked, label).changed() {
                        if is_installed {
                            if checked {
                                self.uninstall.remove(&version.id);
                            } else {
                                self.uninstall.insert(version.id.clone());
                                self.checked.remove(&version.id);
                            }
                        } else if checked {
                            self.checked.insert(version.id.clone());
                        } else {
                            self.checked.remove(&version.id);
                        }
                    }
                }
            });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let install_count = self.checked.len();
            let remove_count = self.uninstall.len();
            let install_text = match install_count {
                0 => "Install selected".to_string(),
                1 => "Install 1 version".to_string(),
                count => format!("Install {count} versions"),
            };
            if ui
                .add_enabled(
                    install_count > 0 && !self.install_busy,
                    egui::Button::new(install_text).min_size(egui::vec2(150.0, 30.0)),
                )
                .clicked()
            {
                self.start_install();
            }
            let remove_text = match remove_count {
                0 => "Remove selected".to_string(),
                1 => "Remove 1 version".to_string(),
                count => format!("Remove {count} versions"),
            };
            if ui
                .add_enabled(
                    remove_count > 0 && !self.install_busy && self.game.is_none(),
                    egui::Button::new(remove_text).min_size(egui::vec2(150.0, 30.0)),
                )
                .on_hover_text("Delete the unchecked installed versions from the cache")
                .clicked()
            {
                self.uninstall_selected();
            }
            if ui
                .add_enabled(
                    (install_count > 0 || remove_count > 0) && !self.install_busy,
                    egui::Button::new("Clear"),
                )
                .clicked()
            {
                self.checked.clear();
                self.uninstall.clear();
            }
        });

        ui.add_space(6.0);
        if self.install_busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(&self.install_status);
            });
        } else if !self.install_status.is_empty() {
            ui.label(&self.install_status);
        }
    }

    fn load_paper_versions(&mut self) {
        if self.paper_loading {
            return;
        }
        self.paper_loading = true;
        self.paper_error = None;
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let _ = sender.send(fetch_paper_versions().map_err(|err| err.to_string()));
        });
        self.paper_rx = Some(receiver);
    }

    fn poll_paper_versions(&mut self) {
        let Some(receiver) = self.paper_rx.take() else {
            return;
        };
        let mut keep = true;
        match receiver.try_recv() {
            Ok(Ok(versions)) => {
                self.paper_versions = versions;
                self.paper_loading = false;
                keep = false;
            }
            Ok(Err(message)) => {
                self.paper_error = Some(message);
                self.paper_loading = false;
                keep = false;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.paper_error = Some("Paper version fetch stopped.".to_string());
                self.paper_loading = false;
                keep = false;
            }
        }
        if keep {
            self.paper_rx = Some(receiver);
        }
    }

    fn parse_srv_port_ram(&self) -> Result<(u16, u32), String> {
        let port = self
            .srv_port_text
            .trim()
            .parse::<u16>()
            .map_err(|_| "Server port must be a number (1–65535).".to_string())?;
        if port == 0 {
            return Err("Server port must be between 1 and 65535.".to_string());
        }
        let ram_mb = self
            .srv_ram_text
            .trim()
            .parse::<u32>()
            .map_err(|_| "Server RAM must be a number in MiB.".to_string())?;
        Ok((port, ram_mb.max(512)))
    }

    fn start_server_setup(&mut self) {
        if self.srv_setup_busy || self.running_server.is_some() {
            return;
        }
        let version = self.srv_version_text.trim().to_string();
        if version.is_empty() {
            self.srv_error = Some("Enter or pick a Minecraft version first.".to_string());
            return;
        }
        let (port, ram_mb) = match self.parse_srv_port_ram() {
            Ok(values) => values,
            Err(message) => {
                self.srv_error = Some(message);
                return;
            }
        };
        let request = ServerSetupRequest {
            name: DEFAULT_SERVER_NAME.to_string(),
            kind: self.srv_kind,
            version,
            port,
            ram_mb,
            offline_mode: self.srv_offline_mode,
            motd: self.srv_motd_text.clone(),
            accept_eula: self.srv_eula_accepted,
            configured_java: self.config.java_path.clone(),
        };
        let paths = self.paths.clone();
        let (sender, receiver) = channel();
        self.srv_setup_busy = true;
        self.srv_error = None;
        self.srv_status = "Starting server setup ...".to_string();
        std::thread::spawn(move || {
            let progress = |msg: &str| {
                let _ = sender.send(ServerSetupEvent::Progress(msg.to_string()));
            };
            let result = setup_server(&paths, &request, &progress).map_err(|err| err.to_string());
            let _ = sender.send(ServerSetupEvent::Done(result));
        });
        self.srv_setup_rx = Some(receiver);
    }

    fn poll_server_setup(&mut self) {
        let Some(receiver) = self.srv_setup_rx.take() else {
            return;
        };
        let mut keep = true;
        loop {
            match receiver.try_recv() {
                Ok(ServerSetupEvent::Progress(message)) => {
                    self.srv_status = message;
                }
                Ok(ServerSetupEvent::Done(Ok(report))) => {
                    let word = if report.downloaded {
                        "Ready"
                    } else {
                        "Already cached"
                    };
                    let mut status = match report.config.build {
                        Some(build) => format!(
                            "{word}: {} {} (build {build}).",
                            report.config.kind, report.config.version
                        ),
                        None => format!(
                            "{word}: {} {}.",
                            report.config.kind, report.config.version
                        ),
                    };
                    if let Some(warning) = report.java_warning {
                        status.push_str(&format!(" {warning}"));
                    }
                    self.srv_config = Some(report.config);
                    self.srv_status = status;
                    self.srv_error = None;
                    self.srv_setup_busy = false;
                    self.refresh_versions();
                    keep = false;
                    break;
                }
                Ok(ServerSetupEvent::Done(Err(message))) => {
                    self.srv_error = Some(message);
                    self.srv_status.clear();
                    self.srv_setup_busy = false;
                    keep = false;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.srv_error = Some("Server setup stopped unexpectedly.".to_string());
                    self.srv_setup_busy = false;
                    keep = false;
                    break;
                }
            }
        }
        if keep {
            self.srv_setup_rx = Some(receiver);
        }
    }

    fn save_server_settings(&mut self) -> Result<(), String> {
        let Some(mut cfg) = self.srv_config.clone() else {
            return Err("Set up the server first before saving settings.".to_string());
        };
        let (port, ram_mb) = self.parse_srv_port_ram()?;
        cfg.port = port;
        cfg.ram_mb = ram_mb;
        cfg.offline_mode = self.srv_offline_mode;
        cfg.motd = if self.srv_motd_text.trim().is_empty() {
            DEFAULT_SERVER_MOTD.to_string()
        } else {
            self.srv_motd_text.trim().to_string()
        };
        cfg.eula_accepted = self.srv_eula_accepted;
        let dir = self.paths.server_dir(&cfg.name);
        write_eula(&dir, cfg.eula_accepted).map_err(|err| err.to_string())?;
        sync_server_properties(&dir, cfg.port, cfg.offline_mode, &cfg.motd)
            .map_err(|err| err.to_string())?;
        save_server_config(&self.paths, &cfg).map_err(|err| err.to_string())?;
        self.srv_config = Some(cfg);
        self.srv_error = None;
        Ok(())
    }

    fn start_local_server(&mut self) {
        if self.running_server.is_some() || self.srv_setup_busy {
            return;
        }
        if let Err(err) = self.save_server_settings() {
            self.srv_error = Some(err);
            return;
        }
        let plan = match build_server_plan(
            &self.paths,
            DEFAULT_SERVER_NAME,
            &self.config.java_path,
            None,
            None,
        ) {
            Ok(plan) => plan,
            Err(err) => {
                self.srv_error = Some(err.to_string());
                return;
            }
        };
        match RunningServer::spawn(&plan) {
            Ok(running) => {
                self.srv_last_logs.clear();
                self.srv_error = None;
                self.srv_status = format!(
                    "Running {} {} on port {}.",
                    running.kind(),
                    running.version(),
                    running.port()
                );
                self.running_server = Some(running);
            }
            Err(err) => {
                self.srv_error = Some(err.to_string());
            }
        }
    }

    fn poll_running_server(&mut self) {
        let Some(server) = self.running_server.as_mut() else {
            return;
        };
        self.srv_last_logs = server.log_lines();
        if let Some(code) = server.poll_exit() {
            let log_path = server.log_path().to_path_buf();
            self.running_server = None;
            if code == 0 {
                self.srv_status = "Server stopped cleanly.".to_string();
            } else {
                self.srv_error = Some(format!(
                    "Server exited with code {code}. See {}",
                    log_path.display()
                ));
            }
        }
    }

    fn server_tab(&mut self, ui: &mut egui::Ui) {
        let is_running = self.running_server.is_some();
        let can_edit = !self.srv_setup_busy && !is_running;
        let server_ready = self
            .srv_config
            .as_ref()
            .is_some_and(|cfg| cfg.is_ready(&self.paths));

        egui::ScrollArea::vertical()
            .id_salt("server_tab_scroll")
            .show(ui, |ui| {
                ui.label("Set up and run a local Minecraft server on this computer.");
                ui.add_space(6.0);

                ui.group(|ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(egui::RichText::new("Local server setup").strong());
                    ui.add_space(4.0);

                    ui.add_enabled_ui(can_edit, |ui| {
                        egui::Grid::new("server_setup_grid")
                            .num_columns(2)
                            .spacing([10.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Software");
                                ui.horizontal(|ui| {
                                    ui.radio_value(
                                        &mut self.srv_kind,
                                        ServerKind::Paper,
                                        "Paper (plugins)",
                                    );
                                    ui.radio_value(
                                        &mut self.srv_kind,
                                        ServerKind::Vanilla,
                                        "Vanilla",
                                    );
                                });
                                ui.end_row();

                                ui.label("Version");
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.srv_version_text)
                                            .hint_text("e.g. 1.21.4")
                                            .desired_width(110.0),
                                    );
                                    let choices: Vec<String> = match self.srv_kind {
                                        ServerKind::Paper => self.paper_versions.clone(),
                                        ServerKind::Vanilla => {
                                            let mut list: Vec<String> = self
                                                .versions
                                                .iter()
                                                .map(|v| v.id.clone())
                                                .collect();
                                            for remote in &self.remote_versions {
                                                if remote.kind == "release"
                                                    && !list.contains(&remote.id)
                                                {
                                                    list.push(remote.id.clone());
                                                }
                                            }
                                            list
                                        }
                                    };
                                    egui::ComboBox::from_id_salt("srv_version_pick")
                                        .selected_text("Pick")
                                        .width(90.0)
                                        .show_ui(ui, |ui| {
                                            for ver in choices.iter().take(60) {
                                                if ui
                                                    .selectable_label(
                                                        self.srv_version_text == *ver,
                                                        ver,
                                                    )
                                                    .clicked()
                                                {
                                                    self.srv_version_text = ver.clone();
                                                }
                                            }
                                        });
                                    if self.srv_kind == ServerKind::Paper {
                                        if ui
                                            .add_enabled(
                                                !self.paper_loading,
                                                egui::Button::new("Refresh"),
                                            )
                                            .on_hover_text("Fetch version list from PaperMC")
                                            .clicked()
                                        {
                                            self.load_paper_versions();
                                        }
                                        if self.paper_loading {
                                            ui.spinner();
                                        }
                                    }
                                });
                                ui.end_row();

                                ui.label("Port");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.srv_port_text)
                                        .desired_width(80.0),
                                );
                                ui.end_row();

                                ui.label("RAM (MiB)");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.srv_ram_text)
                                        .desired_width(80.0),
                                );
                                ui.end_row();

                                ui.label("MOTD");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.srv_motd_text)
                                        .desired_width(f32::INFINITY),
                                );
                                ui.end_row();
                            });

                        if self.srv_kind == ServerKind::Paper
                            && let Some(err) = &self.paper_error
                        {
                            ui.label(
                                egui::RichText::new(format!("Could not fetch Paper list: {err}"))
                                    .small()
                                    .color(egui::Color32::from_rgb(220, 140, 80)),
                            );
                        }

                        ui.add_space(4.0);
                        ui.checkbox(
                            &mut self.srv_offline_mode,
                            "Offline mode (allow LaunchBear clients without a Mojang account)",
                        );
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(
                                &mut self.srv_eula_accepted,
                                "I agree to the Minecraft EULA",
                            );
                            ui.hyperlink_to("Read EULA", "https://aka.ms/MinecraftEULA");
                        });

                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if ui.button("Setup / Download server").clicked() {
                                self.start_server_setup();
                            }
                            if ui
                                .add_enabled(server_ready, egui::Button::new("Save settings"))
                                .on_hover_text("Update server.toml, eula.txt, and server.properties")
                                .clicked()
                            {
                                match self.save_server_settings() {
                                    Ok(()) => {
                                        self.srv_status = "Server settings saved.".to_string();
                                    }
                                    Err(err) => {
                                        self.srv_error = Some(err);
                                    }
                                }
                            }
                        });
                    });

                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(
                            "Paper supports plugins in servers/local/plugins/. Paper's first \
                             startup may download Mojang's base jar once; afterwards it runs offline.",
                        )
                        .small()
                        .weak(),
                    );
                });

                ui.add_space(6.0);
                ui.group(|ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(egui::RichText::new("Controls").strong());
                    ui.add_space(2.0);

                    if let Some(running) = &self.running_server {
                        let state = if running.is_stopping() {
                            "Stopping"
                        } else {
                            "Running"
                        };
                        ui.label(format!(
                            "{state}: {} {} on 127.0.0.1:{}",
                            running.kind(),
                            running.version(),
                            running.port()
                        ));
                    } else if let Some(cfg) = &self.srv_config {
                        let readiness = if cfg.is_ready(&self.paths) {
                            "Ready"
                        } else {
                            "Jar missing"
                        };
                        match cfg.build {
                            Some(build) => ui.label(format!(
                                "{readiness}: {} {} (build {build}) on port {}",
                                cfg.kind, cfg.version, cfg.port
                            )),
                            None => ui.label(format!(
                                "{readiness}: {} {} on port {}",
                                cfg.kind, cfg.version, cfg.port
                            )),
                        };
                    } else {
                        ui.label("Not set up yet. Pick a version above and click Setup / Download server.");
                    }

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if let Some(running) = self.running_server.as_mut() {
                            if ui
                                .add_enabled(
                                    !running.is_stopping(),
                                    egui::Button::new("Stop Server"),
                                )
                                .clicked()
                            {
                                if let Err(err) = running.request_stop() {
                                    self.srv_error = Some(err.to_string());
                                } else {
                                    self.srv_status = "Stopping server ...".to_string();
                                }
                            }
                            if running.is_stopping()
                                && ui.button("Force Kill").clicked()
                                && let Err(err) = running.kill()
                            {
                                self.srv_error = Some(err.to_string());
                            }
                        } else if ui
                            .add_enabled(
                                server_ready && !self.srv_setup_busy,
                                egui::Button::new("Start Server"),
                            )
                            .clicked()
                        {
                            self.start_local_server();
                        }

                        if ui
                            .button("Auto-join in Play tab")
                            .on_hover_text("Fill 127.0.0.1 and this port into the Play tab Auto join box")
                            .clicked()
                        {
                            let port = self
                                .running_server
                                .as_ref()
                                .map(RunningServer::port)
                                .or_else(|| self.srv_config.as_ref().map(|c| c.port))
                                .or_else(|| self.srv_port_text.trim().parse::<u16>().ok())
                                .unwrap_or(25565);
                            self.server_text = "127.0.0.1".to_string();
                            self.port_text = port.to_string();
                            self.info = Some(format!(
                                "Auto join set to 127.0.0.1:{port}."
                            ));
                            self.tab = Tab::Play;
                        }
                    });
                });

                if self.srv_setup_busy {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(&self.srv_status);
                    });
                } else if !self.srv_status.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(&self.srv_status)
                            .color(egui::Color32::from_rgb(130, 190, 130)),
                    );
                }
                if let Some(err) = &self.srv_error {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(err).color(egui::Color32::from_rgb(220, 80, 80)),
                    );
                }

                if is_running || !self.srv_last_logs.is_empty() {
                    ui.add_space(6.0);
                    ui.group(|ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(egui::RichText::new("Server console").strong());
                        egui::ScrollArea::vertical()
                            .id_salt("srv_console_scroll")
                            .max_height(160.0)
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                for line in &self.srv_last_logs {
                                    ui.label(egui::RichText::new(line).monospace().small());
                                }
                            });
                        if let Some(running) = self.running_server.as_mut() {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.srv_cmd_text)
                                        .hint_text("Server command (e.g. op Bear, list)")
                                        .desired_width(ui.available_width() - 60.0),
                                );
                                let enter =
                                    resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                if (ui.button("Send").clicked() || enter)
                                    && !self.srv_cmd_text.trim().is_empty()
                                {
                                    let cmd = self.srv_cmd_text.trim().to_string();
                                    match running.send_command(&cmd) {
                                        Ok(()) => {
                                            self.srv_cmd_text.clear();
                                            self.srv_error = None;
                                        }
                                        Err(err) => {
                                            self.srv_error = Some(err.to_string());
                                        }
                                    }
                                    if enter {
                                        resp.request_focus();
                                    }
                                }
                            });
                        }
                    });
                }
            });
    }

    fn settings_tab(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("Launcher settings").strong());
        ui.add_space(4.0);

        let mut check = self.config.check_updates;
        if ui
            .checkbox(
                &mut check,
                "Look for a new launcher version when the window opens",
            )
            .on_hover_text(
                "Reads the newest release on GitHub. Needs internet. Nothing about you or your \
                 versions is sent.",
            )
            .changed()
        {
            self.config.check_updates = check;
            let _ = self.paths.save_config(&self.config);
        }
        ui.label(
            egui::RichText::new(format!("This is LaunchBear {}.", current_version()))
                .small()
                .weak(),
        );

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.update_busy, egui::Button::new("Check now"))
                .on_hover_text("Ask GitHub for the newest release now")
                .clicked()
            {
                self.start_update_check();
            }
            if self.update_busy {
                ui.spinner();
                ui.label("Asking GitHub ...");
            }
        });

        ui.add_space(4.0);
        match self.update_result.clone() {
            Some(Ok(Some(news))) => {
                self.update_actions_ui(ui, &news);
            }
            Some(Ok(None)) => {
                ui.label(format!("{} is the newest version.", current_version()));
            }
            Some(Err(message)) => {
                ui.label(
                    egui::RichText::new(format!("The check failed: {message}"))
                        .color(egui::Color32::from_rgb(220, 80, 80)),
                );
                ui.label(
                    egui::RichText::new(
                        "Stay offline and keep using this build; the game still starts.",
                    )
                    .small()
                    .weak(),
                );
            }
            None => {}
        }

        ui.add_space(12.0);
        ui.separator();
        ui.add_space(8.0);

        ui.label(egui::RichText::new("Game settings").strong());
        ui.add_space(4.0);

        let mut disable_tutorial = self.config.disable_tutorial;
        if ui
            .checkbox(&mut disable_tutorial, "Disable tutorial mode")
            .on_hover_text(
                "Sets tutorialStep:none in game/options.txt before starting Minecraft so the \
                 in-game tutorial popups stay off.",
            )
            .changed()
        {
            self.config.disable_tutorial = disable_tutorial;
            let _ = self.paths.save_config(&self.config);
        }
        ui.label(
            egui::RichText::new("Writes tutorialStep:none to game/options.txt when the game starts.")
                .small()
                .weak(),
        );
    }
}

fn human_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else {
        format!("{:.0} KiB", value / KIB)
    }
}

impl eframe::App for GuiApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_game();
        self.poll_remote();
        self.poll_install();
        self.poll_import();
        self.poll_update_check();
        self.poll_update_install(ctx);
        self.poll_paper_versions();
        self.poll_server_setup();
        self.poll_running_server();

        if self.game.is_some()
            || self.running_server.is_some()
            || self.srv_setup_busy
            || self.paper_loading
            || self.update_install_busy
        {
            ctx.request_repaint_after(Duration::from_millis(250));
            if self.game.is_some() {
                // Minecraft runs for a long time; poll its exit code slowly.
                return;
            }
        }
        if self.remote_loading || self.install_busy || self.update_busy {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        // Pick up new files after a sync, here or in another terminal.
        if self.last_refresh.elapsed() >= Duration::from_secs(5) {
            self.refresh_versions();
        }
        ctx.request_repaint_after(Duration::from_secs(5));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add(egui::Image::new(egui::load::SizedTexture::new(
                    self.logo.id(),
                    egui::vec2(76.0, 76.0),
                )));
                ui.vertical(|ui| {
                    ui.add_space(10.0);
                    ui.heading("LaunchBear");
                    ui.label("Minecraft: Java Edition, offline");
                });
            });
            ui.add_space(6.0);

            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Play, "Play");
                if ui
                    .selectable_value(&mut self.tab, Tab::Server, "Server")
                    .clicked()
                    && self.paper_versions.is_empty()
                    && !self.paper_loading
                    && self.paper_error.is_none()
                {
                    self.load_paper_versions();
                }
                ui.selectable_value(&mut self.tab, Tab::Install, "Install versions");
                ui.selectable_value(&mut self.tab, Tab::Settings, "Settings");
            });
            ui.separator();
            ui.add_space(6.0);

            if let Some(news) = self.update_news.clone() {
                self.update_actions_ui(ui, &news);
                ui.add_space(4.0);
            }

            match self.tab {
                Tab::Play => self.play_tab(ui),
                Tab::Server => self.server_tab(ui),
                Tab::Install => self.install_tab(ui),
                Tab::Settings => self.settings_tab(ui),
            }
        });
    }
}

fn parse_data_dir() -> Option<PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--data-dir" {
            return args.next().map(PathBuf::from);
        }
        if let Some(value) = arg.strip_prefix("--data-dir=") {
            return Some(PathBuf::from(value));
        }
    }
    None
}

fn append_crash_log(paths: &LauncherPaths, message: &str) {
    let dir = paths.data_dir();
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let log_path = dir.join("crash.log");
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(file, "{message}");
    }
}

fn selected_renderers() -> Vec<eframe::Renderer> {
    match std::env::var("LAUNCHBEAR_RENDERER")
        .ok()
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("glow") | Some("gl") | Some("opengl") => vec![eframe::Renderer::Glow],
        Some("wgpu") | Some("vulkan") => vec![eframe::Renderer::Wgpu],
        _ => vec![eframe::Renderer::Wgpu, eframe::Renderer::Glow],
    }
}

fn main() -> eframe::Result<()> {
    let paths = match LauncherPaths::discover(parse_data_dir()) {
        Ok(paths) => paths,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    };

    let panic_paths = paths.clone();
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        append_crash_log(&panic_paths, &format!("panic: {info}"));
        prev_hook(info);
    }));

    let (width, height, rgba) = logo_rgba();
    let renderers = selected_renderers();
    let mut errors: Vec<String> = Vec::new();
    let mut last_err: Option<eframe::Error> = None;

    for (index, renderer) in renderers.iter().copied().enumerate() {
        let attempt_paths = paths.clone();
        let attempt_rgba = rgba.clone();
        let options = eframe::NativeOptions {
            renderer,
            run_and_return: true,
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([480.0, 620.0])
                .with_min_inner_size([460.0, 560.0])
                .with_icon(egui::IconData {
                    rgba: rgba.clone(),
                    width,
                    height,
                }),
            ..Default::default()
        };

        match eframe::run_native(
            "LaunchBear",
            options,
            Box::new(move |cc| {
                Ok(Box::new(GuiApp::new(
                    attempt_paths,
                    (width, height, &attempt_rgba),
                    &cc.egui_ctx,
                )))
            }),
        ) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let msg = format!("{renderer:?} renderer failed: {err}");
                eprintln!("warning: {msg}");
                errors.push(msg);
                last_err = Some(err);
                if index + 1 < renderers.len() {
                    eprintln!("Retrying with {:?} renderer ...", renderers[index + 1]);
                }
            }
        }
    }

    let summary = format!("Failed to start LaunchBear:\n{}", errors.join("\n"));
    append_crash_log(&paths, &summary);
    eprintln!("error: {summary}");
    Err(last_err.expect("at least one renderer must be tried"))
}
