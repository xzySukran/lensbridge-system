//! Installer window: welcome → progress → done (or error), in the style of modern
//! app installers. The same window handles uninstall.
use crate::{
    steps::{self, Backend, Mode, Options, Step},
    APP_NAME, VERSION,
};
use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke, TextureHandle, TextureOptions, Vec2};
use std::sync::{Arc, Mutex};

const BG: Color32 = Color32::from_rgb(0x0d, 0x0f, 0x12);
const PANEL: Color32 = Color32::from_rgb(0x14, 0x18, 0x1e);
const LINE: Color32 = Color32::from_rgb(0x23, 0x2a, 0x33);
const TEXT: Color32 = Color32::from_rgb(0xe9, 0xed, 0xf2);
const MUTED: Color32 = Color32::from_rgb(0x8b, 0x95, 0xa3);
const ACCENT: Color32 = Color32::from_rgb(0x4f, 0xd1, 0xa5);
const ACCENT_INK: Color32 = Color32::from_rgb(0x06, 0x28, 0x1c);
const DANGER: Color32 = Color32::from_rgb(0xff, 0x6b, 0x6b);

#[derive(Clone, PartialEq)]
enum Screen {
    Welcome,
    Working,
    Done,
    Failed(String),
}

#[derive(Default)]
struct Progress {
    fraction: f32,
    label: String,
    index: usize,
    finished: Option<Result<(), String>>,
}

struct App {
    backend: Arc<dyn Backend>,
    mode: Mode,
    opts: Options,
    screen: Screen,
    progress: Arc<Mutex<Progress>>,
    plan: Vec<Step>,
    logo: Option<TextureHandle>,
    installed: Option<String>,
}

impl App {
    fn start(&mut self, ctx: &egui::Context) {
        self.plan = steps::plan(self.mode, &self.opts);
        self.screen = Screen::Working;
        let (b, mode, opts, p, ctx) = (self.backend.clone(), self.mode, self.opts.clone(), self.progress.clone(), ctx.clone());
        std::thread::spawn(move || {
            let opts_run = Options { launch: false, ..opts };
            let mut i = 0usize;
            let r = steps::run(b.as_ref(), mode, &opts_run, &mut |f, l| {
                let mut g = p.lock().unwrap();
                g.fraction = f;
                g.label = l.to_string();
                g.index = i;
                i += 1;
                drop(g);
                ctx.request_repaint();
            });
            p.lock().unwrap().finished = Some(r);
            ctx.request_repaint();
        });
    }

    fn logo(&mut self, ctx: &egui::Context) -> TextureHandle {
        self.logo
            .get_or_insert_with(|| {
                let d = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon-256.png")).unwrap_or_default();
                let img = egui::ColorImage::from_rgba_unmultiplied([d.width as usize, d.height as usize], &d.rgba);
                ctx.load_texture("logo", img, TextureOptions::LINEAR)
            })
            .clone()
    }
}

fn primary(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    let b = egui::Button::new(RichText::new(text).size(15.0).strong().color(if enabled { ACCENT_INK } else { MUTED }))
        .fill(if enabled { ACCENT } else { LINE })
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(10))
        .min_size(Vec2::new(150.0, 40.0));
    ui.add_enabled(enabled, b)
}

fn danger(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let b = egui::Button::new(RichText::new(text).size(15.0).strong().color(Color32::WHITE))
        .fill(Color32::from_rgb(0xd9, 0x4a, 0x4a))
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(10))
        .min_size(Vec2::new(150.0, 40.0));
    ui.add(b)
}

fn secondary(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let b = egui::Button::new(RichText::new(text).size(14.0).color(TEXT))
        .fill(PANEL)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(CornerRadius::same(10))
        .min_size(Vec2::new(110.0, 40.0));
    ui.add(b)
}

/// Round status marker: done (filled with a check), current (ring with an arc), pending (ring).
fn marker(ui: &mut egui::Ui, state: i8, t: f64) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    match state {
        1 => {
            p.circle_filled(c, 8.0, ACCENT);
            p.line_segment([c + Vec2::new(-4.0, 0.0), c + Vec2::new(-1.0, 3.0)], Stroke::new(2.0, ACCENT_INK));
            p.line_segment([c + Vec2::new(-1.0, 3.0), c + Vec2::new(4.5, -3.5)], Stroke::new(2.0, ACCENT_INK));
        }
        0 => {
            p.circle_stroke(c, 7.5, Stroke::new(2.0, LINE));
            let a0 = (t * 5.0) as f32;
            let pts: Vec<egui::Pos2> = (0..=16).map(|i| {
                let a = a0 + i as f32 * 0.12;
                c + Vec2::new(a.cos(), a.sin()) * 7.5
            }).collect();
            p.add(egui::Shape::line(pts, Stroke::new(2.0, ACCENT)));
        }
        2 => {
            p.circle_filled(c, 3.0, MUTED);
        }
        _ => {
            p.circle_stroke(c, 7.5, Stroke::new(1.5, LINE));
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.screen == Screen::Working {
            if let Some(r) = self.progress.lock().unwrap().finished.take() {
                self.screen = match r {
                    Ok(()) => Screen::Done,
                    Err(e) => Screen::Failed(e),
                };
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(30));
            }
        }
        let logo = self.logo(&ctx);
        let install = self.mode == Mode::Install;

        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show(ui, |ui| {
            // ---- left hero column ----
            let full = ui.max_rect();
            let hero = egui::Rect::from_min_size(full.min, Vec2::new(230.0, full.height()));
            let p = ui.painter_at(hero);
            p.rect_filled(hero, 0.0, PANEL);
            // soft accent glow
            for (r, a) in [(150.0, 10u8), (110.0, 16), (80.0, 22)] {
                p.circle_filled(hero.center() - Vec2::new(0.0, 40.0), r, Color32::from_rgba_unmultiplied(0x4f, 0xd1, 0xa5, a));
            }
            let lr = egui::Rect::from_center_size(hero.center() - Vec2::new(0.0, 40.0), Vec2::splat(112.0));
            egui::Image::from_texture(egui::load::SizedTexture::new(logo.id(), lr.size())).paint_at(ui, lr);
            p.text(hero.center() + Vec2::new(0.0, 46.0), egui::Align2::CENTER_CENTER, APP_NAME, egui::FontId::proportional(24.0), TEXT);
            p.text(hero.center() + Vec2::new(0.0, 74.0), egui::Align2::CENTER_CENTER, format!("versi {VERSION}"), egui::FontId::proportional(13.0), MUTED);
            p.text(hero.center_bottom() - Vec2::new(0.0, 22.0), egui::Align2::CENTER_CENTER, "Kamera iPhone jadi webcam PC", egui::FontId::proportional(12.0), MUTED);

            // ---- right content ----
            let content = egui::Rect::from_min_max(full.min + Vec2::new(230.0 + 32.0, 28.0), full.max - Vec2::new(30.0, 24.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(content), |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                match self.screen.clone() {
                    Screen::Welcome => {
                        if install {
                            let title = match &self.installed {
                                Some(v) if v != VERSION => format!("Perbarui ke {APP_NAME} {VERSION}"),
                                Some(_) => format!("Pasang ulang {APP_NAME}"),
                                None => format!("Pasang {APP_NAME}"),
                            };
                            ui.label(RichText::new(title).size(24.0).strong().color(TEXT));
                            if let Some(v) = &self.installed {
                                ui.label(RichText::new(format!("Versi terpasang: {v}. Pengaturan Anda tetap tersimpan.")).color(MUTED));
                            } else {
                                ui.label(RichText::new("Satu kali pasang: aplikasi + kamera virtual \"LensBridge Camera\" untuk Zoom, Meet, Teams, dan OBS.").color(MUTED));
                            }
                            ui.add_space(10.0);
                            egui::Frame::new().fill(PANEL).stroke(Stroke::new(1.0, LINE)).corner_radius(12).inner_margin(14).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.checkbox(&mut self.opts.desktop_shortcut, RichText::new("Buat shortcut di Desktop").color(TEXT));
                                ui.checkbox(&mut self.opts.firewall, RichText::new("Izinkan di Windows Firewall").color(TEXT))
                                    .on_hover_text("Agar iPhone bisa tersambung langsung lewat Wi-Fi (delay paling rendah) tanpa jendela peringatan firewall.");
                                ui.label(RichText::new("   Disarankan: koneksi langsung lewat Wi-Fi, delay paling rendah").size(11.5).color(MUTED));
                                ui.checkbox(&mut self.opts.launch, RichText::new("Buka LensBridge setelah selesai").color(TEXT));
                            });
                            ui.add_space(4.0);
                            ui.label(RichText::new(format!("Lokasi: {}", self.backend.install_dir())).size(12.0).color(MUTED));
                        } else {
                            ui.label(RichText::new(format!("Hapus {APP_NAME}?")).size(24.0).strong().color(TEXT));
                            ui.label(RichText::new(format!("{APP_NAME} {} akan dihapus dari PC ini:", self.installed.clone().unwrap_or_else(|| VERSION.into()))).color(MUTED));
                            egui::Frame::new().fill(PANEL).stroke(Stroke::new(1.0, LINE)).corner_radius(12).inner_margin(14).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                for t in ["Aplikasi Control Panel", "Kamera virtual \"LensBridge Camera\"", "Shortcut Start Menu & Desktop", "Aturan Windows Firewall"] {
                                    ui.horizontal(|ui| {
                                        marker(ui, 2, 0.0);
                                        ui.label(RichText::new(t).color(TEXT));
                                    });
                                }
                                ui.add_space(4.0);
                                ui.checkbox(&mut self.opts.remove_data, RichText::new("Hapus juga semua data & pengaturan").color(TEXT))
                                    .on_hover_text("Pengaturan, log, dan riwayat koneksi di folder AppData setiap pengguna PC ini.");
                            });
                        }
                        ui.with_layout(egui::Layout::bottom_up(egui::Align::Max), |ui| {
                            ui.horizontal(|ui| {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    let clicked = if install {
                                        primary(ui, if self.installed.is_some() { "Perbarui" } else { "Pasang" }, true).clicked()
                                    } else {
                                        danger(ui, "Hapus").clicked()
                                    };
                                    if clicked {
                                        self.start(&ctx);
                                    }
                                    if secondary(ui, "Batal").clicked() {
                                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                    }
                                });
                            });
                        });
                    }
                    Screen::Working => {
                        let g = self.progress.lock().unwrap();
                        let (frac, label, idx) = (g.fraction, g.label.clone(), g.index);
                        drop(g);
                        ui.label(RichText::new(if install { format!("Memasang {APP_NAME}…") } else { format!("Menghapus {APP_NAME}…") }).size(24.0).strong().color(TEXT));
                        ui.label(RichText::new(&label).color(MUTED));
                        ui.add_space(4.0);
                        ui.add(egui::ProgressBar::new(frac).desired_height(8.0).fill(ACCENT).corner_radius(4.0));
                        ui.add_space(10.0);
                        let t = ui.input(|i| i.time);
                        for (i, s) in self.plan.iter().enumerate() {
                            ui.horizontal(|ui| {
                                let st = if i < idx { 1 } else if i == idx { 0 } else { -1 };
                                marker(ui, st, t);
                                ui.label(RichText::new(s.label(self.mode)).color(if st >= 0 { TEXT } else { MUTED }));
                            });
                        }
                    }
                    Screen::Done => {
                        if install {
                            ui.label(RichText::new(format!("{APP_NAME} siap dipakai")).size(24.0).strong().color(TEXT));
                            ui.label(RichText::new("Langkah berikutnya:").color(MUTED));
                            for (n, t) in [
                                "Buka LensBridge – kode dan PIN tampil di layar.",
                                "Di iPhone, buka halaman kamera di Safari lalu masukkan kode dan PIN.",
                                "Di Zoom/Meet/OBS pilih kamera \"LensBridge Camera\".",
                            ]
                            .iter()
                            .enumerate()
                            {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(format!("{}", n + 1)).strong().color(ACCENT));
                                    ui.label(RichText::new(*t).color(TEXT));
                                });
                            }
                        } else {
                            ui.label(RichText::new(format!("{APP_NAME} telah dihapus")).size(24.0).strong().color(TEXT));
                            ui.label(RichText::new(if self.opts.remove_data {
                                "Aplikasi, kamera virtual, dan semua datanya sudah dihapus dari PC ini. Sisa folder akan hilang sepenuhnya dalam beberapa detik (atau setelah PC dimulai ulang bila ada file yang sedang dipakai)."
                            } else {
                                "Aplikasi dan kamera virtual sudah dihapus. Pengaturan Anda tetap disimpan untuk pemasangan berikutnya."
                            }).color(MUTED));
                            ui.label(RichText::new("Terima kasih telah memakai LensBridge.").color(MUTED));
                        }
                        ui.with_layout(egui::Layout::bottom_up(egui::Align::Max), |ui| {
                            ui.horizontal(|ui| {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if install {
                                        if primary(ui, "Buka LensBridge", true).clicked() {
                                            self.backend.launch();
                                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                        }
                                        if secondary(ui, "Selesai").clicked() {
                                            if self.opts.launch {
                                                self.backend.launch();
                                            }
                                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                        }
                                    } else if primary(ui, "Tutup", true).clicked() {
                                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                    }
                                });
                            });
                        });
                    }
                    Screen::Failed(e) => {
                        ui.label(RichText::new(if install { "Pemasangan gagal" } else { "Penghapusan gagal" }).size(24.0).strong().color(DANGER));
                        egui::Frame::new().fill(PANEL).stroke(Stroke::new(1.0, LINE)).corner_radius(12).inner_margin(14).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(e).color(TEXT));
                        });
                        ui.label(RichText::new("Tutup aplikasi lain yang memakai kamera, lalu jalankan installer lagi. Jika masih gagal, mulai ulang PC.").size(12.5).color(MUTED));
                        ui.with_layout(egui::Layout::bottom_up(egui::Align::Max), |ui| {
                            ui.horizontal(|ui| {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if primary(ui, "Coba lagi", true).clicked() {
                                        *self.progress.lock().unwrap() = Progress::default();
                                        self.start(&ctx);
                                    }
                                    if secondary(ui, "Tutup").clicked() {
                                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                    }
                                });
                            });
                        });
                    }
                }
            });
        });
    }
}

pub fn run(backend: Arc<dyn Backend>, mode: Mode) -> eframe::Result {
    let installed = backend.installed_version();
    let title = if mode == Mode::Install { format!("{APP_NAME} Setup") } else { format!("Hapus {APP_NAME}") };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([720.0, 440.0])
            .with_resizable(false)
            .with_maximize_button(false)
            .with_title(title)
            .with_icon(Arc::new(eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon-256.png")).unwrap_or_default())),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "LensBridge Setup",
        options,
        Box::new(move |cc| {
            let mut v = egui::Visuals::dark();
            v.panel_fill = BG;
            v.override_text_color = Some(TEXT);
            v.selection.bg_fill = ACCENT;
            v.widgets.inactive.corner_radius = CornerRadius::same(6);
            v.widgets.hovered.corner_radius = CornerRadius::same(6);
            v.widgets.active.corner_radius = CornerRadius::same(6);
            cc.egui_ctx.set_visuals(v);
            cc.egui_ctx.all_styles_mut(|s| s.spacing.button_padding = Vec2::new(12.0, 6.0));
            let mut app = App {
                backend,
                mode,
                opts: Options::default(),
                screen: Screen::Welcome,
                progress: Arc::new(Mutex::new(Progress::default())),
                plan: Vec::new(),
                logo: None,
                installed,
            };
            if std::env::args().any(|a| a == "--autostart") {
                app.start(&cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    )
}
