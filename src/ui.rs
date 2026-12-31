//! The manager window. Runs in its own process, see `ipc`.

use crate::config::{self, Config, HOTKEYS, Key, hotkey_name};
use crate::history::{Entry, History, Outcome, kind};
use crate::ipc::{self, State};
use crate::perf::{self, Row, Sample};
use crate::render::{GRAPH_POINTS, Bar, Cell, LAYOUTS, Layout, THEMES, Tone, View, mask};
use crate::update::{Step, Updater};
use crate::{core, util};
use eframe::egui::{self, *};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

// Surfaces are translucent: Windows blurs what is behind the window, see `Manager::glass`.
const fn white(a: u8) -> Color32 {
    Color32::from_rgba_premultiplied(a, a, a, a)
}
const SIDE: Color32 = Color32::from_rgb(0x0A, 0x0D, 0x11);
const BG: Color32 = Color32::from_rgb(0x12, 0x17, 0x1C);
const CARD: Color32 = white(13);
const LINE: Color32 = white(26);
const HOVER: Color32 = white(22);
const ACTIVE: Color32 = white(34);
/// Menus and dialogs, which lie on top of other text.
const POPUP: Color32 = Color32::from_rgb(0x1D, 0x24, 0x2B);
const TEXT: Color32 = Color32::from_rgb(0xDC, 0xE6, 0xEE);
const MUTED: Color32 = Color32::from_rgb(0xA3, 0xB1, 0xBE);
const ACCENT: Color32 = Color32::from_rgb(0x4F, 0xC3, 0x8A);
const AMBER: Color32 = Color32::from_rgb(0xE8, 0xA9, 0x3A);
const ALERT: Color32 = Color32::from_rgb(0xFF, 0x6B, 0x5E);

const TABS: [&str; 8] = ["Tổng quan", "Hiệu năng", "Overlay", "Phím tắt", "Theo dõi lỗi", "Lịch sử", "Cài đặt", "Giới thiệu"];
/// The same in Segoe Fluent Icons.
const TAB_ICONS: [&str; TABS.len()] = ["\u{E80F}", "\u{E9D9}", "\u{E7F4}", "\u{E765}", "\u{EA18}", "\u{E81C}", "\u{E713}", "\u{E946}"];
const TAB_ABOUT: usize = TABS.len() - 1;
const ICON: &[u8] = include_bytes!("../assets/icon.png");
const REPO: &str = env!("CARGO_PKG_REPOSITORY");
/// Empty strip at the top that moves the window.
const TITLE_H: f32 = 34.0;
const HOTKEY_NAMES: [(&str, &str); HOTKEYS.len()] = [
    ("Bắt đầu / tạm dừng", "Chạy hoặc dừng đồng hồ"),
    ("Reset", "Đóng phiên hiện tại, mở phiên và file log mới"),
    ("Kết thúc phiên", "Đóng file log, đồng hồ về 0 và chờ phiên sau"),
    ("Đánh dấu bug", "Ghi thời điểm vừa gặp bug vào log"),
    ("Theo dõi game", "Bấm khi đang ở trong game để chọn game đó"),
    ("Khóa overlay", "Bật/tắt click xuyên qua overlay"),
    ("Bật / tắt overlay", "Hiện hoặc ẩn overlay"),
];

pub fn main() {
    if !ipc::single_instance("Manager") {
        return;
    }
    let (Some(dir), Some(state)) = (core::data_dir(), ipc::state()) else {
        return core::message_box("Không mở được dữ liệu của FPSense.", wm::MB_ICONERROR);
    };
    let icon = eframe::icon_data::from_png_bytes(ICON).unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title(ipc::manager_title())
            .with_icon(icon)
            .with_decorations(false)
            .with_transparent(true)
            .with_inner_size([960.0, 680.0])
            .with_min_inner_size([780.0, 520.0]),
        centered: true,
        ..Default::default()
    };
    let r = eframe::run_native("fpsense", options, Box::new(move |cc| Ok(Box::new(Manager::new(&cc.egui_ctx, dir, state)))));
    if let Err(e) = r {
        core::message_box(
            &format!("Không mở được cửa sổ quản lý: {e}\n\nTimer và phần ghi lỗi vẫn chạy, điều khiển bằng icon ở khay hệ thống."),
            wm::MB_ICONERROR,
        );
    }
}

struct Manager {
    dir: PathBuf,
    state: &'static State,
    cfg: Config,
    revision: u32,
    tab: usize,
    history: History,
    scanned: Option<Instant>,
    selected: Option<PathBuf>,
    only_problems: bool,
    confirm_delete: Option<PathBuf>,
    /// Hotkey being recorded, and what went wrong with the last attempt.
    recording: Option<usize>,
    key_error: Option<String>,
    game: Option<String>,
    picking: bool,
    search: String,
    programs: Vec<Program>,
    programs_at: Option<Instant>,
    /// Session shown in the charts; `None` follows the running one.
    charted: Option<PathBuf>,
    rows: Option<(PathBuf, u64, Vec<Row>)>,
    only_recent: bool,
    /// Time under the pointer, shared by all charts.
    hover_at: Option<f32>,
    core_missing: Option<Instant>,
    dumps_off: bool,
    preview: Option<(View, TextureHandle)>,
    digits: Option<(String, TextureHandle)>,
    icon: Option<TextureHandle>,
    system: Vec<(&'static str, String)>,
    copied: Option<Instant>,
    update: Updater,
    /// The banner about a new version was closed.
    update_later: bool,
    /// Whether the blurred backdrop was requested, and whether Windows provides it.
    glass: Option<(bool, bool)>,
    hwnd: HWND,
}

impl Manager {
    fn new(ctx: &Context, dir: PathBuf, state: &'static State) -> Self {
        style(ctx);
        Manager {
            cfg: Config::load(&dir),
            state,
            revision: state.revision.load(Relaxed),
            tab: 0,
            history: History::default(),
            scanned: None,
            selected: None,
            only_problems: false,
            confirm_delete: None,
            recording: None,
            key_error: None,
            game: ipc::chosen_game(&dir),
            picking: false,
            search: String::new(),
            programs: Vec::new(),
            programs_at: None,
            charted: None,
            rows: None,
            only_recent: false,
            hover_at: None,
            dir,
            core_missing: None,
            dumps_off: core::dumps_disabled(),
            preview: None,
            digits: None,
            icon: None,
            system: Vec::new(),
            copied: None,
            update: Updater::new(),
            update_later: false,
            glass: None,
            hwnd: std::ptr::null_mut(),
        }
    }

    fn set(&mut self, key: Key, value: i32) {
        self.cfg.set(key, value);
        ipc::set(key, value);
    }

    /// Picks up changes made elsewhere: hotkeys, dragging the overlay, the tray menu.
    fn sync(&mut self, ctx: &Context) {
        let rev = self.state.revision.load(Relaxed);
        if rev != self.revision && !ctx.input(|i| i.pointer.any_down()) {
            self.revision = rev;
            self.cfg = Config::load(&self.dir);
            self.game = ipc::chosen_game(&self.dir);
        }
        if let Some(t) = self.state.goto_tab.swap(0, Relaxed).checked_sub(1) {
            self.tab = (t as usize).min(TABS.len() - 1);
        }
        if self.state.quit.load(Relaxed) != 0 {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if self.cfg.on(Key::CheckUpdates) {
            self.update.check_daily();
        }
        if ipc::core_window().is_null() {
            self.core_missing.get_or_insert_with(Instant::now);
        } else {
            self.core_missing = None;
        }
        if self.scanned.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            self.scanned = Some(Instant::now());
            self.history.refresh(&self.dir);
        }
    }

    /// Has Windows draw a blurred backdrop and round the corners. Returns whether it is there;
    /// before Windows 11 22H2 it is not, and the window has to be opaque.
    fn glass(&mut self) -> bool {
        use windows_sys::Win32::Graphics::Dwm::*;
        let want = self.cfg.on(Key::Glass);
        if self.hwnd.is_null() {
            self.hwnd = unsafe { wm::FindWindowW(std::ptr::null(), util::wide(&ipc::manager_title()).as_ptr()) };
        }
        let hwnd = self.hwnd;
        if hwnd.is_null() {
            return false; // not created yet
        }
        // With this style the frame below the content has buttons of its own. winit puts it back
        // whenever the window changes state.
        unsafe {
            let style = wm::GetWindowLongPtrW(hwnd, wm::GWL_STYLE);
            if style & wm::WS_SYSMENU as isize != 0 {
                wm::SetWindowLongPtrW(hwnd, wm::GWL_STYLE, style & !(wm::WS_SYSMENU as isize));
            }
        }
        if let Some((asked, works)) = self.glass
            && asked == want
        {
            return works;
        }
        let set = |what: DWMWINDOWATTRIBUTE, value: i32| unsafe { DwmSetWindowAttribute(hwnd, what as _, &value as *const i32 as _, 4) } == 0;
        set(DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
        set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND);
        // The backdrop is part of the window frame, so that has to reach under the whole content.
        let all = if want { -1 } else { 0 };
        let margins = windows_sys::Win32::UI::Controls::MARGINS { cxLeftWidth: all, cxRightWidth: all, cyTopHeight: all, cyBottomHeight: all };
        // winit's way of making windows transparent, which would leave the backdrop out.
        let no_blur = DWM_BLURBEHIND { dwFlags: DWM_BB_ENABLE, fEnable: 0, hRgnBlur: std::ptr::null_mut(), fTransitionOnMaximized: 0 };
        unsafe {
            DwmExtendFrameIntoClientArea(hwnd, &margins);
            DwmEnableBlurBehindWindow(hwnd, &no_blur);
        }
        let works = set(DWMWA_SYSTEMBACKDROP_TYPE, if want { DWMSBT_TRANSIENTWINDOW } else { DWMSBT_NONE }) && want;
        self.glass = Some((want, works));
        works
    }

    fn icon(&mut self, ctx: &Context) -> TextureHandle {
        let load = || {
            let i = eframe::icon_data::from_png_bytes(ICON).unwrap_or_default();
            let image = ColorImage::from_rgba_unmultiplied([i.width as usize, i.height as usize], &i.rgba);
            ctx.load_texture("icon", image, TextureOptions { mipmap_mode: Some(TextureFilter::Linear), ..TextureOptions::LINEAR })
        };
        self.icon.get_or_insert_with(load).clone()
    }

    fn toggle_row(&mut self, ui: &mut Ui, key: Key, title: &str, hint: &str) {
        let on = self.cfg.on(key);
        if setting_row(ui, title, hint, |ui| toggle(ui, on, title)).clicked() {
            self.set(key, !on as i32);
        }
    }
}

impl eframe::App for Manager {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.sync(&ctx);
        // Without the backdrop nothing would be behind the translucent colours. With it, text has
        // to stay readable even over a white wallpaper.
        let glass = self.glass();
        let (side, main) = if glass { (SIDE.gamma_multiply(0.80), BG.gamma_multiply(0.90)) } else { (SIDE, BG) };
        let (resizing, whole) = (resize_edges(&ctx), ctx.content_rect());
        title_bar(ui, Rect::from_min_size(whole.min, vec2(whole.width(), TITLE_H)), resizing);
        let frame = Frame::new().fill(side).inner_margin(Margin { left: 12, right: 12, top: 0, bottom: 14 });
        Panel::left("nav").exact_size(212.0).resizable(false).show_separator_line(false).frame(frame).show(ui, |ui| self.nav(ui));
        let frame = Frame::new().fill(main).inner_margin(Margin { left: 28, right: 20, top: TITLE_H as i8, bottom: 14 });
        CentralPanel::default().frame(frame).show(ui, |ui| {
            if self.core_missing.is_some_and(|t| t.elapsed() > Duration::from_secs(2)) {
                banner(ui, ALERT, "Phần ghi lỗi đã dừng", "Timer và theo dõi lỗi không còn chạy.", |ui| {
                    if ui.button("Chạy lại").clicked() {
                        if let Ok(exe) = std::env::current_exe() {
                            let _ = std::process::Command::new(exe).spawn();
                        }
                        self.core_missing = Some(Instant::now());
                    }
                });
            }
            if self.tab == ipc::TAB_HISTORY as usize {
                return self.history_tab(ui);
            }
            ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match self.tab {
                0 => self.overview(ui),
                1 => self.performance(ui),
                2 => self.overlay(ui),
                3 => self.hotkeys(ui),
                4 => self.monitoring(ui),
                6 => self.settings(ui),
                _ => self.about(ui),
            });
        });
        self.delete_dialog(&ctx);
        self.game_dialog(&ctx);
        ctx.request_repaint_after(Duration::from_millis(if self.tab == 0 { 200 } else { 500 }));
    }

    fn clear_color(&self, _: &Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if !self.cfg.on(Key::KeepInTray) {
            ipc::command(ipc::QUIT);
        }
    }
}

// ---- tabs -------------------------------------------------------------------------------------

impl Manager {
    fn nav(&mut self, ui: &mut Ui) {
        window_buttons(ui);
        ui.add_space(14.0);
        let icon = self.icon(ui.ctx());
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.add(Image::new((icon.id(), Vec2::splat(38.0))));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(RichText::new("FPSense").size(17.0).family(bold()));
                ui.label(RichText::new(concat!("Phiên bản ", env!("CARGO_PKG_VERSION"))).size(12.0).color(MUTED));
            });
        });
        ui.add_space(14.0);
        ui.spacing_mut().item_spacing.y = 3.0;
        for (i, name) in TABS.iter().enumerate() {
            let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
            r.widget_info(|| WidgetInfo::selected(Role::Button, true, self.tab == i, *name));
            let active = self.tab == i;
            if active || r.hovered() || r.has_focus() {
                ui.painter().rect_filled(rect, 8.0, if active { ACTIVE } else { CARD });
            }
            let color = if active { TEXT } else { MUTED };
            let icon = if active { ACCENT } else { MUTED };
            ui.painter().text(rect.left_center() + vec2(20.0, 0.0), Align2::CENTER_CENTER, TAB_ICONS[i], FontId::new(15.0, icons()), icon);
            ui.painter().text(rect.left_center() + vec2(38.0, 0.0), Align2::LEFT_CENTER, name, FontId::proportional(14.5), color);
            if r.clicked() {
                self.tab = i;
            }
        }
        ui.with_layout(egui::Layout::bottom_up(Align::Min), |ui| {
            let (color, text) = match () {
                _ if self.core_missing.is_some() => (ALERT, "Không ghi lỗi"),
                _ if self.state.log_failed.load(Relaxed) != 0 => (ALERT, "Không ghi được log"),
                _ => (ACCENT, "Đang theo dõi lỗi"),
            };
            status(ui, color, text);
            let on = self.cfg.on(Key::Overlay);
            status(ui, if on { ACCENT } else { MUTED }, if on { "Overlay đang bật" } else { "Overlay đang tắt" });
        });
    }

    fn overview(&mut self, ui: &mut Ui) {
        heading(ui, "Tổng quan", "Bật overlay khi bắt đầu test, lỗi sẽ được ghi tự động.");
        let s = self.state;
        let crash = s.crash.load(Relaxed);
        if crash != 0 {
            let title = if crash == 1 { "Lần chạy trước kết thúc bằng màn hình xanh" } else { "Lần chạy trước máy bị tắt đột ngột" };
            banner(ui, ALERT, title, "Nguyên nhân đã được ghi vào log của phiên đó.", |ui| {
                if ui.button("Xem log").clicked() {
                    let hit = self.history.entries.iter().find(|e| matches!(e.outcome, Outcome::Bsod | Outcome::PowerLoss));
                    self.selected = hit.map(|e| e.path.clone());
                    self.tab = ipc::TAB_HISTORY as usize;
                }
                if ui.button("Bỏ qua").clicked() {
                    ipc::command(ipc::DISMISS_CRASH);
                }
            });
        }
        let covered = s.covered.load(Relaxed);
        if covered != 0 {
            let name = util::process_name(covered).unwrap_or("Game vừa chạy".into());
            let title = format!("{name} dùng fullscreen độc quyền");
            banner(ui, AMBER, &title, "Overlay bị che. Đổi game sang Borderless, hoặc hiện qua RTSS.", |ui| {
                if ui.button("Bỏ qua").clicked() {
                    ipc::command(ipc::DISMISS_COVERED);
                }
                if !self.cfg.on(Key::Rtss) && ui.button("Cài đặt RTSS").clicked() {
                    self.tab = 2;
                }
            });
        }
        if let Step::Available(r) = self.update.step()
            && !self.update_later
        {
            banner(ui, ACCENT, &format!("Đã có FPSense {}", r.version), concat!("Bạn đang dùng bản ", env!("CARGO_PKG_VERSION"), "."), |ui| {
                if ui.button("Cập nhật").clicked() {
                    self.update.download(r);
                    self.tab = TAB_ABOUT;
                }
                if ui.button("Để sau").clicked() {
                    self.update_later = true;
                }
            });
        }
        let on = self.cfg.on(Key::Overlay);
        card(ui, |ui| {
            let hint = if on { "Đang hiện trên màn hình" } else { "Bật để hiện đồng hồ đè lên game" };
            if setting_row(ui, "Overlay", hint, |ui| toggle(ui, on, "Overlay")).clicked() {
                self.set(Key::Overlay, !on as i32);
            }
        });

        self.game_card(ui);

        let started = s.started.load(Relaxed);
        let paused = s.paused.load(Relaxed) != 0;
        let closed = s.game.load(Relaxed) == ipc::GAME_CLOSED;
        card(ui, |ui| {
            let (color, text) = match () {
                _ if started == 0 => (MUTED, "Chưa bắt đầu".to_string()),
                _ if paused && closed => (AMBER, format!("Game đã đóng, bắt đầu lúc {}", util::hms(started))),
                _ if paused => (AMBER, format!("Tạm dừng, bắt đầu lúc {}", util::hms(started))),
                _ => (ACCENT, format!("Đang chạy, bắt đầu lúc {}", util::hms(started))),
            };
            status(ui, color, &text);
            ui.add_space(6.0);
            let time = util::elapsed(s.elapsed.load(Relaxed));

            self.pixel_text(ui, &time, 4.0, if started == 0 || paused { MUTED } else { TEXT });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let label = if started == 0 { "Bắt đầu" } else if paused { "Tiếp tục" } else { "Tạm dừng" };
                if ui.add(primary(label)).clicked() {
                    ipc::command(ipc::PAUSE);
                }
                if ui.add_enabled(started != 0, Button::new("Reset")).on_hover_text("Đóng phiên này và mở phiên mới").clicked() {
                    ipc::command(ipc::RESET);
                }
                if ui.add_enabled(started != 0, Button::new("Kết thúc phiên")).on_hover_text("Đóng file log và chờ phiên sau").clicked() {
                    ipc::command(ipc::END);
                }
                if ui.button("Đánh dấu bug").clicked() {
                    ipc::command(ipc::MARK);
                }
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    let errors = s.errors.load(Relaxed);
                    ui.label(RichText::new(format!("{errors} lỗi")).color(if errors > 0 { ALERT } else { MUTED }));
                    ui.add_space(10.0);
                    ui.label(RichText::new(format!("{} đánh dấu", s.marks.load(Relaxed))).color(MUTED));
                });
            });
        });

        let last = self.history.entries.iter().find(|e| e.outcome != Outcome::Running).filter(|_| started == 0);
        if let Some((path, title, hint)) = last.map(|e| (e.path.clone(), format!("Phiên trước: {}", e.duration), format!("{}, {} lỗi, {} đánh dấu", e.title, e.errors, e.marks))) {
            card(ui, |ui| {
                if setting_row(ui, &title, &hint, |ui| ui.button("Xem log")).clicked() {
                    self.selected = Some(path);
                    self.only_problems = false;
                    self.tab = ipc::TAB_HISTORY as usize;
                }
            });
        }

        if self.cfg.on(Key::Metrics) {
            card(ui, |ui| {
                let sample = s.sample();
                ui.columns(5, |c| {
                    let gb = |v: f32| format!("{:.1} GB", v / 1024.0);
                    stat(&mut c[0], "FPS", sample.fps.map(|v| format!("{v:.0}")));
                    stat(&mut c[1], "CPU", sample.cpu.map(|v| format!("{v:.0}%")));
                    stat(&mut c[2], "RAM", sample.ram_mb.map(gb));
                    stat(&mut c[3], "GPU", sample.gpu.map(|v| format!("{v:.0}%")));
                    stat(&mut c[4], "Nhiệt độ GPU", sample.gpu_temp.map(|v| format!("{v:.0}°C")));
                });
            });
        }

        section(ui, "Nhật ký phiên này");
        card(ui, |ui| {
            let lines = self.history.entries.iter().find(|e| e.outcome == Outcome::Running).map_or(&[][..], |e| &e.lines);
            if lines.is_empty() {
                ui.label(RichText::new("Chưa có gì được ghi.").color(MUTED));
            }
            for l in lines.iter().rev().take(8) {
                log_line(ui, l);
            }
        });
    }

    fn overlay(&mut self, ui: &mut Ui) {
        heading(ui, "Overlay", "Mọi thay đổi áp dụng ngay lên overlay đang hiện.");
        self.preview(ui);
        card(ui, |ui| {
            self.toggle_row(ui, Key::Overlay, "Hiện overlay", "Fullscreen độc quyền có thể che overlay, app sẽ báo khi gặp");
            self.toggle_row(ui, Key::Locked, "Khóa, click xuyên qua", "Overlay không nhận chuột, không kéo được");
            let hint = match self.state.rtss.load(Relaxed) {
                ipc::RTSS_SHOWN => "Đã gửi sang RTSS, hiện được cả khi fullscreen độc quyền",
                ipc::RTSS_NOT_RUNNING => "Chưa thấy RTSS. Hãy mở RivaTuner Statistics Server.",
                ipc::RTSS_UNUSABLE => "RTSS đang chạy nhưng không nhận chữ từ app",
                _ => "Cho fullscreen độc quyền. Cần cài RTSS, anti-cheat có thể chặn.",
            };
            self.toggle_row(ui, Key::Rtss, "Hiện qua RTSS", hint);
        });

        section(ui, "Giao diện");
        card(ui, |ui| {
            setting_row(ui, "Theme", "", |ui| {
                // The row is laid out right to left.
                for (i, t) in THEMES.iter().enumerate().rev() {
                    let (rect, r) = ui.allocate_exact_size(vec2(40.0, 26.0), Sense::click());
                    let selected = self.cfg.get(Key::Theme) == i as i32;
                    let ring = if selected { ACCENT } else if r.hovered() || r.has_focus() { MUTED } else { LINE };
                    ui.painter().rect(rect, 5.0, rgb(t.bg), Stroke::new(if selected { 2.0 } else { 1.0 }, ring), StrokeKind::Inside);
                    ui.painter().rect_filled(Rect::from_min_size(rect.min + vec2(8.0, 7.0), vec2(3.0, 12.0)), 1.0, rgb(t.accent));
                    ui.painter().rect_filled(Rect::from_min_size(rect.min + vec2(15.0, 11.0), vec2(16.0, 4.0)), 1.0, rgb(t.value));
                    r.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, selected, t.name));
                    if r.on_hover_text(t.name).clicked() {
                        self.set(Key::Theme, i as i32);
                    }
                }
            });
            setting_row(ui, "Bố cục", "", |ui| {
                for (i, (_, name)) in LAYOUTS.iter().enumerate().rev() {
                    if ui.selectable_label(self.cfg.get(Key::Layout) == i as i32, *name).clicked() {
                        self.set(Key::Layout, i as i32);
                    }
                }
            });
            for (key, title, range) in [(Key::Scale, "Kích thước", 50..=400), (Key::Opacity, "Độ đậm nền", 10..=100)] {
                setting_row(ui, title, "", |ui| {
                    let mut v = self.cfg.get(key);
                    if ui.add(Slider::new(&mut v, range).step_by(5.0).suffix("%")).changed() {
                        self.set(key, v);
                    }
                });
            }
        });

        section(ui, "Biểu đồ");
        card(ui, |ui| {
            let hint = match () {
                _ if !self.cfg.on(Key::Metrics) => "Cần bật Đo hiệu năng ở tab Hiệu năng",
                _ if self.cfg.get(Key::Layout) == 2 => "Bố cục Gọn không hiện biểu đồ",
                _ => "60 giây gần nhất, nằm ngang dưới các ô",
            };
            self.toggle_row(ui, Key::Graph, "Biểu đồ trên overlay", hint);
            let hint = if self.cfg.on(Key::Fps) { "" } else { "FPS cần bật đo ở tab Hiệu năng" };
            let kinds = [(Key::GraphFps, "FPS"), (Key::GraphCpu, "CPU"), (Key::GraphRam, "RAM"), (Key::GraphGpu, "GPU"), (Key::GraphTemp, "Nhiệt độ GPU")];
            setting_row(ui, "Hiện biểu đồ", hint, |ui| {
                for (key, name) in kinds.iter().rev() {
                    let on = self.cfg.on(*key);
                    if ui.add_enabled(self.cfg.on(Key::Graph), Button::selectable(on, *name)).clicked() {
                        self.set(*key, !on as i32);
                    }
                }
            });
        });

        section(ui, "Thông tin hiển thị");
        card(ui, |ui| {
            self.toggle_row(ui, Key::ShowStarted, "Giờ bắt đầu", "");
            self.toggle_row(ui, Key::ShowMarks, "Số lần đánh dấu bug", "Hiện khi đã đánh dấu ít nhất một lần");
            self.toggle_row(ui, Key::ShowErrors, "Số lỗi", "Hiện khi có lỗi");
            self.toggle_row(ui, Key::ShowFps, "FPS", "Cần bật đo FPS ở tab Hiệu năng");
            self.toggle_row(ui, Key::ShowCpu, "CPU", "");
            self.toggle_row(ui, Key::ShowRam, "RAM", "");
            self.toggle_row(ui, Key::ShowGpu, "GPU", "");
            self.toggle_row(ui, Key::ShowTemp, "Nhiệt độ GPU", "Chuyển đỏ từ 87°C");
            self.toggle_row(ui, Key::Pulse, "Nháy đỏ khi có lỗi mới", "");
            self.toggle_row(ui, Key::HoverBar, "Thanh nút khi rê chuột", "Chỉ hiện khi overlay không bị khóa");
        });
        if ui.button("Đưa overlay về góc trên bên trái").clicked() {
            self.set(Key::X, 40);
            self.set(Key::Y, 40);
        }
    }

    fn hotkeys(&mut self, ui: &mut Ui) {
        heading(ui, "Phím tắt", "Dùng được cả khi đang ở trong game.");
        if let Some(i) = self.recording {
            ipc::suspend_hotkeys();
            ui.ctx().request_repaint_after(Duration::from_millis(200));
            if let Some(result) = ui.input(|input| pressed_hotkey(input)) {
                self.finish_recording(i, result);
            }
        }
        card(ui, |ui| {
            for (i, (title, hint)) in HOTKEY_NAMES.iter().enumerate() {
                let want = self.cfg.get(HOTKEYS[i]);
                let got = self.state.hotkeys[i].load(Relaxed);
                setting_row(ui, title, hint, |ui| {
                    let recording = self.recording == Some(i);
                    if ui.add_enabled(want != 0 && !recording, Button::new("Tắt")).clicked() {
                        self.set(HOTKEYS[i], 0);
                    }
                    let shown = if got != 0 { got } else { want };
                    let text = if recording { "Nhấn tổ hợp phím...".into() } else { hotkey_name(shown) };
                    let b = Button::new(RichText::new(text).color(if recording { AMBER } else { TEXT })).min_size(vec2(170.0, 30.0));
                    if ui.add(b).on_hover_text("Bấm để đổi").clicked() {
                        self.recording = if recording { None } else { Some(i) };
                        self.key_error = None;
                    }
                    if !recording && self.recording.is_none() && want != 0 && got != want {
                        let note = if got == 0 { "Bị app khác chiếm" } else { "Đã tự thêm Shift" };
                        let r = ui.label(RichText::new(note).size(12.5).color(if got == 0 { ALERT } else { AMBER }));
                        r.on_hover_text(format!("{} đang bị app khác sử dụng", hotkey_name(want)));
                    }
                });
            }
        });
        if let Some(e) = &self.key_error {
            ui.label(RichText::new(e).color(ALERT));
        } else if self.recording.is_some() {
            ui.label(RichText::new("Dùng Ctrl, Alt hoặc Shift kèm một chữ, số hoặc F1 đến F12. Nhấn Esc để hủy.").color(MUTED));
        }
        if ui.button("Khôi phục phím mặc định").clicked() {
            self.recording = None;
            for k in HOTKEYS {
                self.set(k, Config::default().get(k));
            }
        }
    }

    fn finish_recording(&mut self, i: usize, result: Result<i32, &str>) {
        match result {
            Ok(0) => self.recording = None,
            Ok(k) => {
                if let Some(other) = HOTKEYS.iter().position(|h| *h != HOTKEYS[i] && self.cfg.get(*h) == k) {
                    self.key_error = Some(format!("{} đang dùng cho \"{}\". Chọn tổ hợp khác.", hotkey_name(k), HOTKEY_NAMES[other].0));
                    return;
                }
                self.set(HOTKEYS[i], k);
                self.recording = None;
                self.key_error = None;
            }
            Err(e) => self.key_error = Some(e.into()),
        }
    }

    fn monitoring(&mut self, ui: &mut Ui) {
        heading(ui, "Theo dõi lỗi", "Lấy từ Event Log của Windows, không can thiệp vào game.");
        card(ui, |ui| {
            self.toggle_row(ui, Key::MonApp, "Game và ứng dụng", "Crash, treo, lỗi .NET");
            self.toggle_row(ui, Key::MonGpu, "Card đồ họa", "Driver bị reset hoặc treo (TDR)");
            self.toggle_row(ui, Key::MonHardware, "Phần cứng", "Lỗi CPU, RAM, PCIe (WHEA)");
            self.toggle_row(ui, Key::MonDisk, "Ổ đĩa", "Lỗi đọc ghi, hệ thống file");
            self.toggle_row(ui, Key::MonMemory, "Hết bộ nhớ", "Windows cạn RAM ảo");
        });

        section(ui, "Màn hình xanh và tắt đột ngột");
        card(ui, |ui| {
            setting_row(ui, "Phân tích sau khi máy sập", "Tự chạy khi mở app lần kế tiếp", |ui| ui.label(RichText::new("Luôn bật").color(ACCENT)));
            let dump = if self.dumps_off { ("Đang tắt", ALERT) } else { ("Đang bật", ACCENT) };
            setting_row(ui, "Windows ghi crash dump", "Cần bật để có file phân tích BSoD", |ui| ui.label(RichText::new(dump.0).color(dump.1)));
            setting_row(ui, "Minidump", "Copy file dump của Windows vào thư mục log", |ui| {
                if ui.button("Lấy minidump (admin)").clicked()
                    && let Ok(exe) = std::env::current_exe()
                {
                    core::shell("runas", &exe.to_string_lossy(), Some(&format!("--collect-dumps \"{}\"", self.dir.display())));
                }
            });
            self.toggle_row(ui, Key::RecordForeground, "Ghi tên cửa sổ đang mở", "Để biết máy sập khi đang chạy game nào");
        });

    }

    fn history_tab(&mut self, ui: &mut Ui) {
        heading(ui, "Lịch sử", "Mỗi phiên là một file log.");
        ui.horizontal(|ui| {
            if toggle(ui, self.only_problems, "Chỉ phiên có lỗi").clicked() {
                self.only_problems = !self.only_problems;
            }
            ui.label("Chỉ phiên có lỗi");
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Mở thư mục log").clicked() {
                    core::shell("open", &self.dir.to_string_lossy(), None);
                }
            });
        });
        ui.add_space(8.0);
        let shown: Vec<&Entry> = self
            .history
            .entries
            .iter()
            // The log that waits for the next session is of interest once it holds an error.
            .filter(|e| e.outcome != Outcome::Running || e.errors > 0 || self.state.started.load(Relaxed) != 0)
            .filter(|e| !self.only_problems || e.errors > 0 || !matches!(e.outcome, Outcome::Clean | Outcome::Running))
            .collect();
        if shown.is_empty() {
            ui.label(RichText::new("Không có phiên nào.").color(MUTED));
            return;
        }
        let current = shown.iter().find(|e| Some(&e.path) == self.selected.as_ref()).copied().unwrap_or(shown[0]);
        let mut select = None;
        let mut delete = None;
        let mut charts = None;
        let height = ui.available_height();
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(250.0, height), egui::Layout::top_down(Align::Min), |ui| {
                ScrollArea::vertical().id_salt("list").auto_shrink(false).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for e in &shown {
                        if session_item(ui, e, std::ptr::eq(*e, current)) {
                            select = Some(e.path.clone());
                        }
                    }
                });
            });
            ui.add_space(6.0);
            ui.allocate_ui_with_layout(vec2(ui.available_width(), height), egui::Layout::top_down(Align::Min), |ui| {
                Frame::new().fill(CARD).stroke(Stroke::new(1.0, white(16))).corner_radius(12).inner_margin(14).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&current.title).strong());
                    if current.measured && ui.button("Biểu đồ").clicked() {
                        charts = Some(current.path.clone());
                    }
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if ui.add_enabled(current.outcome != Outcome::Running, Button::new("Xóa")).clicked() {
                                delete = Some(current.path.clone());
                            }
                            if ui.button("Copy").on_hover_text("Copy toàn bộ log").clicked() {
                                ui.ctx().copy_text(current.lines.join("\n"));
                            }
                        });
                    });
                    ui.add_space(6.0);
                    ScrollArea::vertical().id_salt(&current.path).auto_shrink(false).show(ui, |ui| {
                        for l in &current.lines {
                            log_line(ui, l);
                        }
                    });
                });
            });
        });
        if select.is_some() {
            self.selected = select;
        }
        if charts.is_some() {
            self.charted = charts;
            self.tab = ipc::TAB_PERF as usize;
        }
        if delete.is_some() {
            self.confirm_delete = delete;
        }
    }

    fn delete_dialog(&mut self, ctx: &Context) {
        let Some(path) = self.confirm_delete.clone() else { return };
        let r = Modal::new(Id::unique("delete")).frame(dialog(ctx)).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.add_space(4.0);
            ui.label(RichText::new("Xóa log này?").size(17.0).strong());
            ui.label(RichText::new(path.file_name().unwrap_or_default().to_string_lossy()).color(MUTED));
            ui.label("File sẽ được chuyển vào Thùng rác.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Xóa log").clicked() {
                    let csv = path.with_extension("csv");
                    if !recycle(&path) || (csv.exists() && !recycle(&csv)) {
                        core::message_box("Không xóa được file log.", wm::MB_ICONERROR);
                    }
                    self.confirm_delete = None;
                    self.scanned = None;
                }
                if ui.button("Hủy").clicked() {
                    self.confirm_delete = None;
                }
            });
        });
        if r.should_close() {
            self.confirm_delete = None;
        }
    }

    fn settings(&mut self, ui: &mut Ui) {
        heading(ui, "Cài đặt", "");
        card(ui, |ui| {
            self.toggle_row(ui, Key::Autostart, "Khởi động cùng Windows", "Chạy ở khay, tự phân tích nếu lần trước máy bị sập");
            self.toggle_row(ui, Key::KeepInTray, "Đóng cửa sổ thì vẫn chạy ở khay", "Tắt mục này thì đóng cửa sổ là thoát hẳn");
        });
        section(ui, "Giao diện");
        card(ui, |ui| {
            let hint = match self.glass {
                Some((true, false)) => "Cần Windows 11 22H2 trở lên",
                _ => "Nhìn xuyên qua cửa sổ này, tắt nếu khó đọc",
            };
            self.toggle_row(ui, Key::Glass, "Nền kính mờ", hint);
        });
        section(ui, "Khi có lỗi mới");
        card(ui, |ui| {
            self.toggle_row(ui, Key::Notify, "Hiện thông báo của Windows", "Tối đa 10 giây một lần");
            self.toggle_row(ui, Key::Sound, "Phát âm thanh", "");
        });
        section(ui, "Dữ liệu");
        card(ui, |ui| {
            let path = self.dir.to_string_lossy().into_owned();
            setting_row(ui, "Thư mục log", &path, |ui| {
                if ui.button("Mở").clicked() {
                    core::shell("open", &path, None);
                }
            });
        });
        if ui.button("Thoát hẳn FPSense").on_hover_text("Tắt cả overlay và phần ghi lỗi").clicked() {
            ipc::command(ipc::QUIT);
        }
    }

    fn about(&mut self, ui: &mut Ui) {
        let icon = self.icon(ui.ctx());
        if self.system.is_empty() {
            self.system = util::system_info();
        }
        ui.vertical_centered(|ui| {
            ui.add_space(6.0);
            ui.add(Image::new((icon.id(), Vec2::splat(112.0))));
            ui.add_space(4.0);
            ui.label(RichText::new("FPSense").size(30.0).family(bold()));
            ui.label(RichText::new("Đồng hồ, overlay hiệu năng và hộp đen cho người test game").size(15.0));
            ui.label(RichText::new(concat!("Phiên bản ", env!("CARGO_PKG_VERSION"))).size(13.0).color(MUTED));
        });
        ui.add_space(8.0);
        let copied = self.copied.is_some_and(|t| t.elapsed() < Duration::from_secs(2));
        centered_row(ui, "about-actions", |ui| {
            if ui.add(primary("Mã nguồn trên GitHub")).on_hover_text(REPO).clicked() {
                core::shell("open", REPO, None);
            }
            if ui.button("Báo lỗi").on_hover_text(format!("{REPO}/issues")).clicked() {
                core::shell("open", &format!("{REPO}/issues"), None);
            }
            if ui.button(if copied { "Đã copy" } else { "Copy thông tin máy" }).on_hover_text("Để dán vào báo lỗi").clicked() {
                let lines = self.system.iter().map(|(k, v)| format!("{k}: {v}"));
                let text: Vec<String> = std::iter::once(concat!("FPSense ", env!("CARGO_PKG_VERSION")).to_string()).chain(lines).collect();
                ui.ctx().copy_text(text.join("\n"));
                self.copied = Some(Instant::now());
            }
        });

        section(ui, "Cập nhật");
        self.update_card(ui);

        section(ui, "Vì sao tên là FPSense");
        card(ui, |ui| {
            let text = "FPS và sense: cảm nhận được game đang chạy ra sao. App đo mỗi giây và ghi xuống ổ đĩa, nên cả khi máy sập bạn vẫn biết chuyện xảy ra lúc nào, đang chạy game gì và máy nóng tới đâu.";
            ui.add(Label::new(text).wrap());
        });

        section(ui, "Tính năng chính");
        card(ui, |ui| {
            for (icon, title, text) in [
                (TAB_ICONS[2], "Overlay trên game", "Thời gian chơi, FPS, CPU, RAM, GPU và biểu đồ 60 giây gần nhất"),
                (TAB_ICONS[4], "Hộp đen", "Ghi crash, lỗi driver, và tìm nguyên nhân màn hình xanh sau khi khởi động lại"),
                (TAB_ICONS[1], "Hiệu năng từng phiên", "Biểu đồ, 1% low và file CSV cho mỗi lần test"),
            ] {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
                    ui.painter().rect_filled(rect, 9.0, ACCENT.gamma_multiply(0.16));
                    ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon, FontId::new(17.0, icons()), ACCENT);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(title);
                        ui.add(Label::new(RichText::new(text).size(12.5).color(MUTED)).truncate());
                    });
                });
            }
        });

        section(ui, "Quyền riêng tư");
        card(ui, |ui| {
            let text = "Log và số liệu chỉ nằm trên máy bạn. App chỉ kết nối tới GitHub để tìm và tải bản mới, không gửi log hay số liệu đi đâu và không can thiệp vào game.";
            ui.add(Label::new(text).wrap());
        });

        section(ui, "Máy này");
        card(ui, |ui| self.system.iter().for_each(|(k, v)| fact(ui, k, v)));

        section(ui, "Mã nguồn mở");
        card(ui, |ui| {
            fact(ui, "FPSense", concat!("Giấy phép ", env!("CARGO_PKG_LICENSE"), ", tự do dùng, sửa và chia sẻ"));
            fact(ui, "egui, eframe", "Giao diện cửa sổ, giấy phép MIT hoặc Apache 2.0");
            fact(ui, "windows-sys", "Gọi API của Windows, giấy phép MIT hoặc Apache 2.0");
            fact(ui, "Rust", "Ngôn ngữ và thư viện chuẩn, giấy phép MIT hoặc Apache 2.0");
        });
    }

    fn update_card(&mut self, ui: &mut Ui) {
        const NOW: &str = concat!("Đang dùng bản ", env!("CARGO_PKG_VERSION"));
        let mb = |bytes: u64| format!("{:.1} MB", bytes as f32 / (1 << 20) as f32);
        card(ui, |ui| {
            match self.update.step() {
                Step::Checking => setting_row(ui, "Đang kiểm tra...", NOW, |ui| drop(ui.spinner())),
                Step::Available(r) => {
                    let hint = format!("{NOW}, bản mới nặng {}", mb(r.size));
                    setting_row(ui, &format!("Đã có bản {}", r.version), &hint, |ui| {
                        if ui.add(primary("Tải bản mới")).clicked() {
                            self.update.download(r);
                        }
                        if ui.button("Có gì mới").clicked() {
                            core::shell("open", &format!("{REPO}/releases/latest"), None);
                        }
                    });
                }
                Step::Downloading(r) => {
                    let hint = format!("{} / {}", mb(self.update.received()), mb(r.size));
                    setting_row(ui, &format!("Đang tải bản {}", r.version), &hint, |ui| drop(ui.spinner()));
                }
                Step::Ready(r) => {
                    // Restarting would cut the session short.
                    let idle = self.state.started.load(Relaxed) == 0;
                    let hint = if idle { "App tự mở lại sau vài giây" } else { "Kết thúc phiên đang chạy trước đã" };
                    setting_row(ui, &format!("Bản {} đã sẵn sàng", r.version), hint, |ui| {
                        if ui.add_enabled(idle, primary("Khởi động lại")).clicked() && self.update.install() {
                            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                        }
                    });
                }
                Step::Failed(e) => setting_row(ui, "Chưa cập nhật được", &e, |ui| {
                    if ui.button("Thử lại").clicked() {
                        self.update.check();
                    }
                    if ui.button("Tải bằng trình duyệt").clicked() {
                        core::shell("open", &format!("{REPO}/releases/latest"), None);
                    }
                }),
                step @ (Step::Idle | Step::Latest) => {
                    let title = if step == Step::Latest { "Bạn đang dùng bản mới nhất" } else { "Chưa kiểm tra" };
                    setting_row(ui, title, NOW, |ui| {
                        if ui.button("Kiểm tra").clicked() {
                            self.update.check();
                        }
                    });
                }
            }
            self.toggle_row(ui, Key::CheckUpdates, "Tự kiểm tra bản mới", "Khi mở cửa sổ này, và mỗi ngày một lần nếu để mở");
        });
    }

    /// The real overlay renderer on a checkerboard, so transparency is visible.
    fn preview(&mut self, ui: &mut Ui) {
        let cell = |label, value: &str, tone| Cell { label, value: value.into(), tone, narrow: false };
        let layout = LAYOUTS[self.cfg.get(Key::Layout) as usize].0;
        let mut cells = vec![cell("Elapsed", "0:12:32", Tone::Normal)];
        if layout != Layout::Compact {
            if self.cfg.on(Key::ShowStarted) {
                cells.push(cell("Started", "13:55:54", Tone::Normal));
            }
            if self.cfg.on(Key::Metrics) {
                let s = Sample { fps: Some(144.0), cpu: Some(37.0), ram_mb: Some(14_540.0), gpu: Some(98.0), gpu_temp: Some(71.0), ..Default::default() };
                cells.extend(core::metric_cells(&s, |k| self.cfg.on(k)));
            }
            if self.cfg.on(Key::ShowMarks) {
                cells.push(cell("Marks", "3", Tone::Normal));
            }
        }
        if self.cfg.on(Key::ShowErrors) {
            cells.push(cell("Errors", "1", Tone::Alert));
        }
        let ppp = ui.ctx().pixels_per_point();
        let graphs = if layout == Layout::Compact || !self.cfg.on(Key::Metrics) {
            Vec::new()
        } else {
            let wave = |i: usize, a: f32, b: f32| (i as f32 * a).sin() * b + (i as f32 * a * 2.7).cos() * b * 0.4;
            let point = |i| Sample {
                fps: Some(if i == 41 { 74.0 } else { 140.0 + wave(i, 0.4, 6.0) }),
                cpu: Some(38.0 + wave(i, 0.3, 12.0)),
                ram_mb: Some(14_300.0 + i as f32 * 4.0),
                gpu: Some(90.0 + wave(i, 0.5, 7.0)),
                gpu_temp: Some(64.0 + i as f32 * 0.12),
                ..Default::default()
            };
            let recent: Vec<Sample> = (0..GRAPH_POINTS).map(point).collect();
            core::graphs(&recent, 32_768.0, |k| self.cfg.on(k))
        };
        let mut view = View {
            cells,
            graphs,
            scale: (self.cfg.get(Key::Scale) as f32 / 100.0).min(1.4) * ppp,
            theme: self.cfg.get(Key::Theme) as usize,
            vertical: layout == Layout::Column,
            opacity: self.cfg.get(Key::Opacity) as u32,
            paused: false,
            bar: Bar::Hidden,
            wide_bar: false,
            hot: None,
            pulse: 0,
        };
        // Shrink to fit; the real overlay is not limited by this window.
        let room = (ui.available_width() - 24.0) * ppp / view.size().0 as f32;
        view.scale *= room.min(1.0);
        if self.preview.as_ref().is_none_or(|(v, _)| *v != view) {
            let (w, h) = view.size();
            let px = view.draw();
            let px = px.iter().map(|p| Color32::from_rgba_premultiplied((p >> 16) as u8, (p >> 8) as u8, *p as u8, (p >> 24) as u8));
            let image = ColorImage::new([w as usize, h as usize], px.collect());
            let tex = ui.ctx().load_texture("preview", image, TextureOptions::NEAREST);
            self.preview = Some((view, tex));
        }
        let Some((_, tex)) = &self.preview else { return };
        let size = tex.resolution_vec2() / ppp;
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), (size.y + 36.0).max(110.0)), Sense::hover());
        let p = ui.painter().with_clip_rect(rect);
        p.rect_filled(rect, 8.0, Color32::from_rgb(0x4A, 0x5D, 0x52));
        for i in 0..(rect.width() / 24.0) as i32 + 1 {
            for j in 0..(rect.height() / 24.0) as i32 + 1 {
                if (i + j) % 2 == 0 {
                    let c = Rect::from_min_size(rect.min + vec2(i as f32, j as f32) * 24.0, Vec2::splat(24.0));
                    p.rect_filled(c, 0.0, Color32::from_rgb(0x5C, 0x73, 0x64));
                }
            }
        }
        let at = rect.center() - size / 2.0;
        let at = pos2((at.x * ppp).round() / ppp, (at.y * ppp).round() / ppp);
        p.image(tex.id(), Rect::from_min_size(at, size), Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
        ui.add_space(12.0);
    }

    /// Large digits in the overlay's own typeface.
    fn pixel_text(&mut self, ui: &mut Ui, text: &str, px: f32, color: Color32) {
        if self.digits.as_ref().is_none_or(|(t, _)| t != text) {
            let (w, h, m) = mask(text);
            let image = ColorImage::new([w, h], m.iter().map(|on| if *on { Color32::WHITE } else { Color32::TRANSPARENT }).collect());
            self.digits = Some((text.into(), ui.ctx().load_texture("digits", image, TextureOptions::NEAREST)));
        }
        let Some((_, tex)) = &self.digits else { return };
        let ppp = ui.ctx().pixels_per_point();
        let px = (px * ppp).round() / ppp;
        // Rows 2-12 hold the glyphs; skip the empty rows around them.
        let uv = Rect::from_min_max(pos2(0.0, 2.0 / 16.0), pos2(1.0, 12.0 / 16.0));
        let (rect, r) = ui.allocate_exact_size(vec2(tex.resolution_vec2().x * px, 10.0 * px), Sense::hover());
        r.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
        let snap = |v: f32| (v * ppp).round() / ppp;
        let rect = Rect::from_min_size(pos2(snap(rect.min.x), snap(rect.min.y)), rect.size());
        ui.painter().image(tex.id(), rect, uv, color);
    }
}

// ---- game and measurements --------------------------------------------------------------------

/// What a chart shows and how several seconds are merged into one point.
struct Chart {
    title: &'static str,
    unit: &'static str,
    get: fn(&Sample) -> Option<f32>,
    /// Keep the lowest value of a bucket instead of the highest: whichever is the bad one.
    lowest: bool,
    /// Fixed axis, or `None` to fit the data from zero.
    range: Option<(f32, f32)>,
}

const CHARTS: [Chart; 5] = [
    Chart { title: "FPS", unit: "", get: |s| s.fps, lowest: true, range: None },
    Chart { title: "GPU", unit: "%", get: |s| s.gpu, lowest: false, range: Some((0.0, 100.0)) },
    Chart { title: "Nhiệt độ GPU", unit: "°C", get: |s| s.gpu_temp, lowest: false, range: Some((20.0, 100.0)) },
    Chart { title: "CPU", unit: "%", get: |s| s.cpu, lowest: false, range: Some((0.0, 100.0)) },
    Chart { title: "RAM", unit: " GB", get: |s| s.ram_mb.map(|v| v / 1024.0), lowest: false, range: None },
];

impl Manager {
    fn game_card(&mut self, ui: &mut Ui) {
        let running = self.state.game.load(Relaxed) == ipc::GAME_RUNNING;
        let game = self.game.clone();
        card(ui, |ui| {
            let (title, hint) = match &game {
                None => ("Chưa chọn game", "Chọn process để đồng hồ hiện thời gian game đã chạy"),
                Some(g) if running => (g.as_str(), "Đang chạy, đồng hồ tính từ lúc game mở"),
                Some(g) => (g.as_str(), "Chưa chạy, sẽ tự nhận khi game mở"),
            };
            setting_row(ui, title, hint, |ui| {
                if game.is_some() && ui.button("Bỏ chọn").clicked() {
                    ipc::attach(0);
                }
                if ui.button(if game.is_some() { "Đổi game" } else { "Chọn game" }).clicked() {
                    self.picking = true;
                    self.search.clear();
                    self.programs_at = None;
                }
            });
            self.toggle_row(ui, Key::EndWithGame, "Kết thúc phiên khi game đóng", "Chờ 10 giây để ghi đủ lỗi, rồi đóng file log");
        });
    }

    fn game_dialog(&mut self, ctx: &Context) {
        if !self.picking {
            return;
        }
        if self.programs_at.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.programs_at = Some(Instant::now());
            self.programs = programs(!self.search.trim().is_empty());
        }
        let r = Modal::new(Id::unique("game")).frame(dialog(ctx)).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.label(RichText::new("Chọn game").size(17.0).strong());
            let edit = TextEdit::singleline(&mut self.search).hint_text("Tìm theo tên, ví dụ gtav").desired_width(f32::INFINITY);
            if ui.add(edit).changed() {
                self.programs_at = None;
            }
            ui.add_space(6.0);
            let wanted = self.search.trim().to_lowercase();
            let hits: Vec<&Program> =
                self.programs.iter().filter(|p| p.name.to_lowercase().contains(&wanted) || p.title.to_lowercase().contains(&wanted)).collect();
            let mut picked = None;
            ScrollArea::vertical().max_height(320.0).auto_shrink([false, true]).show(ui, |ui| {
                if hits.is_empty() {
                    ui.label(RichText::new("Không tìm thấy process nào.").color(MUTED));
                }
                for p in hits {
                    if program_item(ui, p) {
                        picked = Some(p.pid);
                    }
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Hủy").clicked() {
                    self.picking = false;
                }
                ui.label(RichText::new("Gõ để tìm cả process không có cửa sổ").size(12.5).color(MUTED));
            });
            if let Some(pid) = picked {
                ipc::attach(pid);
                self.picking = false;
            }
        });
        if r.should_close() {
            self.picking = false;
        }
    }

    fn performance(&mut self, ui: &mut Ui) {
        heading(ui, "Hiệu năng", "Đo mỗi giây một lần và lưu cùng log của phiên.");
        card(ui, |ui| {
            self.toggle_row(ui, Key::Metrics, "Đo hiệu năng", "CPU, RAM, GPU và nhiệt độ GPU (NVIDIA)");
            let on = self.cfg.on(Key::Fps);
            let error = self.state.fps_error.load(Relaxed);
            let hint = match self.state.fps_status.load(Relaxed) {
                ipc::FPS_ASKING => "Đang chờ bạn đồng ý quyền admin".to_string(),
                ipc::FPS_RUNNING => "Đang đo, không can thiệp vào game".into(),
                ipc::FPS_ERROR if error != 0 => format!("Không đo được (mã {error}). Tắt rồi bật lại để thử lại."),
                ipc::FPS_ERROR => "Phần đo FPS đã dừng. Tắt rồi bật lại để thử lại.".into(),
                _ if on => "Bắt đầu khi đồng hồ chạy".into(),
                _ => "Windows hỏi quyền admin mỗi lần mở app".into(),
            };
            let enabled = self.cfg.on(Key::Metrics);
            ui.add_enabled_ui(enabled, |ui| self.toggle_row(ui, Key::Fps, "Đo FPS", &hint));
        });

        let measured: Vec<(PathBuf, String, bool)> = self
            .history
            .entries
            .iter()
            .filter(|e| e.measured)
            .map(|e| (e.path.clone(), e.title.clone(), e.outcome == Outcome::Running))
            .collect();
        let shown = measured.iter().find(|m| Some(&m.0) == self.charted.as_ref()).or(measured.iter().find(|m| m.2)).or(measured.first());
        let Some((path, title, running)) = shown.cloned() else {
            ui.label(RichText::new("Chưa có số liệu. Đồng hồ cần chạy vài giây.").color(MUTED));
            return;
        };
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let name = |title: &str, running: bool| if running { format!("{title}  (đang chạy)") } else { title.to_string() };
            ComboBox::from_id_salt("session").width(250.0).selected_text(name(&title, running)).show_ui(ui, |ui| {
                for (p, t, r) in &measured {
                    if ui.selectable_label(*p == path, name(t, *r)).clicked() {
                        self.charted = (!r).then(|| p.clone());
                    }
                }
            });
            for (recent, label) in [(false, "Cả phiên"), (true, "5 phút cuối")] {
                if ui.selectable_label(self.only_recent == recent, label).clicked() {
                    self.only_recent = recent;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Mở file CSV").clicked() {
                    core::shell("open", &path.with_extension("csv").to_string_lossy(), None);
                }
            });
        });

        let csv = path.with_extension("csv");
        let len = std::fs::metadata(&csv).map_or(0, |m| m.len());
        if self.rows.as_ref().is_none_or(|r| r.0 != csv || r.1 != len) {
            self.rows = Some((csv.clone(), len, perf::read(&csv)));
        }
        let Some((_, _, rows)) = &self.rows else { return };
        let from = if self.only_recent { rows.last().map_or(0.0, |r| r.at - 300.0) } else { f32::MIN };
        let rows = &rows[rows.partition_point(|r| r.at < from)..];
        if rows.len() < 2 {
            ui.label(RichText::new("Đang chờ số liệu.").color(MUTED));
            return;
        }
        if let Some(text) = perf::summary(rows) {
            ui.add(Label::new(RichText::new(text).color(MUTED)).wrap());
        }
        ui.add_space(4.0);
        let mut hover = None;
        for c in &CHARTS {
            if rows.iter().any(|r| (c.get)(&r.s).is_some()) {
                hover = chart(ui, c, rows, self.hover_at).or(hover);
            }
        }
        self.hover_at = hover;
    }
}

fn stat(ui: &mut Ui, label: &str, value: Option<String>) {
    ui.spacing_mut().item_spacing.y = 2.0;
    ui.label(RichText::new(label).size(12.5).color(MUTED));
    let known = value.is_some();
    ui.label(RichText::new(value.unwrap_or("--".into())).size(20.0).color(if known { TEXT } else { MUTED }));
}

fn program_item(ui: &mut Ui, p: &Program) -> bool {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width() - 8.0, 42.0), Sense::click());
    r.widget_info(|| WidgetInfo::labeled(Role::Button, true, &p.name));
    if r.hovered() || r.has_focus() {
        ui.painter().rect_filled(rect, 8.0, HOVER);
    }
    let clip = Rect::from_min_max(rect.min, pos2(rect.right() - 100.0, rect.bottom()));
    let left = ui.painter().with_clip_rect(clip.intersect(ui.clip_rect()));
    let f = FontId::proportional;
    left.text(rect.min + vec2(10.0, 3.0), Align2::LEFT_TOP, &p.name, f(14.5), TEXT);
    left.text(rect.min + vec2(10.0, 22.0), Align2::LEFT_TOP, if p.title.is_empty() { "Không có cửa sổ" } else { &p.title }, f(12.5), MUTED);
    let age = util::elapsed(util::now_ms() - p.started);
    ui.painter().text(rect.right_center() - vec2(10.0, 0.0), Align2::RIGHT_CENTER, age, f(14.0), MUTED);
    r.clicked()
}

/// (time, value) with one point per bucket; `None` marks missing data.
fn buckets(rows: &[Row], c: &Chart, count: usize) -> Vec<(f32, Option<f32>)> {
    let step = rows.len().div_ceil(count.max(1));
    let worse = |a: f32, b: f32| if c.lowest { a.min(b) } else { a.max(b) };
    rows.chunks(step).map(|b| (b[b.len() / 2].at, b.iter().filter_map(|r| (c.get)(&r.s)).reduce(worse))).collect()
}

/// One measurement over time. Returns the time under the pointer.
fn chart(ui: &mut Ui, c: &Chart, rows: &[Row], hover: Option<f32>) -> Option<f32> {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 136.0), Sense::hover());
    let p = ui.painter();
    p.rect(rect, 12.0, CARD, Stroke::new(1.0, white(16)), StrokeKind::Inside);
    let plot = Rect::from_min_max(rect.min + vec2(48.0, 42.0), rect.max - vec2(14.0, 22.0));
    let points = buckets(rows, c, (plot.width() / 2.0) as usize);
    let (x0, x1) = (rows[0].at, rows[rows.len() - 1].at.max(rows[0].at + 1.0));
    let top = points.iter().filter_map(|p| p.1).fold(0.0, f32::max);
    let (y0, y1) = c.range.unwrap_or((0.0, core::nice(top)));
    let at = |x: f32, y: f32| pos2(remap(x, x0..=x1, plot.x_range()), remap_clamp(y, y0..=y1, plot.bottom()..=plot.top()));
    let f = FontId::proportional;

    for k in [0.0, 0.5, 1.0] {
        let v = y0 + (y1 - y0) * k;
        let y = at(x0, v).y;
        p.hline(plot.x_range(), y, Stroke::new(1.0, LINE));
        let text = if v.fract() == 0.0 { format!("{v:.0}") } else { format!("{v:.1}") };
        p.text(pos2(plot.left() - 8.0, y), Align2::RIGHT_CENTER, text, f(11.5), MUTED);
    }
    let y = plot.bottom() + 5.0;
    p.text(pos2(plot.left(), y), Align2::LEFT_TOP, util::elapsed((x0 * 1000.0) as i64), f(11.5), MUTED);
    p.text(pos2(plot.right(), y), Align2::RIGHT_TOP, util::elapsed((x1 * 1000.0) as i64), f(11.5), MUTED);

    // Lines break where nothing was measured.
    for run in points.split(|p| p.1.is_none()) {
        let line: Vec<Pos2> = run.iter().filter_map(|p| Some(at(p.0, p.1?))).collect();
        match line[..] {
            [] => {}
            [one] => drop(p.circle_filled(one, 2.0, ACCENT)),
            _ => drop(p.line(line, Stroke::new(2.0, ACCENT))),
        }
    }

    p.text(rect.min + vec2(14.0, 9.0), Align2::LEFT_TOP, c.title, f(14.0), TEXT);
    let show = |v: f32| if c.unit == " GB" { format!("{v:.1}{}", c.unit) } else { format!("{v:.0}{}", c.unit) };
    let near = hover.and_then(|h| points.iter().min_by(|a, b| (a.0 - h).abs().total_cmp(&(b.0 - h).abs())));
    let text = match near {
        Some((x, v)) => {
            p.vline(at(*x, y0).x, plot.y_range(), Stroke::new(1.0, MUTED));
            if let Some(v) = v {
                p.circle(at(*x, *v), 4.5, ACCENT, Stroke::new(2.0, BG));
            }
            format!("{}   {}", util::elapsed((x * 1000.0) as i64), v.map_or("--".into(), show))
        }
        None => rows.last().and_then(|r| (c.get)(&r.s)).map_or("--".into(), show),
    };
    p.text(rect.right_top() + vec2(-14.0, 9.0), Align2::RIGHT_TOP, text, f(14.0), TEXT);
    ui.add_space(4.0);
    r.hover_pos().map(|h| remap_clamp(h.x, plot.x_range(), x0..=x1))
}

// ---- pieces -----------------------------------------------------------------------------------

fn rgb(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

fn dialog(ctx: &Context) -> Frame {
    Frame::popup(&ctx.global_style()).corner_radius(14).inner_margin(20)
}

fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

fn icons() -> FontFamily {
    FontFamily::Name("icons".into())
}

/// Close, minimise and zoom, in the order and colours of macOS.
fn window_buttons(ui: &mut Ui) {
    let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), TITLE_H), Sense::hover());
    let buttons = [("Đóng", 0xFF5F57), ("Thu nhỏ", 0xFEBC2E), ("Phóng to", 0x28C840)];
    let at = |i: usize| pos2(area.left() + 12.0 + i as f32 * 21.0, area.top() + 19.0);
    // Symbols appear on all three when the pointer is near, as there.
    let group = Rect::from_min_max(at(0) - Vec2::splat(10.0), at(2) + Vec2::splat(10.0));
    let near = ui.rect_contains_pointer(group);
    let focused = ui.input(|i| i.focused);
    for (i, (name, color)) in buttons.into_iter().enumerate() {
        let c = at(i);
        let r = ui.interact(Rect::from_center_size(c, Vec2::splat(20.0)), ui.scope_id().with(name), Sense::click());
        r.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
        let p = ui.painter();
        p.circle_filled(c, 6.5, if focused || near { rgb(color) } else { white(60) });
        if r.has_focus() {
            p.circle_stroke(c, 8.5, Stroke::new(1.5, TEXT));
        }
        if near || r.has_focus() {
            let s = Stroke::new(1.3, Color32::from_black_alpha(170));
            let d = 2.6;
            match i {
                0 => {
                    p.line_segment([c + vec2(-d, -d), c + vec2(d, d)], s);
                    p.line_segment([c + vec2(-d, d), c + vec2(d, -d)], s);
                }
                1 => drop(p.line_segment([c - vec2(3.4, 0.0), c + vec2(3.4, 0.0)], s)),
                _ => {
                    p.line_segment([c - vec2(3.4, 0.0), c + vec2(3.4, 0.0)], s);
                    p.line_segment([c - vec2(0.0, 3.4), c + vec2(0.0, 3.4)], s);
                }
            }
        }
        if r.clicked() {
            ui.ctx().send_viewport_cmd(match i {
                0 => ViewportCommand::Close,
                1 => ViewportCommand::Minimized(true),
                _ => ViewportCommand::Maximized(!maximized(ui.ctx())),
            });
        }
    }
}

fn maximized(ctx: &Context) -> bool {
    ctx.input(|i| i.viewport().maximized.unwrap_or(false))
}

/// Moves the window; a double click zooms it.
fn title_bar(ui: &mut Ui, rect: Rect, resizing: bool) {
    let r = ui.interact(rect, Id::unique("title-bar"), Sense::click_and_drag());
    if r.double_clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!maximized(ui.ctx())));
    } else if !resizing && r.drag_started_by(PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

/// The window has no system frame, so its edges are handled here. True while the pointer is on one.
fn resize_edges(ctx: &Context) -> bool {
    use ResizeDirection::*;
    let Some(p) = ctx.input(|i| i.pointer.hover_pos()).filter(|_| !maximized(ctx)) else { return false };
    let r = ctx.content_rect();
    let near = |d: f32, m: f32| (0.0..m).contains(&d);
    let side = |m: f32| (near(p.x - r.left(), m), near(r.right() - p.x, m), near(p.y - r.top(), m), near(r.bottom() - p.y, m));
    // Corners are easier to hit than edges.
    let ((l, e, t, b), (cl, ce, ct, cb)) = (side(7.0), side(16.0));
    let (dir, cursor) = match () {
        _ if (l && ct) || (t && cl) => (NorthWest, CursorIcon::ResizeNwSe),
        _ if (e && cb) || (b && ce) => (SouthEast, CursorIcon::ResizeNwSe),
        _ if (e && ct) || (t && ce) => (NorthEast, CursorIcon::ResizeNeSw),
        _ if (l && cb) || (b && cl) => (SouthWest, CursorIcon::ResizeNeSw),
        _ if l => (West, CursorIcon::ResizeHorizontal),
        _ if e => (East, CursorIcon::ResizeHorizontal),
        _ if t => (North, CursorIcon::ResizeVertical),
        _ if b => (South, CursorIcon::ResizeVertical),
        _ => return false,
    };
    ctx.set_cursor_icon(cursor);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
    }
    true
}

/// Lays widgets out in one centred row, using the width they had in the previous frame.
fn centered_row(ui: &mut Ui, name: &str, add: impl FnOnce(&mut Ui)) {
    let id = ui.scope_id().with(name);
    let width: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(0.0);
    ui.horizontal(|ui| {
        ui.add_space(((ui.available_width() - width) / 2.0).max(0.0));
        let used = ui.scope(add).response.rect.width();
        if (used - width).abs() > 0.5 {
            ui.data_mut(|d| d.insert_temp(id, used));
            ui.ctx().request_repaint();
        }
    });
}

fn fact(ui: &mut Ui, name: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.add_sized([120.0, 20.0], Label::new(RichText::new(name).color(MUTED)).halign(Align::Min));
        ui.add(Label::new(value).truncate());
    });
}

fn heading(ui: &mut Ui, title: &str, sub: &str) {
    ui.label(RichText::new(title).size(25.0).family(bold()));
    if !sub.is_empty() {
        ui.label(RichText::new(sub).color(MUTED));
    }
    ui.add_space(12.0);
}

fn section(ui: &mut Ui, title: &str) {
    ui.add_space(8.0);
    ui.label(RichText::new(title).size(15.5).family(bold()));
}

fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    Frame::new().fill(CARD).stroke(Stroke::new(1.0, white(16))).corner_radius(12).inner_margin(Margin::symmetric(16, 12)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 10.0;
        add(ui);
    });
    ui.add_space(6.0);
}

fn banner(ui: &mut Ui, color: Color32, title: &str, text: &str, actions: impl FnOnce(&mut Ui)) {
    Frame::new().fill(color.gamma_multiply(0.13)).stroke(Stroke::new(1.0, color.gamma_multiply(0.6))).corner_radius(12).inner_margin(14).show(ui, |ui| {
        ui.set_width(ui.available_width());
        setting_row(ui, title, text, actions);
    });
    ui.add_space(8.0);
}

fn primary(text: &str) -> Button<'_> {
    Button::new(RichText::new(text).color(SIDE).family(bold())).fill(ACCENT)
}

fn status(ui: &mut Ui, color: Color32, text: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
        ui.painter().circle_filled(rect.center(), 3.5, color);
        ui.label(RichText::new(text).size(13.0).color(MUTED));
    });
}

/// Title and hint on the left, control on the right.
fn setting_row<R>(ui: &mut Ui, title: &str, hint: &str, control: impl FnOnce(&mut Ui) -> R) -> R {
    let height = if hint.is_empty() { 30.0 } else { 40.0 };
    ui.allocate_ui_with_layout(vec2(ui.available_width(), height), egui::Layout::right_to_left(Align::Center), |ui| {
        ui.set_min_height(height);
        let r = control(ui);
        ui.add_space(12.0);
        ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add_space(if hint.is_empty() { 4.0 } else { 0.0 });
                ui.add(Label::new(title).truncate());
                if !hint.is_empty() {
                    ui.add(Label::new(RichText::new(hint).size(12.5).color(MUTED)).truncate());
                }
            });
        });
        r
    })
    .inner
}

fn toggle(ui: &mut Ui, on: bool, name: &str) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(42.0, 24.0), Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, on, name));
    let t = ui.ctx().animate_bool_with_time(r.id, on, 0.12);
    let off = if r.hovered() { white(52) } else { white(38) };
    ui.painter().rect_filled(rect, 12.0, off.lerp_to_gamma(ACCENT, t));
    if r.has_focus() {
        ui.painter().rect_stroke(rect.expand(2.0), 14.0, Stroke::new(1.5, TEXT), StrokeKind::Outside);
    }
    let x = lerp(rect.left() + 12.0..=rect.right() - 12.0, t);
    let knob = pos2(x, rect.center().y);
    ui.painter().circle_filled(knob + vec2(0.0, 0.8), 10.2, Color32::from_black_alpha(50));
    ui.painter().circle_filled(knob, 9.8, Color32::from_rgb(0xF4, 0xF7, 0xF9));
    r
}

fn session_item(ui: &mut Ui, e: &Entry, active: bool) -> bool {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width() - 8.0, 50.0), Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::Button, true, active, &e.title));
    if active || r.hovered() || r.has_focus() {
        ui.painter().rect_filled(rect, 8.0, if active { ACTIVE } else { CARD });
    }
    let (tag, color) = match e.outcome {
        Outcome::Running => ("Đang chạy", ACCENT),
        Outcome::Bsod => ("BSoD", ALERT),
        Outcome::PowerLoss => ("Tắt đột ngột", ALERT),
        Outcome::AppKilled => ("App bị tắt", AMBER),
        Outcome::Clean => ("", MUTED),
    };
    let p = ui.painter();
    let f = FontId::proportional;
    p.text(rect.min + vec2(12.0, 8.0), Align2::LEFT_TOP, &e.title, f(14.0), TEXT);
    p.text(rect.min + vec2(12.0, 28.0), Align2::LEFT_TOP, &e.duration, f(12.5), MUTED);
    if e.errors > 0 {
        p.text(rect.min + vec2(72.0, 28.0), Align2::LEFT_TOP, format!("{} lỗi", e.errors), f(12.5), ALERT);
    } else if e.marks > 0 {
        p.text(rect.min + vec2(72.0, 28.0), Align2::LEFT_TOP, format!("{} đánh dấu", e.marks), f(12.5), MUTED);
    }
    p.text(rect.right_top() + vec2(-10.0, 28.0), Align2::RIGHT_TOP, tag, f(12.5), color);
    r.clicked()
}

fn log_line(ui: &mut Ui, line: &str) {
    let color = match kind(line) {
        Some("ERROR") => ALERT,
        Some("WARN") => AMBER,
        Some("MARK") => ACCENT,
        Some(_) => MUTED,
        None if line.starts_with("Kết luận") || line.starts_with("=====") => ALERT,
        None => TEXT,
    };
    ui.add(Label::new(RichText::new(line).size(13.0).color(color)).wrap());
}

/// Ok(0) means cancelled.
fn pressed_hotkey(input: &InputState) -> Option<Result<i32, &'static str>> {
    input.events.iter().find_map(|e| {
        let Event::Key { key, physical_key, pressed: true, modifiers: m, .. } = e else { return None };
        if *key == egui::Key::Escape {
            return Some(Ok(0));
        }
        Some(hotkey_code(physical_key.unwrap_or(*key).name(), m.ctrl, m.alt, m.shift))
    })
}

fn hotkey_code(name: &str, ctrl: bool, alt: bool, shift: bool) -> Result<i32, &'static str> {
    let vk = match name.as_bytes() {
        [c @ (b'A'..=b'Z' | b'0'..=b'9')] => *c as i32,
        [b'F', rest @ ..] => match std::str::from_utf8(rest).ok().and_then(|n| n.parse().ok()) {
            Some(n @ 1..=12) => 0x6F + n,
            _ => return Err("Phím này không dùng được. Chọn chữ, số hoặc F1 đến F12."),
        },
        _ => return Err("Phím này không dùng được. Chọn chữ, số hoặc F1 đến F12."),
    };
    if !ctrl && !alt && vk < 0x70 {
        return Err("Cần kèm Ctrl hoặc Alt, nếu không phím này sẽ mất tác dụng khi gõ.");
    }
    let bit = |on, b| if on { b } else { 0 };
    Ok(vk | bit(ctrl, config::CTRL) | bit(alt, config::ALT) | bit(shift, config::SHIFT))
}

fn style(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let root = std::env::var("SystemRoot").unwrap_or("C:\\Windows".into());
    // The built-in fonts lack part of the Vietnamese alphabet.
    if let Ok(b) = std::fs::read(format!("{root}\\Fonts\\segoeui.ttf")) {
        fonts.font_data.insert("segoe".into(), FontData::from_owned(b).into());
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "segoe".into());
    }
    for (name, files) in [("bold", ["seguisb.ttf", "segoeuib.ttf"]), ("icons", ["SegoeIcons.ttf", "segmdl2.ttf"])] {
        let mut family = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
        if let Some(b) = files.iter().find_map(|f| std::fs::read(format!("{root}\\Fonts\\{f}")).ok()) {
            fonts.font_data.insert(name.into(), FontData::from_owned(b).into());
            family.insert(0, name.into());
        }
        fonts.families.insert(FontFamily::Name(name.into()), family);
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.send_viewport_cmd(ViewportCommand::SetTheme(SystemTheme::Dark));
    ctx.all_styles_mut(|s| {
        for (_, f) in s.text_styles.iter_mut() {
            f.size = 14.5;
        }
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.button_padding = vec2(14.0, 6.0);
        s.spacing.interact_size.y = 30.0;
        s.spacing.slider_width = 200.0;
        let v = &mut s.visuals;
        *v = Visuals::dark();
        v.panel_fill = Color32::TRANSPARENT;
        v.window_fill = POPUP;
        v.window_corner_radius = CornerRadius::same(14);
        v.menu_corner_radius = CornerRadius::same(10);
        v.window_stroke = Stroke::new(1.0, LINE);
        v.extreme_bg_color = Color32::from_black_alpha(90);
        v.selection.bg_fill = ACCENT.gamma_multiply(0.35);
        v.selection.stroke = Stroke::new(1.0, TEXT);
        v.slider_trailing_fill = true;
        let w = &mut v.widgets;
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        for (s, fill, edge) in [(&mut w.inactive, white(24), white(20)), (&mut w.hovered, white(38), white(50)), (&mut w.active, white(16), ACCENT)] {
            s.bg_fill = fill;
            s.weak_bg_fill = fill;
            s.bg_stroke = Stroke::new(1.0, edge);
            s.fg_stroke = Stroke::new(1.0, TEXT);
            s.corner_radius = CornerRadius::same(8);
            s.expansion = 0.0;
        }
    });
}

struct Program {
    pid: u32,
    name: String,
    title: String,
    started: i64,
}

/// Programs with a visible window, or with `all` every process that can be read.
fn programs(all: bool) -> Vec<Program> {
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> i32 {
        use windows_sys::Win32::Graphics::Dwm::*;
        unsafe {
            let out = &mut *(lp as *mut Vec<(u32, String)>);
            let mut cloaked = 0u32;
            DwmGetWindowAttribute(h, DWMWA_CLOAKED as _, &mut cloaked as *mut u32 as _, 4);
            let tool = wm::GetWindowLongPtrW(h, wm::GWL_EXSTYLE) & wm::WS_EX_TOOLWINDOW as isize != 0;
            if wm::IsWindowVisible(h) == 0 || cloaked != 0 || tool {
                return 1;
            }
            let mut buf = [0u16; 256];
            let n = wm::GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
            let mut pid = 0;
            wm::GetWindowThreadProcessId(h, &mut pid);
            if n > 0 && pid != 0 && !out.iter().any(|w| w.0 == pid) {
                out.push((pid, String::from_utf16_lossy(&buf[..n as usize])));
            }
            1
        }
    }
    let mut titles: Vec<(u32, String)> = Vec::new();
    unsafe { wm::EnumWindows(Some(each), &mut titles as *mut _ as LPARAM) };
    let me = util::process_name(std::process::id()).unwrap_or_default();
    let mut out: Vec<Program> = util::processes()
        .into_iter()
        .filter_map(|(pid, name)| {
            let title = titles.iter().find(|t| t.0 == pid).map(|t| t.1.clone());
            if (title.is_none() && !all) || name == me || name.eq_ignore_ascii_case("explorer.exe") {
                return None;
            }
            Some(Program { pid, name, title: title.unwrap_or_default(), started: util::process_started(pid)? })
        })
        .collect();
    out.sort_by_key(|p| (p.title.is_empty(), p.name.to_lowercase()));
    out
}

fn recycle(path: &std::path::Path) -> bool {
    use windows_sys::Win32::UI::Shell::*;
    let mut from = util::wide(&path.to_string_lossy());
    from.push(0); // the list ends with an empty string
    unsafe {
        let mut op: SHFILEOPSTRUCTW = std::mem::zeroed();
        op.wFunc = FO_DELETE;
        op.pFrom = from.as_ptr();
        op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI) as _;
        SHFileOperationW(&mut op) == 0 && op.fAnyOperationsAborted == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chart_keeps_the_worst_values_and_gaps() {
        let row = |i: usize| Row { at: i as f32, s: Sample { fps: (i < 90).then_some(if i == 13 { 5.0 } else { 100.0 }), gpu: Some(i as f32), ..Default::default() } };
        let rows: Vec<Row> = (0..100).map(row).collect();
        let fps = buckets(&rows, &CHARTS[0], 10);
        assert_eq!((fps.len(), fps[1].1, fps[2].1, fps[9].1), (10, Some(5.0), Some(100.0), None));
        assert_eq!(buckets(&rows, &CHARTS[1], 10)[0].1, Some(9.0));
        assert_eq!((core::nice(144.0), core::nice(15.7), core::nice(0.0)), (200.0, 20.0, 1.0));
    }

    #[test]
    fn hotkey_codes() {
        assert_eq!(hotkey_code("S", true, true, false), Ok(Config::default().get(Key::KeyPause)));
        assert_eq!(hotkey_name(hotkey_code("F9", false, false, false).unwrap()), "F9");
        assert!(hotkey_code("S", false, false, true).is_err());
        assert!(hotkey_code("Space", true, false, false).is_err() && hotkey_code("F13", true, false, false).is_err());
    }
}
