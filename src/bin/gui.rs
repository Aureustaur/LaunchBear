//! Small desktop window for offline play.
//!
//! The window lists only versions that are already in the local cache, so it
//! makes no network request. It starts the same `LaunchPlan` as the CLI.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui;
use mc_offline_launcher::config::{LauncherConfig, LauncherPaths};
use mc_offline_launcher::{CachedVersion, LaunchRequest, build_launch_plan, list_cached};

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
    Finished(i32),
    Failed(String),
}

struct GuiApp {
    logo: egui::TextureHandle,
    paths: LauncherPaths,
    config: LauncherConfig,
    username: String,
    server_text: String,
    port_text: String,
    versions: Vec<CachedVersion>,
    selected_version: Option<String>,
    status: Status,
    game: Option<Receiver<Result<i32, String>>>,
    last_refresh: Instant,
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

impl GuiApp {
    fn new(paths: LauncherPaths, ctx: &egui::Context) -> Self {
        let (width, height, rgba) = logo_rgba();
        let logo = ctx.load_texture(
            "launchbear",
            egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba),
            egui::TextureOptions::LINEAR,
        );
        let config = paths.load_config().unwrap_or_default();
        let username = config.username.clone();
        let server_text = config.server_ip.clone().unwrap_or_default();
        let port_text = config.server_port.to_string();
        let mut app = Self {
            logo,
            paths,
            config,
            username,
            server_text,
            port_text,
            versions: Vec::new(),
            selected_version: None,
            status: Status::Idle,
            game: None,
            last_refresh: Instant::now(),
        };
        app.refresh_versions();
        app
    }

    /// Read the cache again. Local files only.
    fn refresh_versions(&mut self) {
        self.versions = list_cached(&self.paths).unwrap_or_default();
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
            self.status = Status::Failed("No cached version. Run sync first.".to_string());
            return;
        };
        let username = self.username.trim().to_string();
        if username.is_empty() {
            self.status = Status::Failed("Enter a username.".to_string());
            return;
        }

        let port = self
            .port_text
            .trim()
            .parse::<u16>()
            .unwrap_or(self.config.server_port);
        let server_ip = self.server_text.trim().to_string();
        let server = if server_ip.is_empty() {
            None
        } else {
            Some((server_ip.clone(), port))
        };

        let request = LaunchRequest {
            version: version.clone(),
            username: username.clone(),
            java: self.config.java_path.clone(),
            ram_mb: self.config.ram_mb,
            server,
            game_dir: self.paths.data_dir().join("game"),
        };

        match build_launch_plan(&self.paths, &request) {
            Ok(plan) => {
                self.config.username = username;
                self.config.server_ip = if server_ip.is_empty() {
                    None
                } else {
                    Some(server_ip)
                };
                self.config.server_port = port;
                self.config.default_version = Some(version);
                let _ = self.paths.save_config(&self.config);

                let (sender, receiver) = channel();
                std::thread::spawn(move || {
                    let _ = sender.send(plan.run().map_err(|err| err.to_string()));
                });
                self.game = Some(receiver);
                self.status = Status::Running;
            }
            Err(err) => self.status = Status::Failed(err.to_string()),
        }
    }

    fn poll_game(&mut self) {
        let Some(receiver) = &self.game else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok(code)) => {
                self.status = Status::Finished(code);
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
}

impl eframe::App for GuiApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_game();
        if self.game.is_some() {
            // Minecraft runs for a long time; poll its exit code slowly.
            ctx.request_repaint_after(Duration::from_millis(250));
        } else {
            // Pick up a new version after a sync in another terminal.
            if self.last_refresh.elapsed() >= Duration::from_secs(5) {
                self.refresh_versions();
            }
            ctx.request_repaint_after(Duration::from_secs(5));
        }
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
            ui.label("Start a version from the local cache. No network needed.");
            ui.add_space(10.0);

            egui::Grid::new("profile")
                .num_columns(2)
                .spacing([10.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Username");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.username).desired_width(f32::INFINITY),
                    );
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

                    ui.label("Server IP");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.server_text)
                            .hint_text("empty = no auto-connect")
                            .desired_width(f32::INFINITY),
                    );
                    ui.end_row();

                    ui.label("Port");
                    ui.add(egui::TextEdit::singleline(&mut self.port_text).desired_width(80.0));
                    ui.end_row();
                });

            if self.versions.is_empty() {
                ui.add_space(6.0);
                ui.label(
                    "No cached version yet. Run `mc-offline sync --version <VERSION>` in a \
                     terminal; this list fills in on its own.",
                );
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

            ui.add_space(8.0);
            match &self.status {
                Status::Idle => {
                    ui.label(format!("Cache: {}", self.paths.data_dir().display()));
                }
                Status::Running => {
                    ui.label("Minecraft started. The window stays open until the game ends.");
                }
                Status::Finished(code) => {
                    if *code == 0 {
                        ui.label("Minecraft closed.");
                    } else {
                        ui.label(format!("Minecraft closed with exit code {code}."));
                    }
                }
                Status::Failed(message) => {
                    ui.label(
                        egui::RichText::new(message).color(egui::Color32::from_rgb(220, 80, 80)),
                    );
                }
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

fn main() -> eframe::Result<()> {
    let paths = match LauncherPaths::discover(parse_data_dir()) {
        Ok(paths) => paths,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    };

    let (width, height, rgba) = logo_rgba();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([460.0, 420.0])
            .with_min_inner_size([420.0, 380.0])
            .with_icon(egui::IconData {
                rgba,
                width,
                height,
            }),
        ..Default::default()
    };

    eframe::run_native(
        "LaunchBear",
        options,
        Box::new(move |cc| Ok(Box::new(GuiApp::new(paths, &cc.egui_ctx)))),
    )
}
