//! Status window: is the service running, is the camera connected, does
//! live view and the shutter work — plus every camera setting.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, TextureHandle, TextureOptions};

use crate::config::{Config, Connection};
use crate::service::{Cmd, Shared, State};
use obscura::SaveTo;

const ORANGE: Color32 = Color32::from_rgb(0xff, 0x7a, 0x3d);
const GREEN: Color32 = Color32::from_rgb(0x35, 0xc4, 0x6b);
const AMBER: Color32 = Color32::from_rgb(0xf1, 0xb4, 0x34);
const RED: Color32 = Color32::from_rgb(0xef, 0x53, 0x50);

pub fn run(shared: Arc<Shared>, cfg: Config, cfg_path: PathBuf) -> eframe::Result {
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Obscura — camera service")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([820.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "obscura",
        opts,
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(App::new(shared, cfg, cfg_path)))
        }),
    )
}

/// file name, width, height, KB, ms
type ShotInfo = (String, u32, u32, usize, u64);

#[derive(Default)]
struct Shot {
    busy: bool,
    result: Option<Result<ShotInfo, String>>,
    thumb: Option<egui::ColorImage>,
}

struct App {
    shared: Arc<Shared>,
    cfg: Config,
    cfg_path: PathBuf,
    draft: Config,
    show_lv: bool,
    lv_tex: Option<TextureHandle>,
    lv_seq: u64,
    lv_size: [usize; 2],
    shot: Arc<Mutex<Shot>>,
    shot_tex: Option<TextureHandle>,
    set_msg: Arc<Mutex<Option<(bool, String)>>>,
    api_ok: Arc<Mutex<Option<bool>>>,
    last_api_check: Instant,
    show_all_settings: bool,
    last_name: String,
}

impl App {
    fn new(shared: Arc<Shared>, cfg: Config, cfg_path: PathBuf) -> App {
        App {
            shared,
            draft: cfg.clone(),
            cfg,
            cfg_path,
            show_lv: true,
            lv_tex: None,
            lv_seq: 0,
            lv_size: [0, 0],
            shot: Default::default(),
            shot_tex: None,
            set_msg: Default::default(),
            api_ok: Default::default(),
            last_api_check: Instant::now() - Duration::from_secs(60),
            show_all_settings: false,
            last_name: String::new(),
        }
    }

    fn check_api(&mut self) {
        if self.last_api_check.elapsed() < Duration::from_secs(3) {
            return;
        }
        self.last_api_check = Instant::now();
        let ok = self.api_ok.clone();
        let host = if self.cfg.bind == "0.0.0.0" {
            "127.0.0.1".to_string()
        } else {
            self.cfg.bind.clone()
        };
        let port = self.cfg.port;
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let res = (|| -> std::io::Result<bool> {
                let addr = format!("{host}:{port}")
                    .parse()
                    .map_err(|_| std::io::ErrorKind::InvalidInput)?;
                let mut s = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(1))?;
                s.set_read_timeout(Some(Duration::from_secs(2)))?;
                s.write_all(b"GET /api/status HTTP/1.0\r\nHost: x\r\n\r\n")?;
                let mut b = [0u8; 16];
                let n = s.read(&mut b)?;
                Ok(b[..n].starts_with(b"HTTP/1.") && b[..n].windows(3).any(|w| w == b"200"))
            })();
            *ok.lock().unwrap() = Some(res.unwrap_or(false));
        });
    }

    fn update_live_view(&mut self, ctx: &egui::Context) {
        if !self.show_lv {
            return;
        }
        self.shared.want_live_view();
        if let Some((seq, jpeg)) = self.shared.latest_frame() {
            if seq != self.lv_seq {
                self.lv_seq = seq;
                if let Ok(img) =
                    image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
                {
                    let rgb = img.to_rgb8();
                    let size = [rgb.width() as usize, rgb.height() as usize];
                    let ci = egui::ColorImage::from_rgb(size, rgb.as_raw());
                    self.lv_size = size;
                    match &mut self.lv_tex {
                        Some(t) => t.set(ci, TextureOptions::LINEAR),
                        None => {
                            self.lv_tex =
                                Some(ctx.load_texture("liveview", ci, TextureOptions::LINEAR))
                        }
                    }
                }
            }
        }
        ctx.request_repaint_after(Duration::from_millis(30));
    }

    /// Show a thumbnail of the newest photo, whoever triggered it (an app, the API or this window).
    fn watch_last_photo(&mut self) {
        let Some(c) = self.shared.last_photo.lock().unwrap().clone() else {
            return;
        };
        if c.file_name == self.last_name {
            return;
        }
        self.last_name = c.file_name.clone();
        let shot = self.shot.clone();
        std::thread::spawn(move || {
            if let Ok(img) = image::load_from_memory(&c.bytes) {
                let t = img.thumbnail(640, 640).to_rgb8();
                let ci = egui::ColorImage::from_rgb(
                    [t.width() as usize, t.height() as usize],
                    t.as_raw(),
                );
                let mut s = shot.lock().unwrap();
                s.thumb = Some(ci);
                s.result = Some(Ok((
                    c.file_name,
                    c.width,
                    c.height,
                    c.bytes.len(),
                    c.took_ms,
                )));
            }
        });
    }

    fn take_photo(&self) {
        let shot = self.shot.clone();
        let shared = self.shared.clone();
        {
            let mut s = shot.lock().unwrap();
            if s.busy {
                return;
            }
            s.busy = true;
        }
        std::thread::spawn(move || {
            let r = shared.capture_blocking(Duration::from_secs(60));
            let mut s = shot.lock().unwrap();
            s.busy = false;
            if let Err(e) = r {
                s.result = Some(Err(e.message));
            }
        });
    }

    fn set_setting(&self, key: String, value: String) {
        let shared = self.shared.clone();
        let msg = self.set_msg.clone();
        std::thread::spawn(move || {
            let r = shared.set_blocking(&key, &value);
            *msg.lock().unwrap() = Some(match r {
                Ok(s) => (true, format!("{} set to {}", s.name, s.value)),
                Err(e) => (false, e),
            });
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.check_api();
        self.update_live_view(&ctx);
        self.watch_last_photo();
        if let Some(t) = self.shot.lock().unwrap().thumb.take() {
            self.shot_tex = Some(ctx.load_texture("lastshot", t, TextureOptions::LINEAR));
        }
        let st = self.shared.status();
        ctx.request_repaint_after(Duration::from_millis(500));

        // ---------- header ----------
        egui::Panel::top("header").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let (color, label) = match st.state {
                    State::Ready => (GREEN, "READY"),
                    State::Capturing => (AMBER, "SHOOTING"),
                    State::Connecting => (AMBER, "CONNECTING"),
                    State::Searching => (RED, "NO CAMERA"),
                };
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                ui.painter().circle_filled(rect.center(), 6.5, color);
                ui.label(RichText::new(label).strong().color(color));
                ui.separator();
                let headline = if st.state == State::Ready {
                    format!("{} — {}", st.model, st.link)
                } else {
                    st.message.clone()
                };
                ui.label(RichText::new(headline).size(15.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Reconnect").clicked() {
                        self.shared.send(Cmd::Reconnect);
                    }
                    let api = *self.api_ok.lock().unwrap();
                    let (c, t) = match api {
                        Some(true) => (GREEN, format!("API running on {}", st.api)),
                        Some(false) => (RED, format!("API NOT reachable on {}", st.api)),
                        None => (AMBER, "checking API…".into()),
                    };
                    ui.label(RichText::new(t).color(c));
                });
            });
            ui.add_space(6.0);
        });

        // ---------- log ----------
        egui::Panel::bottom("log")
            .resizable(true)
            .default_size(140.0)
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.label(RichText::new("Log").strong());
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (lvl, line) in crate::logger::lines() {
                            let c = match lvl {
                                log::Level::Error => RED,
                                log::Level::Warn => AMBER,
                                _ => ui.visuals().text_color(),
                            };
                            ui.label(RichText::new(line).monospace().size(11.5).color(c));
                        }
                    });
            });

        // ---------- right: info, settings, connection ----------
        egui::Panel::right("side")
            .resizable(true)
            .default_size(380.0)
            .min_size(320.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(6.0);
                        ui.heading("Camera");
                        egui::Grid::new("info")
                            .num_columns(2)
                            .spacing([16.0, 4.0])
                            .show(ui, |ui| {
                                let mut row = |k: &str, v: String| {
                                    if !v.is_empty() {
                                        ui.label(RichText::new(k).weak());
                                        ui.label(v);
                                        ui.end_row();
                                    }
                                };
                                row("Model", st.model.clone());
                                row("Connection", st.link.clone());
                                row("Battery", st.battery.clone());
                                row(
                                    "Shots left",
                                    st.shots_left.map(|n| n.to_string()).unwrap_or_default(),
                                );
                                row("Image quality", st.quality.clone());
                                row(
                                    "Live view",
                                    if st.live_view {
                                        format!("{:.1} fps", st.live_view_fps)
                                    } else {
                                        "off".into()
                                    },
                                );
                                row(
                                    "Photos taken",
                                    format!(
                                        "{}{}",
                                        st.captures,
                                        if st.failed_captures > 0 {
                                            format!(" ({} failed)", st.failed_captures)
                                        } else {
                                            String::new()
                                        }
                                    ),
                                );
                                row("Serial", st.serial.clone());
                                row("Firmware", st.firmware.clone());
                                row("Photos folder", st.photos_dir.clone());
                            });
                        if !st.last_error.is_empty() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!("Last error: {}", st.last_error)).color(RED),
                            );
                        }

                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.heading("Settings");
                            ui.checkbox(&mut self.show_all_settings, "show all");
                        });
                        if st.settings.is_empty() {
                            ui.label(RichText::new("Connect a camera to see its settings.").weak());
                        }
                        let mut change: Option<(String, String)> = None;
                        egui::Grid::new("settings")
                            .num_columns(2)
                            .spacing([12.0, 6.0])
                            .show(ui, |ui| {
                                for s in &st.settings {
                                    let unknown = s.key.starts_with("0x");
                                    if unknown && !self.show_all_settings {
                                        continue;
                                    }
                                    ui.label(&s.name);
                                    if s.writable && !s.options.is_empty() {
                                        let mut sel = s.value.clone();
                                        egui::ComboBox::from_id_salt(&s.key)
                                            .width(190.0)
                                            .selected_text(&s.value)
                                            .show_ui(ui, |ui| {
                                                for o in &s.options {
                                                    ui.selectable_value(&mut sel, o.clone(), o);
                                                }
                                            });
                                        if sel != s.value {
                                            change = Some((s.key.clone(), sel));
                                        }
                                    } else if s.writable && !unknown {
                                        let id = ui.make_persistent_id(("edit", &s.key));
                                        let mut text = ui
                                            .data_mut(|d| d.get_temp::<String>(id))
                                            .unwrap_or_else(|| s.value.clone());
                                        let r = ui.add(
                                            egui::TextEdit::singleline(&mut text)
                                                .desired_width(190.0),
                                        );
                                        if r.changed() {
                                            ui.data_mut(|d| d.insert_temp(id, text.clone()));
                                        }
                                        if r.lost_focus()
                                            && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                        {
                                            change = Some((s.key.clone(), text));
                                            ui.data_mut(|d| d.remove::<String>(id));
                                        } else if !r.has_focus() {
                                            ui.data_mut(|d| d.remove::<String>(id));
                                        }
                                    } else {
                                        ui.label(RichText::new(&s.value).weak());
                                    }
                                    ui.end_row();
                                }
                            });
                        if let Some((k, v)) = change {
                            self.set_setting(k, v);
                        }
                        if let Some((ok, m)) = self.set_msg.lock().unwrap().as_ref() {
                            ui.label(RichText::new(m).color(if *ok { GREEN } else { RED }));
                        }

                        ui.add_space(14.0);
                        ui.heading("Connection");
                        let d = &mut self.draft;
                        ui.horizontal_wrapped(|ui| {
                            ui.radio_value(&mut d.connection, Connection::Auto, "Auto");
                            ui.radio_value(&mut d.connection, Connection::Usb, "USB");
                            ui.radio_value(&mut d.connection, Connection::Wifi, "Wi-Fi");
                            ui.radio_value(&mut d.connection, Connection::Simulator, "Simulator");
                        });
                        egui::Grid::new("conn")
                            .num_columns(2)
                            .spacing([12.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Camera Wi-Fi IP");
                                ui.add(
                                    egui::TextEdit::singleline(&mut d.wifi_host)
                                        .hint_text("e.g. 192.168.1.50")
                                        .desired_width(180.0),
                                );
                                ui.end_row();
                                ui.label("Save photos to");
                                ui.horizontal(|ui| {
                                    ui.radio_value(
                                        &mut d.camera.save_to,
                                        SaveTo::Computer,
                                        "Computer",
                                    );
                                    ui.radio_value(
                                        &mut d.camera.save_to,
                                        SaveTo::Card,
                                        "Card + computer",
                                    );
                                });
                                ui.end_row();
                                ui.label("Live view fps");
                                ui.add(egui::Slider::new(&mut d.live_view_fps, 5..=60));
                                ui.end_row();
                                ui.label("HTTP port");
                                ui.add(egui::DragValue::new(&mut d.port).range(1024..=65535));
                                ui.end_row();
                            });
                        ui.horizontal(|ui| {
                            use obscura::PhotoSize;
                            let mut size = if d.camera.best_quality {
                                d.camera.photo_size
                            } else {
                                PhotoSize::Camera
                            };
                            let name = |s: PhotoSize| match s {
                                PhotoSize::Small => "S1 JPEG (about 3000 px, fastest)",
                                PhotoSize::Large => "Largest Fine JPEG",
                                PhotoSize::Camera => "Keep the camera's setting",
                            };
                            ui.label("Photo size on connect");
                            egui::ComboBox::from_id_salt("photo_size")
                                .selected_text(name(size))
                                .show_ui(ui, |ui| {
                                    for s in [PhotoSize::Small, PhotoSize::Large, PhotoSize::Camera]
                                    {
                                        ui.selectable_value(&mut size, s, name(s));
                                    }
                                });
                            if size != PhotoSize::Camera {
                                d.camera.photo_size = size;
                            }
                            d.camera.best_quality = size != PhotoSize::Camera;
                        });
                        ui.checkbox(
                            &mut d.camera.shoot_on_af_fail,
                            "Shoot even if autofocus fails",
                        );
                        ui.checkbox(
                            &mut d.camera.keep_camera_screen,
                            "Keep the camera's screen on during live view",
                        );
                        ui.horizontal(|ui| {
                            let changed = serde_json::to_string(&self.draft).ok()
                                != serde_json::to_string(&self.cfg).ok();
                            if ui
                                .add_enabled(changed, egui::Button::new("Save & apply"))
                                .clicked()
                            {
                                let port_changed = self.draft.port != self.cfg.port
                                    || self.draft.bind != self.cfg.bind;
                                self.cfg = self.draft.clone();
                                self.cfg.save(&self.cfg_path);
                                self.shared.send(Cmd::Configure(Box::new(self.cfg.clone())));
                                *self.set_msg.lock().unwrap() = Some((
                                    true,
                                    if port_changed {
                                        "Saved. Restart Obscura to use the new port.".into()
                                    } else {
                                        "Saved and applied.".into()
                                    },
                                ));
                            }
                            if ui.add_enabled(changed, egui::Button::new("Undo")).clicked() {
                                self.draft = self.cfg.clone();
                            }
                        });
                        ui.add_space(8.0);
                    });
            });

        // ---------- center: live view + test shot ----------
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.show_lv, "Live view");
                let ready = st.state == State::Ready;
                let busy = self.shot.lock().unwrap().busy;
                let b = egui::Button::new(RichText::new(if busy { "Shooting…" } else { "Take test photo" }).strong().color(Color32::BLACK)).fill(ORANGE);
                if ui.add_enabled(ready && !busy, b).clicked() {
                    self.take_photo();
                }
                if ui.add_enabled(ready, egui::Button::new("Autofocus")).clicked() {
                    let (tx, _rx) = std::sync::mpsc::channel();
                    self.shared.send(Cmd::Autofocus(tx));
                }
                if ui.button("Open status page").clicked() {
                    let url = st.api.clone();
                    let _ = open_url(&url);
                }
            });
            ui.add_space(6.0);
            let avail = ui.available_size();
            let lv_h = (avail.y * 0.66).max(200.0);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(avail.x, lv_h), egui::Sense::hover());
            ui.painter().rect_filled(rect, 8.0, Color32::BLACK);
            match (&self.lv_tex, self.show_lv) {
                (Some(t), true) if self.lv_size[0] > 0 => {
                    let ar = self.lv_size[0] as f32 / self.lv_size[1] as f32;
                    let mut size = egui::vec2(rect.width(), rect.width() / ar);
                    if size.y > rect.height() {
                        size = egui::vec2(rect.height() * ar, rect.height());
                    }
                    let r = egui::Rect::from_center_size(rect.center(), size);
                    ui.painter().image(t.id(), r, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                }
                _ => {
                    let msg = if !self.show_lv {
                        "Live view hidden"
                    } else if st.state == State::Ready {
                        "Starting live view…"
                    } else {
                        "Waiting for the camera — plug it in by USB and switch it on"
                    };
                    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, msg, egui::FontId::proportional(16.0), Color32::GRAY);
                }
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if let Some(t) = &self.shot_tex {
                    let h = (ui.available_height() - 4.0).clamp(60.0, 220.0);
                    let ar = t.size()[0] as f32 / t.size()[1] as f32;
                    ui.add(egui::Image::from_texture((t.id(), egui::vec2(h * ar, h))));
                }
                ui.vertical(|ui| {
                    ui.label(RichText::new("Last photo").strong());
                    match &self.shot.lock().unwrap().result {
                        None => {
                            ui.label(RichText::new("No photo yet. Press “Take test photo” to check the shutter and download.").weak());
                        }
                        Some(Ok((name, w, h, bytes, ms))) => {
                            ui.label(RichText::new("Shutter and download OK").color(GREEN));
                            ui.label(name.to_string());
                            ui.label(format!("{w} × {h} px, {:.1} MB, {ms} ms", *bytes as f32 / 1_048_576.0));
                        }
                        Some(Err(e)) => {
                            ui.label(RichText::new(format!("Failed: {e}")).color(RED));
                        }
                    }
                });
            });
        });
    }
}

fn open_url(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    let c = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let c = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let c = std::process::Command::new("xdg-open").arg(url).spawn();
    c.map(|_| ())
}
