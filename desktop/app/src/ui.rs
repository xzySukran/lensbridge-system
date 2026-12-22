//! Control panel (egui), iVCam-style: pair once, then tune resolution / frame rate / quality.
use crate::{
    config::{normalize_page_url, normalize_server_url, Config},
    look::{Framing, Look, PhoneOrientation},
    session::{Command, PhoneState, ServerState, Shared},
    video::VideoPipeline,
};
use eframe::egui::{self, Color32, ColorImage, RichText, TextureHandle, TextureOptions};
use lb_protocol::{
    codes::{pretty_code, pretty_pin},
    signal::{Quality, VideoSettings},
};
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc::UnboundedSender;

const ACCENT: Color32 = Color32::from_rgb(0x4f, 0xd1, 0xa5);
const DANGER: Color32 = Color32::from_rgb(0xff, 0x6b, 0x6b);
const MUTED: Color32 = Color32::from_rgb(0x8b, 0x95, 0xa3);
const WARN: Color32 = Color32::from_rgb(0xf5, 0xc0, 0x4f);

pub struct ControlPanel {
    shared: Arc<Shared>,
    video: VideoPipeline,
    cmds: UnboundedSender<Command>,
    vcam_status: Result<String, String>,
    config: Config,
    server_edit: String,
    phone_edit: String,
    settings_error: Option<String>,
    show_pin: bool,
    show_settings: bool,
    preview: Option<TextureHandle>,
    preview_gen: u64,
    qr: Option<(String, TextureHandle)>,
    logo: Option<TextureHandle>,
    /// Look changed but not written to disk yet (sliders are saved when released).
    look_dirty: Option<std::time::Instant>,
}

impl ControlPanel {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        shared: Arc<Shared>,
        video: VideoPipeline,
        cmds: UnboundedSender<Command>,
        vcam_status: Result<String, String>,
        config: Config,
    ) -> Self {
        let ctx = cc.egui_ctx.clone();
        shared.set_repaint(move || ctx.request_repaint());
        Self {
            shared,
            video,
            cmds,
            vcam_status,
            server_edit: config.server_url.clone(),
            phone_edit: config.phone_url.clone(),
            settings_error: None,
            config,
            show_pin: true,
            show_settings: false,
            preview: None,
            preview_gen: 0,
            qr: None,
            logo: None,
            look_dirty: None,
        }
    }

    fn send(&self, c: Command) {
        let _ = self.cmds.send(c);
    }

    fn update_preview(&mut self, ctx: &egui::Context) {
        let p = self.video.preview.lock();
        if p.generation == self.preview_gen || p.rgba.is_empty() {
            return;
        }
        self.preview_gen = p.generation;
        let img = ColorImage::from_rgba_unmultiplied([p.width, p.height], &p.rgba);
        drop(p);
        match &mut self.preview {
            Some(t) => t.set(img, TextureOptions::LINEAR),
            None => self.preview = Some(ctx.load_texture("preview", img, TextureOptions::LINEAR)),
        }
    }

    fn qr_texture(&mut self, ctx: &egui::Context, data: &str) -> Option<TextureHandle> {
        if let Some((d, t)) = &self.qr {
            if d == data {
                return Some(t.clone());
            }
        }
        let code = qrcode::QrCode::new(data.as_bytes()).ok()?;
        let n = code.width();
        let (quiet, scale) = (2usize, 5usize);
        let size = (n + quiet * 2) * scale;
        let colors = code.to_colors();
        let mut pixels = vec![Color32::WHITE; size * size];
        for y in 0..n {
            for x in 0..n {
                if colors[y * n + x] == qrcode::Color::Dark {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            pixels[((y + quiet) * scale + dy) * size + (x + quiet) * scale + dx] = Color32::BLACK;
                        }
                    }
                }
            }
        }
        let tex = ctx.load_texture("qr", ColorImage::new([size, size], pixels), TextureOptions::NEAREST);
        self.qr = Some((data.to_string(), tex.clone()));
        Some(tex)
    }

    /// Store, persist and push new video settings to the phone.
    fn set_video(&mut self, v: VideoSettings) {
        if *self.shared.settings.lock() == v {
            return;
        }
        *self.shared.settings.lock() = v.clone();
        self.config.video = v;
        self.config.save();
        self.send(Command::ApplySettings);
    }

    fn settings_panel(&mut self, ui: &mut egui::Ui, st: &crate::session::UiState) {
        egui::Frame::group(ui.style()).inner_margin(12).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Koneksi").strong());
            egui::Grid::new("conn").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label("Server signaling");
                ui.add(egui::TextEdit::singleline(&mut self.server_edit).desired_width(360.0).hint_text("wss://lensbridge-signal.akun.workers.dev/ws"));
                ui.end_row();
                ui.label("Halaman iPhone");
                ui.add(egui::TextEdit::singleline(&mut self.phone_edit).desired_width(360.0).hint_text("https://lensbridge-cam.akun.workers.dev/"));
                ui.end_row();
            });
            ui.horizontal(|ui| {
                if ui.button("Simpan & sambungkan ulang").clicked() {
                    match (normalize_server_url(&self.server_edit), normalize_page_url(&self.phone_edit)) {
                        (Some(server), Some(phone)) => {
                            self.server_edit = server.clone();
                            self.phone_edit = phone.clone();
                            self.config.server_url = server.clone();
                            self.config.phone_url = phone;
                            self.config.save();
                            let page = self.config.effective_phone_url();
                            self.shared.update(|u| u.phone_url = page);
                            self.settings_error = None;
                            self.send(Command::SetServer(server));
                        }
                        _ => self.settings_error = Some("Alamat tidak valid.".into()),
                    }
                }
                if let Some(e) = &self.settings_error {
                    ui.label(RichText::new(e).color(DANGER));
                }
            });
            if let ServerState::Offline(why) = &st.server {
                ui.label(RichText::new(format!("Kesalahan server: {why}")).color(DANGER).size(12.0));
            }
        });
        ui.add_space(6.0);
    }

    fn video_settings(&mut self, ui: &mut egui::Ui, connected: bool) {
        let mut v = self.shared.settings.lock().clone();
        egui::Grid::new("video").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("Resolusi");
            egui::ComboBox::from_id_salt("res")
                .width(150.0)
                .selected_text(format!("{} × {}", v.width, v.height))
                .show_ui(ui, |ui| {
                    for (w, h) in VideoSettings::RESOLUTIONS {
                        let label = match h {
                            360 => "640 × 360",
                            540 => "960 × 540",
                            720 => "1280 × 720 (HD)",
                            _ => "1920 × 1080 (Full HD)",
                        };
                        if ui.selectable_label(v.width == w && v.height == h, label).clicked() {
                            v.width = w;
                            v.height = h;
                        }
                    }
                });
            ui.end_row();

            ui.label("Frame rate");
            egui::ComboBox::from_id_salt("fps").width(150.0).selected_text(format!("{} fps", v.fps)).show_ui(ui, |ui| {
                for f in VideoSettings::FRAME_RATES {
                    ui.selectable_value(&mut v.fps, f, format!("{f} fps"));
                }
            });
            ui.end_row();

            ui.label("Kualitas");
            egui::ComboBox::from_id_salt("q").width(150.0).selected_text(v.quality.label()).show_ui(ui, |ui| {
                for q in Quality::ALL {
                    ui.selectable_value(&mut v.quality, q, q.label());
                }
            });
            ui.end_row();
        });
        ui.label(
            RichText::new(format!(
                "≈ {:.1} Mbps{}",
                v.bitrate() as f32 / 1e6,
                if connected { " · langsung diterapkan ke iPhone" } else { " · diterapkan saat iPhone tersambung" }
            ))
            .size(12.0)
            .color(MUTED),
        );
        self.set_video(v);
    }

    fn set_look(&mut self, l: Look) {
        let mut cur = self.video.look.lock();
        if *cur != l {
            *cur = l.clone();
            drop(cur);
            self.config.look = l;
            self.look_dirty = Some(std::time::Instant::now());
        }
    }

    fn save_look_if_idle(&mut self, ui: &egui::Ui) {
        if let Some(t) = self.look_dirty {
            if !ui.ctx().input(|i| i.pointer.any_down()) && t.elapsed() > Duration::from_millis(400) {
                self.config.save();
                self.look_dirty = None;
            }
        }
    }

    /// Orientation (portrait/landscape, rotate, mirror, framing) and beauty effects.
    fn look_panel(&mut self, ui: &mut egui::Ui, st: &crate::session::UiState, vstats: &crate::video::VideoStats) {
        let mut l = self.video.look.lock().clone();
        let phone = st.remote.orientation.as_deref().map(PhoneOrientation::parse).unwrap_or_default();
        egui::Frame::group(ui.style()).inner_margin(14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.columns(2, |cols| {
                // ---- orientation ----
                let ui = &mut cols[0];
                ui.label(RichText::new("Orientasi").strong());
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let video_portrait = vstats.height > vstats.width;
                    let held = match phone {
                        PhoneOrientation::Portrait => "iPhone: tegak (portrait)",
                        PhoneOrientation::LandscapeCw | PhoneOrientation::LandscapeCcw => "iPhone: miring (landscape)",
                        PhoneOrientation::Unknown if vstats.width == 0 => "iPhone: –",
                        PhoneOrientation::Unknown if video_portrait => "iPhone: portrait",
                        PhoneOrientation::Unknown => "iPhone: landscape",
                    };
                    chip(ui, held, if phone.is_landscape() || (!video_portrait && vstats.width > 0) { ACCENT } else { MUTED });
                    if vstats.width > 0 {
                        ui.label(RichText::new(format!("video {}×{}", vstats.width, vstats.height)).size(12.0).color(MUTED));
                    }
                });
                ui.add_space(6.0);
                let land = ui
                    .add(egui::Button::selectable(l.landscape, RichText::new("Landscape-kan").strong()).min_size(egui::vec2(170.0, 30.0)))
                    .on_hover_text("Hasil kamera selalu mendatar dan memenuhi layar: diputar otomatis bila iPhone dimiringkan dengan kunci rotasi aktif, atau dipotong rapi bila iPhone tegak.");
                if land.clicked() {
                    l.landscape = !l.landscape;
                }
                ui.horizontal(|ui| {
                    if ui.button("Putar 90°").on_hover_text("Putar gambar searah jarum jam").clicked() {
                        l.rotate = (l.rotate + 90) % 360;
                    }
                    if ui.add(egui::Button::selectable(l.mirror, "Cermin")).clicked() {
                        l.mirror = !l.mirror;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Bingkai");
                    egui::ComboBox::from_id_salt("framing").width(160.0).selected_text(l.framing.label()).show_ui(ui, |ui| {
                        for f in Framing::ALL {
                            ui.selectable_value(&mut l.framing, f, f.label());
                        }
                    });
                });
                if l.rotate != 0 {
                    ui.label(RichText::new(format!("Diputar {}°", l.rotate)).size(12.0).color(MUTED));
                }

                // ---- beauty ----
                let ui = &mut cols[1];
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Percantik").strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Reset").clicked() {
                            l = l.with_beauty_of(&Look::default());
                        }
                    });
                });
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    for (name, p) in Look::presets() {
                        if ui.add(egui::Button::selectable(l.same_beauty(&p), name)).clicked() {
                            l = l.with_beauty_of(&p);
                        }
                    }
                });
                ui.add_space(4.0);
                egui::Grid::new("beauty").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
                    let row = |ui: &mut egui::Ui, label: &str, v: &mut i32, r: std::ops::RangeInclusive<i32>| {
                        ui.label(label);
                        ui.add(egui::Slider::new(v, r).trailing_fill(true));
                        ui.end_row();
                    };
                    let mut smooth = l.smooth as i32;
                    row(ui, "Haluskan kulit", &mut smooth, 0..=100);
                    l.smooth = smooth as u32;
                    row(ui, "Kecerahan", &mut l.brightness, -50..=50);
                    row(ui, "Kontras", &mut l.contrast, -50..=50);
                    row(ui, "Saturasi", &mut l.saturation, -100..=100);
                    row(ui, "Kehangatan", &mut l.warmth, -50..=50);
                });
                if vstats.effects_ms > 0.0 {
                    ui.label(RichText::new(format!("efek {:.1} ms/frame", vstats.effects_ms)).size(11.5).color(MUTED));
                }
            });
        });
        self.set_look(l);
        self.save_look_if_idle(ui);
    }
}

fn chip(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.15))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(color).size(13.0));
        });
}

impl eframe::App for ControlPanel {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.update_preview(&ctx);
        let st = self.shared.ui.lock().clone();
        let vstats = self.video.stats.lock().clone();
        let update = self.shared.update.lock().clone();
        let streaming = st.phone == PhoneState::Streaming;

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                // ---------------- header ----------------
                ui.horizontal(|ui| {
                    let logo = self.logo.get_or_insert_with(|| {
                        let img = image_from_png(include_bytes!("../../assets/icon-64.png"));
                        ctx.load_texture("logo", img, TextureOptions::LINEAR)
                    });
                    ui.add(egui::Image::from_texture(egui::load::SizedTexture::new(logo.id(), [28.0, 28.0])));
                    ui.heading(RichText::new("LensBridge").strong());
                    ui.label(RichText::new(format!("v{}", env!("CARGO_PKG_VERSION"))).color(MUTED));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Pengaturan").clicked() {
                            self.show_settings = !self.show_settings;
                        }
                        match &st.server {
                            ServerState::Online => chip(ui, "Server online", ACCENT),
                            ServerState::Connecting => chip(ui, "Menghubungkan server…", MUTED),
                            ServerState::Offline(_) => chip(ui, "Server offline", DANGER),
                        }
                    });
                });
                ui.add_space(6.0);

                if let Some(u) = &update {
                    egui::Frame::group(ui.style()).fill(WARN.gamma_multiply(0.12)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(format!("Versi baru {} tersedia.", u.version)).color(WARN));
                            if let Some(page) = u.page.clone().or(u.url.clone()) {
                                ui.hyperlink_to("Unduh pembaruan", page);
                            }
                        });
                    });
                    ui.add_space(6.0);
                }

                if self.show_settings {
                    self.settings_panel(ui, &st);
                }

                // ---------------- pairing ----------------
                egui::Frame::group(ui.style()).inner_margin(14).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if streaming {
                        ui.horizontal(|ui| {
                            chip(ui, "Tersambung", ACCENT);
                            let r = &st.remote;
                            ui.label(format!(
                                "{} · kamera {}",
                                r.device.clone().unwrap_or_else(|| "iPhone".into()),
                                match r.camera.as_deref() { Some("user") => "depan", _ => "belakang" }
                            ));
                            if let Some(route) = &st.remote.route {
                                let txt = match route.as_str() {
                                    "host" => "P2P jaringan lokal",
                                    "relay" => "via TURN relay",
                                    _ => "P2P internet",
                                };
                                chip(ui, txt, if route == "host" { ACCENT } else { WARN });
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button(RichText::new("Putuskan").color(DANGER)).clicked() {
                                    self.send(Command::Disconnect);
                                }
                            });
                        });
                        match st.remote.route.as_deref() {
                            Some("host") | None => {}
                            Some("relay") => {
                                ui.label(RichText::new("Video lewat server relay: delay paling tinggi. Sambungkan iPhone dan PC ke Wi-Fi yang sama untuk hasil tercepat.").size(12.0).color(WARN));
                            }
                            Some(_) => {
                                ui.label(RichText::new("Video lewat internet. Untuk delay terendah, sambungkan iPhone dan PC ke Wi-Fi yang sama (Wi-Fi tamu/kos kadang memblokir koneksi antar perangkat).").size(12.0).color(WARN));
                            }
                        }
                        return;
                    }
                    ui.label(RichText::new("1. Buka di Safari iPhone/iPad").color(MUTED));
                    ui.label(RichText::new(&st.phone_url).monospace().size(15.0));
                    ui.add_space(8.0);
                    ui.label(RichText::new("2. Masukkan kode & PIN").color(MUTED));
                    match (&st.code, &st.pin) {
                        (Some(code), Some(pin)) => {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(RichText::new("KODE").size(11.0).color(MUTED));
                                    ui.label(RichText::new(pretty_code(code)).monospace().size(34.0).strong());
                                });
                                ui.add_space(24.0);
                                ui.vertical(|ui| {
                                    ui.label(RichText::new("PIN").size(11.0).color(MUTED));
                                    let shown = if self.show_pin { pretty_pin(pin) } else { "••• •••".into() };
                                    ui.label(RichText::new(shown).monospace().size(34.0).strong().color(ACCENT));
                                });
                                let qr_data = format!("{}#{}", st.phone_url, code);
                                if let Some(tex) = self.qr_texture(&ctx, &qr_data) {
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.add(egui::Image::from_texture(egui::load::SizedTexture::new(tex.id(), [104.0, 104.0])))
                                            .on_hover_text("Pindai dengan kamera iPhone: halaman terbuka dengan kode terisi. PIN tetap diketik.");
                                    });
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.checkbox(&mut self.show_pin, "Tampilkan PIN");
                                if ui.button("Kode & PIN baru").clicked() {
                                    self.send(Command::NewCode);
                                }
                                match st.phone {
                                    PhoneState::Verifying => chip(ui, "Memverifikasi PIN…", MUTED),
                                    PhoneState::Connecting => chip(ui, "Menyambungkan video…", MUTED),
                                    _ => chip(ui, "Menunggu perangkat…", MUTED),
                                }
                            });
                        }
                        _ => {
                            ui.label(RichText::new("Menunggu server…").size(18.0).color(MUTED));
                        }
                    }
                    if let Some(n) = &st.notice {
                        ui.add_space(4.0);
                        ui.label(RichText::new(n).color(DANGER));
                    }
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("PIN tidak pernah dikirim ke server. Koneksi diamankan dengan PAKE + DTLS-SRTP end-to-end.")
                            .size(11.5)
                            .color(MUTED),
                    );
                });

                // ---------------- video + iVCam-style settings ----------------
                ui.add_space(8.0);
                egui::Frame::group(ui.style()).inner_margin(14).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_top(|ui| {
                        let (pw, ph) = (360.0, 202.5);
                        match (&self.preview, streaming) {
                            (Some(tex), true) => {
                                let size = tex.resolution_vec2();
                                let scale = (pw / size.x.max(1.0)).min(ph / size.y.max(1.0));
                                let (rect, _) = ui.allocate_exact_size(egui::vec2(pw, ph), egui::Sense::hover());
                                ui.painter().rect_filled(rect, 6.0, Color32::BLACK);
                                let img_rect = egui::Rect::from_center_size(rect.center(), size * scale);
                                egui::Image::from_texture(egui::load::SizedTexture::new(tex.id(), size * scale)).paint_at(ui, img_rect);
                            }
                            _ => {
                                let (rect, _) = ui.allocate_exact_size(egui::vec2(pw, ph), egui::Sense::hover());
                                ui.painter().rect_filled(rect, 6.0, Color32::from_gray(18));
                                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "Belum ada video", egui::FontId::proportional(14.0), MUTED);
                            }
                        }
                        ui.add_space(12.0);
                        ui.vertical(|ui| {
                            ui.label(RichText::new("Pengaturan video").strong());
                            ui.add_space(4.0);
                            self.video_settings(ui, streaming);
                            ui.add_space(8.0);
                            if streaming {
                                ui.label(
                                    RichText::new(format!(
                                        "Diterima: {}×{} @ {:.0} fps",
                                        vstats.width, vstats.height, vstats.fps
                                    ))
                                    .size(12.5),
                                );
                                let rtt = st.remote.rtt_ms.map(|r| format!("{r:.0} ms")).unwrap_or_else(|| "–".into());
                                ui.label(RichText::new(format!("RTT {rtt} · proses PC {:.1} ms", vstats.pipeline_ms)).size(12.0).color(MUTED));
                                ui.label(RichText::new("Pratinjau = gambar yang diterima Zoom/Meet/OBS").size(11.5).color(MUTED));
                            }
                        });
                    });
                    ui.add_space(8.0);
                    ui.separator();
                    match &self.vcam_status {
                        Ok(s) => ui.label(RichText::new(s).size(12.5)),
                        Err(e) => ui.label(RichText::new(format!("Kamera virtual: {e}")).size(12.5).color(DANGER)),
                    };
                    ui.label(RichText::new(format!("Output: {}", vstats.sink_status)).size(12.0).color(MUTED));
                });

                // ---------------- orientation + beauty ----------------
                ui.add_space(8.0);
                self.look_panel(ui, &st, &vstats);
            });
        });
        ctx.request_repaint_after(Duration::from_millis(250));
    }
}

pub fn run(
    shared: Arc<Shared>,
    video: VideoPipeline,
    cmds: UnboundedSender<Command>,
    vcam_status: Result<String, String>,
    config: Config,
) -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([820.0, 820.0])
            .with_min_inner_size([700.0, 520.0])
            .with_title("LensBridge – Control Panel")
            .with_icon(Arc::new(eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon-256.png")).unwrap_or_default())),
        ..Default::default()
    };
    let cmds2 = cmds.clone();
    let r = eframe::run_native(
        "LensBridge",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(ControlPanel::new(cc, shared, video, cmds, vcam_status, config)))
        }),
    );
    let _ = cmds2.send(Command::Shutdown);
    r
}

fn image_from_png(bytes: &[u8]) -> ColorImage {
    match eframe::icon_data::from_png_bytes(bytes) {
        Ok(d) => ColorImage::from_rgba_unmultiplied([d.width as usize, d.height as usize], &d.rgba),
        Err(_) => ColorImage::new([1, 1], vec![Color32::TRANSPARENT]),
    }
}
