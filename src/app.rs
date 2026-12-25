//! Antarmuka pengguna (egui): satu halaman untuk menyalin game.
//! Arah desain dan alasannya ada di DESIGN.md.

use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui::{
    self, Align, Button, CursorIcon, FontSelection, Label, Layout, Margin, Response, RichText,
    ScrollArea, Sense, Shape, Stroke, StrokeKind, TextWrapMode, Ui, UserAttentionType,
    ViewportCommand, WidgetInfo, WidgetText, WidgetType,
};

use crate::adapter::Adapter;
use crate::node::{Config, Node, Peer};
use crate::setup;
use crate::steam::{self, Game};
use crate::theme::{self, palette, semibold, TOUCH};
use crate::transfer::{Decision, State, Transfer};

const CONTENT_WIDTH: f32 = 800.0;
/// Kolom cari baru berguna kalau daftarnya tidak muat sekali lihat.
const SEARCH_FROM: usize = 6;

/// Isi library Steam di PC ini.
pub enum Catalog {
    Loading,
    NoSteam,
    Ready { games: Vec<Game>, libraries: Vec<PathBuf> },
}

fn load_catalog() -> Catalog {
    let libraries = steam::libraries();
    if libraries.is_empty() {
        Catalog::NoSteam
    } else {
        Catalog::Ready { games: steam::games(), libraries }
    }
}

/// Tindakan yang menyentuh sistem; dipisah supaya klik bisa diuji.
#[derive(Clone, Copy)]
pub struct Actions {
    load: fn() -> Catalog,
    repair: fn() -> Result<(), String>,
    restart_steam: fn() -> Result<(), String>,
    game_running: fn() -> bool,
    save: fn(&Config) -> std::io::Result<()>,
}

impl Default for Actions {
    fn default() -> Self {
        Self {
            load: load_catalog,
            repair: setup::repair,
            restart_steam: steam::restart,
            game_running: steam::game_running,
            save: Config::save,
        }
    }
}

#[derive(Clone, Default)]
enum TaskState {
    #[default]
    Idle,
    Running,
    Finished(Result<(), String>),
}

/// Pekerjaan lambat di thread lain.
#[derive(Clone, Default)]
struct Task(Arc<Mutex<TaskState>>);

impl Task {
    fn start(&self, work: fn() -> Result<(), String>) {
        *self.0.lock().unwrap() = TaskState::Running;
        let state = self.0.clone();
        thread::spawn(move || {
            let result = work();
            *state.lock().unwrap() = TaskState::Finished(result);
        });
    }

    fn state(&self) -> TaskState {
        self.0.lock().unwrap().clone()
    }

    fn running(&self) -> bool {
        matches!(self.state(), TaskState::Running)
    }
}

/// Salinan state per frame, supaya kunci tidak dipegang selama menggambar.
struct View {
    adapters: Vec<Adapter>,
    active: Option<Adapter>,
    peer: Option<Peer>,
    transfers: Vec<Arc<Transfer>>,
    legacy: bool,
    /// Kabel aktif, tetapi PC lain tidak kunjung terlihat.
    stuck: bool,
}

impl View {
    fn linked(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.up)
    }

    fn receiving(&self) -> bool {
        self.transfers.iter().any(|t| t.incoming && t.is_active() && !t.needs_decision())
    }

    fn busy(&self) -> bool {
        self.transfers.iter().any(|t| t.is_active())
    }
}

pub struct App {
    node: Arc<Node>,
    actions: Actions,
    catalog: Arc<Mutex<Catalog>>,
    library: usize,
    filter: String,
    repair: Task,
    restart: Task,
    save_error: Option<String>,
    /// Transfer yang sedang ditanyakan apakah data sementaranya dihapus.
    confirm_discard: Option<u64>,
    /// Tawaran terakhir yang sudah menandai tombol di taskbar.
    alerted: Option<u64>,
    received: usize,
    /// Steam perlu dimulai ulang begitu keadaannya aman.
    restart_due: bool,
}

impl App {
    pub fn new(ctx: &egui::Context, node: Arc<Node>, actions: Actions) -> Self {
        theme::apply(ctx);
        let app = Self {
            node,
            actions,
            catalog: Arc::new(Mutex::new(Catalog::Loading)),
            library: 0,
            filter: String::new(),
            repair: Task::default(),
            restart: Task::default(),
            save_error: None,
            confirm_discard: None,
            alerted: None,
            received: 0,
            restart_due: false,
        };
        app.reload();
        app
    }

    fn reload(&self) {
        *self.catalog.lock().unwrap() = Catalog::Loading;
        let (catalog, load) = (self.catalog.clone(), self.actions.load);
        thread::spawn(move || {
            let loaded = load();
            *catalog.lock().unwrap() = loaded;
        });
    }

    fn view(&self) -> View {
        let s = self.node.shared();
        View {
            adapters: s.adapters.clone(),
            active: s.active.clone(),
            peer: s.peers.values().min_by(|a, b| a.name.cmp(&b.name)).cloned(),
            transfers: s.transfers.clone(),
            legacy: s.legacy,
            stuck: s.searching_since.is_some_and(|t| t.elapsed() > Duration::from_secs(12)),
        }
    }

    fn draw(&mut self, ctx: &egui::Context) {
        ctx.request_repaint_after(Duration::from_millis(250));
        let v = self.view();
        self.react(ctx, &v);

        let side = ((ctx.screen_rect().width() - CONTENT_WIDTH) / 2.0).clamp(24.0, 120.0) as i8;
        let margin = |y: i8| Margin::symmetric(side, y);
        egui::TopBottomPanel::top("link")
            .frame(egui::Frame::new().fill(ctx.style().visuals.panel_fill).inner_margin(margin(16)))
            .show(ctx, |ui| self.link(ui, &v));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(ctx.style().visuals.panel_fill).inner_margin(margin(0)))
            .show(ctx, |ui| {
                ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    ui.add_space(20.0);
                    self.offers(ui, &v);
                    self.transfers(ui, &v);
                    self.problems(ui, &v);
                    self.games(ui, &v);
                    ui.add_space(24.0);
                    ui.collapsing("Pengaturan", |ui| self.settings(ui, &v));
                    ui.add_space(24.0);
                });
            });
    }

    /// Tanggapi perubahan yang terjadi sejak frame terakhir.
    fn react(&mut self, ctx: &egui::Context, v: &View) {
        let offer = v.transfers.iter().find(|t| t.needs_decision()).map(|t| t.id);
        if offer.is_some() && offer != self.alerted {
            ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(UserAttentionType::Informational));
        }
        self.alerted = offer;

        let done = |t: &&Arc<Transfer>| t.incoming && matches!(t.state(), State::Done { .. });
        let received = v.transfers.iter().filter(done).count();
        if received > self.received {
            self.reload();
            self.restart = Task::default();
            self.restart_due = self.node.config.lock().unwrap().restart_steam;
        }
        self.received = received;
        if self.restart_due && !v.receiving() && !(self.actions.game_running)() {
            self.restart_due = false;
            self.restart.start(self.actions.restart_steam);
        }
    }

    /// Garis antara dua nama PC: utuh berarti terhubung, putus-putus berarti belum.
    fn link(&self, ui: &mut Ui, v: &View) {
        let p = palette(ui);
        let name = self.node.config.lock().unwrap().name.clone();
        let status = link_status(v, self.node.has_usb4);

        let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), Sense::hover());
        let max = rect.width() * 0.34;
        let text = |text: &str, color| {
            WidgetText::from(RichText::new(text).font(egui::FontId::new(17.0, semibold())).color(color))
                .into_galley(ui, Some(TextWrapMode::Truncate), max, FontSelection::Default)
        };
        let left = text(&name, p.text);
        let right = match &v.peer {
            Some(peer) => text(&peer.name, p.text),
            None => text("PC lain", p.muted),
        };
        let y = rect.center().y;
        let (x0, x1) = (rect.left() + left.size().x + 16.0, rect.right() - right.size().x - 16.0);
        let painter = ui.painter();
        painter.galley(egui::pos2(rect.left(), y - left.size().y / 2.0), left, p.text);
        painter.galley(egui::pos2(rect.right() - right.size().x, y - right.size().y / 2.0), right.clone(), p.text);

        let speed = v.active.as_ref().filter(|a| a.up).map(|a| bits(a.speed_bps as f64));
        let speed = speed.map(|s| painter.layout_no_wrap(s, egui::FontId::proportional(13.0), p.muted));
        // Beri celah di tengah garis untuk angka kecepatan kabel.
        let middle = (x0 + x1) / 2.0;
        let segments = match &speed {
            Some(s) => {
                let gap = s.size().x / 2.0 + 10.0;
                vec![(x0, middle - gap), (middle + gap, x1)]
            }
            None => vec![(x0, x1)],
        };
        for (from, to) in segments {
            let line = [egui::pos2(from, y), egui::pos2(to, y)];
            if v.peer.is_some() {
                painter.line_segment(line, Stroke::new(3.0_f32, p.accent));
            } else {
                painter.extend(Shape::dashed_line(&line, Stroke::new(2.0_f32, p.border), 6.0, 6.0));
            }
        }
        if let Some(s) = speed {
            painter.galley(egui::pos2(middle - s.size().x / 2.0, y - s.size().y / 2.0), s, p.muted);
        }
        let peer = v.peer.as_ref().map_or("PC lain, belum terhubung", |p| &p.name);
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, format!("{name} ke {peer}")));

        ui.add(Label::new(RichText::new(status).color(p.muted)).wrap());
    }

    /// Tawaran dari PC lain; satu-satunya hal yang butuh keputusan, jadi paling atas.
    fn offers(&mut self, ui: &mut Ui, v: &View) {
        let Some(t) = v.transfers.iter().find(|t| t.needs_decision()) else { return };
        let catalog = self.catalog.clone();
        let catalog = catalog.lock().unwrap();
        let libraries: &[PathBuf] = match &*catalog {
            Catalog::Ready { libraries, .. } => libraries,
            _ => &[],
        };
        self.library = self.library.min(libraries.len().saturating_sub(1));

        let size = bytes(t.total.load(Relaxed) as f64);
        ui.add(Label::new(RichText::new(format!("Terima {}?", t.title)).heading()).wrap());
        ui.add(Label::new(format!("{} ingin mengirim {size}.", t.peer)).wrap());
        match (&*catalog, libraries) {
            (Catalog::Loading, _) => {
                ui.label("Membaca library Steam di PC ini...");
            }
            (_, []) => {
                ui.colored_label(
                    palette(ui).error,
                    "Steam tidak ditemukan di PC ini. Pasang Steam, buka sekali, lalu klik Cari Steam lagi.",
                );
            }
            (_, [only]) => {
                ui.add(Label::new(format!("Game akan dipasang di {}.", only.display())).wrap());
            }
            (_, many) => {
                ui.label("Pasang di library:");
                for (i, lib) in many.iter().enumerate() {
                    ui.radio_value(&mut self.library, i, lib.display().to_string());
                }
            }
        }
        if self.node.config.lock().unwrap().restart_steam {
            ui.add(Label::new("Setelah selesai, Steam di PC ini dimulai ulang supaya game langsung muncul.").wrap());
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if let Some(dest) = libraries.get(self.library) {
                if primary(ui, "Terima").clicked() {
                    t.decide(Decision::Accept(dest.clone()));
                }
            } else if matches!(*catalog, Catalog::NoSteam) && button(ui, true, "Cari Steam lagi").clicked() {
                // Kunci catalog masih dipegang di sini; muat ulang dari thread lain.
                let (catalog, load) = (self.catalog.clone(), self.actions.load);
                thread::spawn(move || {
                    let loaded = load();
                    *catalog.lock().unwrap() = loaded;
                });
            }
            if button(ui, true, "Tolak").clicked() {
                t.decide(Decision::Reject);
            }
        });
        ui.add_space(24.0);
    }

    fn transfers(&mut self, ui: &mut Ui, v: &View) {
        let shown: Vec<_> = v.transfers.iter().rev().filter(|t| !t.needs_decision()).collect();
        if shown.is_empty() {
            return;
        }
        for t in &shown {
            ui.push_id(t.id, |ui| self.transfer(ui, v, t));
            ui.add_space(16.0);
        }
        if shown.iter().any(|t| !t.is_active()) && button(ui, true, "Bersihkan riwayat").clicked() {
            self.node.shared().transfers.retain(|t| t.is_active());
        }
        ui.add_space(24.0);
    }

    fn transfer(&mut self, ui: &mut Ui, v: &View, t: &Arc<Transfer>) {
        let p = palette(ui);
        let (total, done) = (t.total.load(Relaxed), t.done.load(Relaxed));
        let state = t.state();
        let direction = if t.incoming { "dari" } else { "ke" };
        let who = format!("{} {direction} {}", t.title, t.peer);

        if state == State::Running {
            let rate = t.rate();
            let left = if rate > 1.0 {
                format!("{} lagi", duration(total.saturating_sub(done) as f64 / rate))
            } else {
                "Menghitung sisa waktu".into()
            };
            ui.add(Label::new(who).truncate());
            ui.label(RichText::new(left).heading());
            progress(ui, done as f32 / total.max(1) as f32, &t.title);
            row(
                ui,
                120.0,
                |ui| {
                    let text = format!(
                        "{} dari {}, {}/s",
                        bytes(done as f64),
                        bytes(total as f64),
                        bytes(rate)
                    );
                    ui.add(Label::new(RichText::new(text).color(p.muted)).wrap());
                },
                |ui| {
                    if button(ui, true, "Batalkan").clicked() {
                        t.cancel();
                    }
                },
            );
            return;
        }

        ui.add(Label::new(RichText::new(who).family(semibold())).truncate());
        match state {
            State::Preparing | State::Waiting => {
                let text = if state == State::Waiting {
                    format!("Menunggu {} menerima. Klik Terima di sana.", t.peer)
                } else {
                    "Memeriksa akun Steam dan file...".into()
                };
                ui.add(Label::new(text).wrap());
                if button(ui, true, "Batalkan").clicked() {
                    t.cancel();
                }
            }
            State::Reconnecting => {
                let text = "Koneksi terputus. Pasang lagi kabelnya, transfer akan dilanjutkan sendiri.";
                ui.add(Label::new(RichText::new(text).color(p.error)).wrap());
                if button(ui, true, "Batalkan").clicked() {
                    t.cancel();
                }
            }
            State::Finishing => {
                ui.label("Memindahkan game ke library Steam...");
            }
            State::Done { bytes: n, secs } => {
                let rate = bytes(n as f64 / secs.max(0.001));
                ui.label(format!("Selesai. {} tersalin dalam {} ({rate}/s).", bytes(n as f64), duration(secs)));
                if t.incoming {
                    self.restart_hint(ui, v);
                }
            }
            State::Failed(e) => {
                ui.add(Label::new(RichText::new(e).color(p.error)).wrap());
                self.leftover(ui, t);
            }
            State::Running => {}
        }
    }

    fn restart_hint(&mut self, ui: &mut Ui, v: &View) {
        if self.restart_due {
            let text = if v.receiving() {
                "Steam akan dimulai ulang setelah transfer lain selesai."
            } else {
                "Steam akan dimulai ulang setelah game yang sedang dimainkan ditutup."
            };
            ui.add(Label::new(text).wrap());
            return;
        }
        match self.restart.state() {
            TaskState::Running => {
                ui.label("Memulai ulang Steam...");
                return;
            }
            TaskState::Finished(Ok(())) => {
                ui.label("Steam sudah dibuka ulang. Cari game ini di library Anda.");
                return;
            }
            TaskState::Finished(Err(e)) => {
                ui.colored_label(palette(ui).error, e);
            }
            TaskState::Idle => {
                ui.label("Steam baru membaca game ini setelah dimulai ulang.");
            }
        }
        if primary(ui, "Mulai ulang Steam").clicked() {
            self.restart.start(self.actions.restart_steam);
        }
    }

    /// Data transfer yang gagal disimpan supaya bisa dilanjutkan; menghapusnya
    /// berarti mengulang dari awal, jadi tanyakan dulu.
    fn leftover(&mut self, ui: &mut Ui, t: &Arc<Transfer>) {
        if t.leftover().is_none() {
            return;
        }
        if self.confirm_discard != Some(t.id) {
            ui.add(Label::new("File yang sudah diterima masih disimpan. Kirim game ini lagi untuk melanjutkan.").wrap());
            if button(ui, true, "Hapus file sementara").clicked() {
                self.confirm_discard = Some(t.id);
            }
            return;
        }
        ui.label("Hapus file yang sudah diterima? Transfer berikutnya mulai dari awal.");
        ui.horizontal(|ui| {
            if button(ui, true, "Hapus").clicked() {
                self.confirm_discard = None;
                let t = t.clone();
                thread::spawn(move || {
                    if let Err(e) = t.discard_leftover() {
                        t.set_state(State::Failed(format!("File sementara gagal dihapus: {e}")));
                    }
                });
            }
            if button(ui, true, "Simpan").clicked() {
                self.confirm_discard = None;
            }
        });
    }

    /// Masalah koneksi yang bisa diperbaiki dari sini.
    fn problems(&mut self, ui: &mut Ui, v: &View) {
        let (title, text, action) = if v.legacy {
            (
                "Pengaturan versi lama masih terpasang",
                "Versi sebelumnya memasang IP tetap dan memblokir transfer Steam di Wi-Fi. Versi ini tidak memerlukannya.",
                "Hapus pengaturan lama",
            )
        } else if v.stuck {
            (
                "PC lain belum terlihat",
                "Buka aplikasi ini, dengan versi yang sama, di PC lain. Kalau sudah terbuka, firewall mungkin memblokirnya. Izinkan aplikasi di kedua PC.",
                "Izinkan di firewall",
            )
        } else {
            match self.repair.state() {
                TaskState::Finished(Ok(())) if v.peer.is_none() && v.linked() => {
                    ui.label("Pengaturan sudah diperbaiki. Tunggu sampai satu menit agar kedua PC terhubung.");
                    ui.add_space(24.0);
                }
                _ => {}
            }
            return;
        };
        ui.label(RichText::new(title).family(semibold()));
        ui.add(Label::new(text).wrap());
        if let TaskState::Finished(Err(e)) = self.repair.state() {
            ui.add(Label::new(RichText::new(e).color(palette(ui).error)).wrap());
        }
        let note = if self.repair.running() {
            "Menunggu izin admin..."
        } else if v.busy() {
            "Tersedia setelah transfer selesai."
        } else {
            "Windows akan meminta izin admin."
        };
        ui.horizontal_wrapped(|ui| {
            if button(ui, !self.repair.running() && !v.busy(), action).clicked() {
                self.repair.start(self.actions.repair);
            }
            ui.colored_label(palette(ui).muted, note);
        });
        ui.add_space(24.0);
    }

    fn games(&mut self, ui: &mut Ui, v: &View) {
        let p = palette(ui);
        let catalog = self.catalog.clone();
        let catalog = catalog.lock().unwrap();
        let mut reload = false;
        row(
            ui,
            130.0,
            |ui| {
                ui.label(RichText::new("Game di PC ini").heading());
            },
            |ui| reload = button(ui, !matches!(*catalog, Catalog::Loading), "Muat ulang").clicked(),
        );
        match &*catalog {
            Catalog::Loading => {
                ui.label("Membaca library Steam...");
            }
            Catalog::NoSteam => {
                ui.add(
                    Label::new(
                        RichText::new("Steam tidak ditemukan di PC ini. Pasang Steam, buka sekali, lalu klik Muat ulang.")
                            .color(p.error),
                    )
                    .wrap(),
                );
            }
            Catalog::Ready { games, .. } if games.is_empty() => {
                ui.add(
                    Label::new("Belum ada game Steam di PC ini. Untuk menerima game, klik Kirim di PC lain dan biarkan jendela ini terbuka.")
                        .wrap(),
                );
            }
            Catalog::Ready { games, libraries } => {
                if v.peer.is_none() {
                    ui.colored_label(p.muted, "Tombol Kirim aktif setelah PC lain terhubung.");
                }
                if games.len() >= SEARCH_FROM {
                    let label = ui.label("Cari game");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.filter)
                            .margin(theme::FIELD_MARGIN)
                            .desired_width(280.0)
                            .min_size(egui::vec2(0.0, TOUCH))
                            .vertical_align(Align::Center),
                    )
                    .labelled_by(label.id);
                } else {
                    self.filter.clear();
                }
                let filter = self.filter.trim().to_lowercase();
                let shown: Vec<_> = games.iter().filter(|g| g.name.to_lowercase().contains(&filter)).collect();
                if shown.is_empty() {
                    ui.label(format!("Tidak ada game bernama \"{}\" di PC ini.", self.filter.trim()));
                }
                for (i, g) in shown.into_iter().enumerate() {
                    if i > 0 {
                        ui.separator();
                    }
                    self.game(ui, v, g, libraries.len() > 1);
                }
            }
        }
        if reload {
            drop(catalog);
            self.reload();
        }
    }

    fn game(&self, ui: &mut Ui, v: &View, g: &Game, show_library: bool) {
        let p = palette(ui);
        let sending = v.transfers.iter().any(|t| !t.incoming && t.is_active() && t.title == g.name);
        let detail = if !g.ready {
            "Belum terpasang penuh. Selesaikan unduhannya di Steam.".to_string()
        } else if sending {
            "Sedang dikirim".to_string()
        } else if show_library {
            format!("{} di {}", bytes(g.size as f64), g.library.display())
        } else {
            bytes(g.size as f64)
        };
        row(
            ui,
            96.0,
            |ui| {
                ui.add(Label::new(RichText::new(&g.name).family(semibold())).truncate());
                ui.add(Label::new(RichText::new(detail).color(p.muted)).wrap());
            },
            |ui| {
                let send = button(ui, g.ready && !sending && v.peer.is_some(), "Kirim");
                let enabled = send.enabled();
                send.widget_info(|| {
                    WidgetInfo::labeled(WidgetType::Button, enabled, format!("Kirim {}", g.name))
                });
                if let (true, Some(peer)) = (send.clicked(), &v.peer) {
                    self.node.send(peer, g.clone());
                }
            },
        );
    }

    fn settings(&mut self, ui: &mut Ui, v: &View) {
        let p = palette(ui);
        let mut cfg = self.node.config.lock().unwrap().clone();
        let before = cfg.clone();
        let mut save = false;

        let label = ui.label("Nama PC ini, seperti yang terlihat di PC lain");
        let name = ui
            .add(
                egui::TextEdit::singleline(&mut cfg.name)
                    .char_limit(64)
                    .margin(theme::FIELD_MARGIN)
                    .desired_width(296.0)
                    .min_size(egui::vec2(0.0, TOUCH))
                    .vertical_align(Align::Center),
            )
            .labelled_by(label.id);
        if name.lost_focus() {
            if cfg.name.trim().is_empty() {
                cfg.name = Config::default().name;
            }
            save = true;
        }
        ui.add_space(10.0);

        const AUTO: &str = "Otomatis (USB4 atau Thunderbolt)";
        let label = ui.label("Adapter jaringan");
        let current = match &cfg.adapter {
            None => AUTO.to_string(),
            Some(id) => v
                .adapters
                .iter()
                .find(|a| a.id == *id)
                .map_or("Adapter tidak ditemukan".into(), |a| a.name.clone()),
        };
        egui::ComboBox::from_id_salt("adapter")
            .selected_text(current)
            .width(320.0_f32.min(ui.available_width()))
            .show_ui(ui, |ui| {
                save |= ui.selectable_value(&mut cfg.adapter, None, AUTO).changed();
                for a in v.adapters.iter().filter(|a| a.up) {
                    let text = format!("{}: {}", a.name, a.description);
                    save |= ui.selectable_value(&mut cfg.adapter, Some(a.id.clone()), text).changed();
                }
            })
            .response
            .labelled_by(label.id);
        if cfg.adapter.is_some() {
            ui.add(
                Label::new("Semua orang di jaringan ini bisa melihat PC Anda dan menawarkan game. Transfer tidak dienkripsi.")
                    .wrap(),
            );
        }
        if let Some(a) = &v.active {
            let ips: Vec<String> = a.ips.iter().map(|ip| ip.to_string()).collect();
            let text = format!("Memakai {} ({}), alamat {}", a.name, a.description, ips.join(", "));
            ui.add(Label::new(RichText::new(text).color(p.muted)).wrap());
        }
        ui.add_space(10.0);
        save |= ui.checkbox(&mut cfg.restart_steam, "Mulai ulang Steam otomatis setelah menerima game").changed();
        if save {
            self.save_error = (self.actions.save)(&cfg).err().map(|e| e.to_string());
        }
        if let Some(e) = &self.save_error {
            ui.colored_label(p.error, format!("Pengaturan gagal disimpan: {e}"));
        }
        if cfg != before {
            *self.node.config.lock().unwrap() = cfg;
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.draw(ctx);
    }
}

// ----------------------------------------------------------------- pembantu

fn link_status(v: &View, has_usb4: bool) -> String {
    match (&v.peer, &v.active) {
        _ if v.transfers.iter().any(|t| matches!(t.state(), State::Running | State::Finishing)) => {
            "Jangan cabut kabel sampai transfer selesai.".into()
        }
        (Some(_), _) => "Terhubung. Game hanya bisa disalin kalau kedua PC login ke akun Steam yang sama.".into(),
        (None, Some(a)) if a.up => "Kabel tersambung. Buka aplikasi ini juga di PC lain.".into(),
        (None, Some(a)) => format!("{} belum tersambung ke PC lain. Periksa kabelnya.", a.description),
        (None, None) if has_usb4 => {
            "Sambungkan kedua PC dengan kabel USB4 atau Thunderbolt. Kabel charger biasa tidak bisa dipakai.".into()
        }
        (None, None) => {
            "Windows tidak menemukan port USB4 di PC ini. Kalau port-nya Thunderbolt, pasang driver dari pembuat PC.".into()
        }
    }
}

/// Isi di kiri memakai sisa lebar; tombol di kanan selalu utuh.
fn row(ui: &mut Ui, right_width: f32, left: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        let width = (ui.available_width() - right_width - 16.0).max(80.0);
        ui.allocate_ui_with_layout(egui::vec2(width, TOUCH), Layout::top_down(Align::Min), |ui| {
            ui.set_width(width);
            left(ui);
        });
        ui.with_layout(Layout::right_to_left(Align::Center), right);
    });
}

fn button(ui: &mut Ui, enabled: bool, text: &str) -> Response {
    let r = ui.add_enabled(enabled, Button::new(text).min_size(egui::vec2(88.0, TOUCH)));
    if !enabled && ui.rect_contains_pointer(r.rect) {
        ui.ctx().set_cursor_icon(CursorIcon::NotAllowed);
    }
    r
}

fn primary(ui: &mut Ui, text: &str) -> Response {
    ui.scope(|ui| {
        theme::accent_buttons(ui);
        button(ui, true, text)
    })
    .inner
}

fn progress(ui: &mut Ui, fraction: f32, name: &str) {
    let p = palette(ui);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 12.0), Sense::hover());
    let fraction = fraction.clamp(0.0, 1.0);
    let filled = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * fraction, rect.height()));
    let painter = ui.painter();
    painter.rect_filled(rect, 2, p.field);
    painter.rect_filled(filled, 2, p.accent);
    painter.rect_stroke(rect, 2, Stroke::new(1.0_f32, p.border), StrokeKind::Inside);
    response.widget_info(|| {
        let text = format!("Progres {name}: {:.0} persen", fraction * 100.0);
        WidgetInfo::labeled(WidgetType::ProgressIndicator, true, text)
    });
}

fn scaled(mut n: f64, units: &[&str]) -> String {
    let mut i = 0;
    while n >= 1000.0 && i + 1 < units.len() {
        n /= 1000.0;
        i += 1;
    }
    let digits = if i == 0 || n >= 100.0 || n.fract() < 0.05 { 0 } else { 1 };
    format!("{n:.digits$} {}", units[i])
}

fn bytes(n: f64) -> String {
    scaled(n, &["B", "KB", "MB", "GB", "TB"])
}

fn bits(n: f64) -> String {
    scaled(n, &["bps", "Kbps", "Mbps", "Gbps"])
}

fn duration(secs: f64) -> String {
    let s = secs.round() as u64;
    match s {
        0..=59 => format!("{s} detik"),
        60..=3599 => format!("{} menit {} detik", s / 60, s % 60),
        _ => format!("{} jam {} menit", s / 3600, s % 3600 / 60),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::node::tests::{fake_library, wait, Pair};
    use egui_kittest::kittest::Queryable;
    use egui_kittest::Harness;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    static REPAIRS: AtomicUsize = AtomicUsize::new(0);
    static RESTARTS: AtomicUsize = AtomicUsize::new(0);
    static SAVES: AtomicUsize = AtomicUsize::new(0);

    static PLAYING: AtomicBool = AtomicBool::new(false);

    pub const FAKE: Actions = Actions {
        load: || Catalog::NoSteam,
        repair: || {
            REPAIRS.fetch_add(1, Relaxed);
            Ok(())
        },
        restart_steam: || {
            RESTARTS.fetch_add(1, Relaxed);
            Ok(())
        },
        game_running: || PLAYING.load(Relaxed),
        save: |_| {
            SAVES.fetch_add(1, Relaxed);
            Ok(())
        },
    };

    /// Jendela aplikasi tanpa layar; semua klik lewat peristiwa mouse/keyboard egui.
    pub fn window(node: &Arc<Node>, catalog: Catalog, width: f32) -> Harness<'static, App> {
        let app = App::new(&egui::Context::default(), node.clone(), FAKE);
        // Pemuatan awal harus selesai dulu, supaya tidak menimpa katalog tes.
        wait("pemuatan awal", || (!matches!(*app.catalog.lock().unwrap(), Catalog::Loading)).then_some(()));
        *app.catalog.lock().unwrap() = catalog;
        let mut h = Harness::builder().with_size(egui::vec2(width, 900.0)).build_state(
            |ctx, app: &mut App| {
                // Huruf baru berlaku di frame berikutnya, jadi frame pertama kosong.
                if ctx.cumulative_pass_nr() == 0 {
                    theme::apply(ctx);
                } else {
                    app.draw(ctx);
                }
            },
            app,
        );
        h.run_steps(3);
        h
    }

    fn click(h: &mut Harness<'static, App>, label: &str) {
        h.get_by_label(label).click();
        h.run_steps(3);
    }

    fn see(h: &mut Harness<'static, App>, text: &str) {
        wait(text, || {
            h.run_steps(1);
            h.query_by_label_contains(text).map(|_| ())
        });
    }

    #[test]
    fn formats() {
        assert_eq!(bytes(999.0), "999 B");
        assert_eq!(bytes(1_500_000.0), "1.5 MB");
        assert_eq!(bits(20e9), "20 Gbps");
        assert_eq!(duration(3725.0), "1 jam 2 menit");
    }

    #[test]
    fn copies_a_game_by_clicking() {
        let p = Pair::new("klik");
        let game = fake_library(&p.dir.join("libA"));
        let lib = p.dir.join("libB");
        std::fs::create_dir_all(lib.join("steamapps")).unwrap();
        p.peer();
        wait("arah balik", || (!p.b.shared().peers.is_empty()).then_some(()));
        let mut a = window(&p.a, Catalog::Ready { games: vec![game], libraries: vec![p.dir.join("libA")] }, 900.0);
        let mut b = window(&p.b, Catalog::Ready { games: vec![], libraries: vec![lib.clone()] }, 900.0);
        see(&mut b, "Belum ada game Steam");

        // Tolak dulu, lalu terima.
        click(&mut a, "Kirim Tes");
        see(&mut b, "Terima Tes?");
        click(&mut b, "Tolak");
        see(&mut a, "Ditolak oleh PC penerima");
        click(&mut a, "Bersihkan riwayat");
        assert!(a.query_by_label_contains("Ditolak").is_none());

        click(&mut a, "Kirim Tes");
        see(&mut a, "Klik Terima di sana");
        see(&mut b, "Terima Tes?");
        assert!(b.query_by_label_contains("Steam di PC ini dimulai ulang").is_some());
        // Selama ada game yang dimainkan, Steam tidak boleh ditutup.
        PLAYING.store(true, Relaxed);
        let before = RESTARTS.load(Relaxed);
        click(&mut b, "Terima");
        see(&mut a, "Selesai.");
        see(&mut b, "Selesai.");
        see(&mut b, "setelah game yang sedang dimainkan ditutup");
        assert_eq!(RESTARTS.load(Relaxed), before);
        assert!(lib.join("steamapps/common/Tes Game/game.exe").is_file());

        PLAYING.store(false, Relaxed);
        see(&mut b, "Steam sudah dibuka ulang");
        assert_eq!(RESTARTS.load(Relaxed), before + 1);

        // Kalau otomatisnya dimatikan, tombolnya yang muncul.
        click(&mut b, "Pengaturan");
        b.run_steps(20);
        click(&mut b, "Mulai ulang Steam otomatis setelah menerima game");
        assert!(!p.b.config.lock().unwrap().restart_steam);
        std::fs::remove_dir_all(&lib).unwrap();
        std::fs::create_dir_all(lib.join("steamapps")).unwrap();
        *b.state().catalog.lock().unwrap() = Catalog::Ready { games: vec![], libraries: vec![lib.clone()] };
        click(&mut b, "Bersihkan riwayat");
        click(&mut a, "Kirim Tes");
        see(&mut b, "Terima Tes?");
        click(&mut b, "Terima");
        see(&mut b, "Steam baru membaca game ini setelah dimulai ulang");
        assert_eq!(RESTARTS.load(Relaxed), before + 1);
        click(&mut b, "Mulai ulang Steam");
        see(&mut b, "Steam sudah dibuka ulang");
        assert_eq!(RESTARTS.load(Relaxed), before + 2);
    }

    #[test]
    fn cancels_by_clicking() {
        let p = Pair::new("batal-klik");
        let game = fake_library(&p.dir.join("libA"));
        p.peer();
        let mut a = window(&p.a, Catalog::Ready { games: vec![game], libraries: vec![p.dir.join("libA")] }, 900.0);
        click(&mut a, "Kirim Tes");
        see(&mut a, "Klik Terima di sana");
        click(&mut a, "Batalkan");
        see(&mut a, "Dibatalkan");
    }

    #[test]
    fn works_with_keyboard_only() {
        let p = Pair::new("keyboard");
        let game = fake_library(&p.dir.join("libA"));
        p.peer();
        let mut a = window(&p.a, Catalog::Ready { games: vec![game], libraries: vec![p.dir.join("libA")] }, 900.0);
        // Urutan Tab mengikuti urutan tampilan: Muat ulang, lalu Kirim.
        for _ in 0..2 {
            a.press_key(egui::Key::Tab);
            a.run_steps(2);
        }
        a.press_key(egui::Key::Enter);
        a.run_steps(2);
        assert_eq!(p.a.shared().transfers.len(), 1);
        p.a.shared().transfers[0].cancel();
    }

    #[test]
    fn repair_settings_and_reload_work() {
        let node = Node::new(Config { name: "PC-A".into(), ..Config::default() });
        node.shared().legacy = true;
        let mut h = window(&node, Catalog::Loading, 900.0);
        see(&mut h, "Membaca library Steam");
        let before = REPAIRS.load(Relaxed);
        click(&mut h, "Hapus pengaturan lama");
        wait("perbaikan", || (REPAIRS.load(Relaxed) > before).then_some(()));

        *h.state().catalog.lock().unwrap() = Catalog::Ready { games: vec![], libraries: vec![] };
        h.run_steps(1);
        click(&mut h, "Muat ulang");
        see(&mut h, "Steam tidak ditemukan");

        click(&mut h, "Pengaturan");
        h.run_steps(20);
        let field = "Nama PC ini, seperti yang terlihat di PC lain";
        h.get_by_role_and_label(egui::accesskit::Role::TextInput, field).focus();
        h.run_steps(2);
        h.get_by_role_and_label(egui::accesskit::Role::TextInput, field).type_text("X");
        h.run_steps(2);
        let before = SAVES.load(Relaxed);
        h.press_key(egui::Key::Enter);
        h.run_steps(2);
        assert!(SAVES.load(Relaxed) > before);
        assert_eq!(node.config.lock().unwrap().name.len(), 5);
    }

    #[test]
    fn library_choice_and_leftover_files_work() {
        let p = Pair::new("sisa-klik");
        let game = fake_library(&p.dir.join("libA"));
        // Cukup besar supaya transfer bisa dibatalkan di tengah jalan.
        let big = std::fs::File::create(game.path().join("besar.bin")).unwrap();
        big.set_len(1 << 30).unwrap();
        drop(big);
        let (one, two) = (p.dir.join("lib1"), p.dir.join("lib2"));
        p.a.send(&p.peer(), game);
        let mut b = window(&p.b, Catalog::NoSteam, 900.0);
        see(&mut b, "Terima Tes?");
        click(&mut b, "Cari Steam lagi");
        thread::sleep(Duration::from_millis(300));
        *b.state().catalog.lock().unwrap() =
            Catalog::Ready { games: vec![], libraries: vec![one.clone(), two.clone()] };
        b.run_steps(2);
        click(&mut b, &two.display().to_string());
        click(&mut b, "Terima");
        let t = p.b.shared().transfers[0].clone();
        wait("berjalan", || (t.state() == State::Running).then_some(()));
        b.run_steps(2);
        click(&mut b, "Batalkan");
        see(&mut b, "File yang sudah diterima masih disimpan");
        let staging = two.join("steamapps/common/.steam-usbc-42");
        assert!(staging.exists() && !one.exists());

        click(&mut b, "Hapus file sementara");
        click(&mut b, "Simpan");
        assert!(staging.exists());
        click(&mut b, "Hapus file sementara");
        click(&mut b, "Hapus");
        wait("terhapus", || (!staging.exists()).then_some(()));
    }

    #[test]
    fn adapter_choice_and_firewall_button_work() {
        let node = Node::new(Config::default());
        let adapter = Adapter {
            id: "guid".into(),
            name: "Ethernet".into(),
            description: "Uji".into(),
            index: 1,
            up: true,
            is_cable: false,
            speed_bps: 1_000_000_000,
            ips: vec![],
        };
        {
            let mut s = node.shared();
            s.adapters = vec![adapter.clone()];
            s.active = Some(adapter);
            s.searching_since = std::time::Instant::now().checked_sub(Duration::from_secs(60));
        }
        let mut h = window(&node, Catalog::NoSteam, 900.0);
        let before = REPAIRS.load(Relaxed);
        click(&mut h, "Izinkan di firewall");
        wait("firewall", || (REPAIRS.load(Relaxed) > before).then_some(()));

        click(&mut h, "Pengaturan");
        h.run_steps(20);
        h.get_by_role(egui::accesskit::Role::ComboBox).click();
        h.run_steps(5);
        click(&mut h, "Ethernet: Uji");
        assert_eq!(node.config.lock().unwrap().adapter.as_deref(), Some("guid"));
        see(&mut h, "Transfer tidak dienkripsi");
    }

    #[test]
    fn search_filters_and_buttons_stay_on_screen() {
        let node = Node::new(Config::default());
        let game = |i: u32| Game {
            appid: i,
            name: format!("Game {i} dengan nama yang sangat panjang supaya harus dipotong di jendela sempit"),
            install_dir: "x".into(),
            size: 1,
            library: "D:\\".into(),
            ready: true,
            owner: None,
        };
        let games = (0..8).map(game).collect();
        let mut h = window(&node, Catalog::Ready { games, libraries: vec!["D:\\".into()] }, 480.0);
        let rect = h.get_by_label_contains("Kirim Game 3").raw_bounds().unwrap();
        assert!(rect.x1 <= 480.0 && rect.x0 >= 0.0 && rect.height() >= TOUCH as f64, "{rect:?}");

        h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Cari game").focus();
        h.run_steps(2);
        h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Cari game").type_text("game 3");
        h.run_steps(3);
        assert!(h.query_by_label_contains("Kirim Game 3").is_some());
        assert!(h.query_by_label_contains("Kirim Game 4").is_none());
    }
}
