//! The core process: timer, recorder, overlay window, hotkeys and tray icon.

use crate::config::{Config, HOTKEYS, KEYS, Key, SHIFT, hotkey_name};
use crate::ipc::{self, *};
use crate::perf::Sample;
use crate::{events, rtss, session};
use crate::render::{Bar, Cell as Box_, GRAPH_POINTS, Graph, LAYOUTS, Layout, Tone, View};
use crate::session::{Msg, Shared, Timer};
use std::cell::{Cell, OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Sender, channel};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use crate::util::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
const WM_SHOW_AGAIN: u32 = WM_APP + 2;

/// Commands of the button bar with their hints, in the order of the icons in `render`.
const BUTTONS: [(u32, &str); 8] = [
    (PAUSE, "Pause"),
    (RESET, "Reset"),
    (END, "End"),
    (MARK, "Mark"),
    (ATTACH, "Attach"),
    (LOCK, "Lock"),
    (OPEN + TAB_HISTORY, "Logs"),
    (MENU, "Menu"),
];
/// How long a session stays open after its game closed. Windows reports a crash only some
/// seconds later, and that belongs to the session; the game may also just be restarting.
const END_DELAY: Duration = Duration::from_secs(10);
/// Degrees at which laptop and desktop GPUs start to throttle.
const HOT: f32 = 87.0;
const PULSE: Duration = Duration::from_millis(1800);

struct App {
    shared: Arc<Shared>,
    tx: Sender<Msg>,
    worker: RefCell<Option<JoinHandle<()>>>,
    dir: PathBuf,
    cfg: RefCell<Config>,
    /// Settings changed since the file was last written.
    dirty: Cell<bool>,
    state: &'static State,
    keys_suspended: Cell<Option<Instant>>,
    last_notice: Cell<Option<Instant>>,
    menu_open: Cell<bool>,
    /// Replaces the "Elapsed" label for a moment as feedback for a hotkey.
    flash: Cell<Option<(&'static str, Instant)>>,
    marks: Cell<u32>,
    /// Top left of the panel; the window starts higher while the button bar is above it.
    pos: Cell<(i32, i32)>,
    dragging: Cell<bool>,
    hover: Cell<bool>,
    hot: Cell<Option<usize>>,
    /// Alerts seen so far (error count, crash tag shown) and when the last one arrived.
    alerts: Cell<(u32, bool)>,
    pulse: Cell<Option<Instant>>,
    sensors: RefCell<Option<std::process::Child>>,
    /// Do not start a measuring process again before this.
    retry: Cell<Option<Instant>>,
    /// Exe name of the chosen game, and when its current process was started (0: not running).
    game: RefCell<Option<String>>,
    game_started: Cell<i64>,
    /// When the game closed, until its session has been dealt with.
    game_closed: Cell<Option<Instant>>,
    next_scan: Cell<Option<Instant>>,
    /// Process the measurements belong to, with its name.
    target: RefCell<(u32, String)>,
    /// Text last handed to RTSS, and when.
    rtss: RefCell<Option<(String, Instant)>>,
    /// Consecutive seconds of exclusive fullscreen, and when that was last checked.
    exclusive: Cell<(u32, Option<Instant>)>,
    /// Processes already warned about.
    warned: RefCell<Vec<u32>>,
    /// Measurements of the last minute, one per second, and when the next is due.
    recent: RefCell<Vec<Sample>>,
    next_point: Cell<Option<Instant>>,
    view: RefCell<Option<View>>,
    tray: Cell<HICON>,
    taskbar_created: u32,
}

thread_local!(static APP: OnceCell<&'static App> = const { OnceCell::new() });

impl App {
    fn get(&self, k: Key) -> i32 {
        self.cfg.borrow().get(k)
    }
    fn on(&self, k: Key) -> bool {
        self.get(k) != 0
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Start {
    Normal,
    /// With Windows: stay in the tray and do not start timing yet.
    Background,
    /// By the previous version, which is about to exit. Does not start timing either.
    Updated,
}

pub fn main(start: Start) {
    if start == Start::Updated {
        ipc::wait_for_exit("Core");
        ipc::wait_for_exit("Manager");
    }
    let background = start == Start::Background;
    if !single_instance("Core") {
        let h = core_window();
        if !background && !h.is_null() {
            unsafe {
                AllowSetForegroundWindow(ASFW_ANY);
                PostMessageW(h, WM_SHOW_AGAIN, 0, 0);
            }
        }
        return;
    }
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let Some(dir) = data_dir() else {
        return message_box("Không tạo được thư mục logs.", MB_ICONERROR);
    };
    let Some(state) = ipc::state() else {
        return message_box("Không tạo được vùng nhớ dùng chung.", MB_ICONERROR);
    };
    state.quit.store(0, Relaxed);
    state.fps_status.store(FPS_OFF, Relaxed);
    state.covered.store(0, Relaxed);
    let panic_file = dir.join("fpsense-panic.txt");
    std::panic::set_hook(Box::new(move |p| {
        let _ = std::fs::write(&panic_file, format!("{} {p}", date_time(now_ms())));
    }));
    crate::update::clean_up();
    run(dir, state, start);
}

fn run(dir: PathBuf, state: &'static State, start: Start) {
    let cfg = Config::load(&dir);
    let old = session::unfinished(&dir);
    let shared = Arc::new(Shared::new());
    let game = ipc::chosen_game(&dir);
    if cfg.on(Key::Overlay) && start == Start::Normal && game.is_none() {
        *shared.timer.lock().unwrap() = Timer::start();
    }
    apply_monitoring(&cfg, &shared);
    let (tx, rx) = channel();
    let worker = {
        let (d, s) = (dir.clone(), shared.clone());
        std::thread::spawn(move || session::worker(d, s, rx))
    };
    if !old.is_empty() {
        let s = shared.clone();
        std::thread::spawn(move || old.iter().for_each(|p| session::recover(p, &s)));
    }
    if let Err(e) = events::subscribe(tx.clone()) {
        warn(&shared, &tx, format!("Không theo dõi được Event Log (mã {e}), lỗi game sẽ không tự ghi."));
    }
    if dumps_disabled() {
        warn(&shared, &tx, "Windows đang tắt ghi crash dump: BSoD sẽ không có file dump để phân tích.".into());
    }

    unsafe {
        let inst = GetModuleHandleW(null());
        let class = overlay_class();
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = inst;
        wc.lpszClassName = class.as_ptr();
        wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        RegisterClassW(&wc);

        let app: &'static App = Box::leak(Box::new(App {
            shared,
            tx,
            worker: RefCell::new(Some(worker)),
            dir,
            pos: Cell::new((cfg.get(Key::X), cfg.get(Key::Y))),
            cfg: RefCell::new(cfg),
            dirty: Cell::new(true),
            state,
            keys_suspended: Cell::new(None),
            last_notice: Cell::new(None),
            menu_open: Cell::new(false),
            flash: Cell::new(None),
            marks: Cell::new(0),
            dragging: Cell::new(false),
            hover: Cell::new(false),
            hot: Cell::new(None),
            alerts: Cell::new((0, false)),
            pulse: Cell::new(None),
            sensors: RefCell::new(None),
            retry: Cell::new(None),
            game: RefCell::new(game),
            game_started: Cell::new(0),
            game_closed: Cell::new(None),
            next_scan: Cell::new(None),
            target: RefCell::new((0, String::new())),
            rtss: RefCell::new(None),
            exclusive: Cell::new((0, None)),
            warned: RefCell::new(Vec::new()),
            recent: RefCell::new(Vec::new()),
            next_point: Cell::new(None),
            view: RefCell::new(None),
            tray: Cell::new(null_mut()),
            taskbar_created: RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
        }));
        APP.with(|a| a.set(app).ok());

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            wide("FPSense Overlay").as_ptr(),
            WS_POPUP,
            0,
            0,
            10,
            10,
            null_mut(),
            null_mut(),
            inst,
            null(),
        );
        if hwnd.is_null() {
            return message_box("Không tạo được cửa sổ overlay.", MB_ICONERROR);
        }
        // Resource 1 is the icon of the exe, see build.rs.
        let (w, h) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        app.tray.set(LoadImageW(inst, 1 as *const u16, IMAGE_ICON, w, h, LR_DEFAULTCOLOR) as HICON);
        tray(app, hwnd, NIM_ADD, None);
        apply_style(app, hwnd);
        keep_on_screen(app);
        refresh(app, hwnd);
        show_overlay(app, hwnd);
        register_hotkeys(app, hwnd, true);
        SetTimer(hwnd, 1, 100, None);
        if start != Start::Background {
            open_manager(app, 0);
        }

        let mut msg = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            DispatchMessageW(&msg);
        }
    }
}

fn register_hotkeys(app: &App, hwnd: HWND, report: bool) {
    let mut notes = Vec::new();
    for ((key, id), slot) in HOTKEYS.iter().zip(HOTKEY_COMMANDS).zip(&app.state.hotkeys) {
        unsafe { UnregisterHotKey(hwnd, id as i32) };
        let want = app.get(*key);
        // Another app may own the combination: then try it with Shift added.
        let got = [want, want | SHIFT].into_iter().find(|k| {
            let mods = (k >> 8) as u32 | MOD_NOREPEAT;
            want != 0 && unsafe { RegisterHotKey(hwnd, id as i32, mods, (k & 0xFF) as u32) } != 0
        });
        slot.store(got.unwrap_or(0), Relaxed);
        match got {
            Some(k) if k != want => notes.push(format!("{} đổi thành {}", hotkey_name(want), hotkey_name(k))),
            None if want != 0 => notes.push(format!("{} không dùng được", hotkey_name(want))),
            _ => {}
        }
    }
    if report && !notes.is_empty() {
        warn(&app.shared, &app.tx, format!("Phím tắt bị app khác chiếm: {}", notes.join(", ")));
    }
}

fn unregister_hotkeys(hwnd: HWND) {
    for id in HOTKEY_COMMANDS {
        unsafe { UnregisterHotKey(hwnd, id as i32) };
    }
}

fn apply_monitoring(cfg: &Config, shared: &Shared) {
    let bits = [
        (Key::MonApp, events::APP),
        (Key::MonGpu, events::GPU),
        (Key::MonHardware, events::HARDWARE),
        (Key::MonDisk, events::DISK),
        (Key::MonMemory, events::MEMORY),
    ];
    shared.monitor.store(bits.iter().filter(|(k, _)| cfg.on(*k)).map(|b| b.1).sum(), Relaxed);
    shared.record_foreground.store(cfg.on(Key::RecordForeground), Relaxed);
}

/// Changes one setting and applies it immediately. The file is written on the next tick.
fn set(app: &App, hwnd: HWND, key: Key, value: i32) {
    if !app.cfg.borrow_mut().set(key, value) {
        return;
    }
    app.dirty.set(true);
    match key {
        Key::Overlay => {
            if app.on(key) {
                start_if_idle(app);
            }
            show_overlay(app, hwnd);
        }
        Key::X | Key::Y => {
            app.pos.set((app.get(Key::X), app.get(Key::Y)));
            keep_on_screen(app);
            app.view.replace(None);
        }
        Key::Locked => {
            app.hover.set(false);
            app.hot.set(None);
            apply_style(app, hwnd);
        }
        Key::Autostart => {
            if let Err(e) = set_autostart(app.on(key)) {
                app.cfg.borrow_mut().set(key, 1 - value);
                warn(&app.shared, &app.tx, format!("Không đổi được thiết lập khởi động cùng Windows (mã {e})"));
            }
        }
        Key::MonApp | Key::MonGpu | Key::MonHardware | Key::MonDisk | Key::MonMemory | Key::RecordForeground => {
            apply_monitoring(&app.cfg.borrow(), &app.shared)
        }
        Key::Fps if app.on(key) => start_fps(app),
        Key::Rtss if app.on(key) => start_if_idle(app),
        k if HOTKEYS.contains(&k) => register_hotkeys(app, hwnd, false),
        _ => {}
    }
    refresh(app, hwnd);
}

/// Makes a process the game: the timer shows how long it has been running.
fn choose_game(app: &App, pid: u32) -> bool {
    if pid != 0 && pid == app.shared.attached.load(Relaxed) {
        return true;
    }
    let (Some(name), Some(started)) = (process_name(pid), process_started(pid)) else { return false };
    if pid == std::process::id() || !follow_game(app, pid, started) {
        return false;
    }
    if std::fs::write(ipc::game_file(&app.dir), &name).is_err() {
        app.shared.log_failed.store(true, Relaxed);
    }
    app.game.replace(Some(name));
    app.state.revision.fetch_add(1, Relaxed);
    true
}

/// Opens a new session timed from the start of the process.
fn follow_game(app: &App, pid: u32, started: i64) -> bool {
    let was_attached = app.shared.attached.load(Relaxed);
    if !session::attach(pid, &app.shared, app.tx.clone(), || new_session(app, Timer::since(started))) {
        app.shared.attached.store(was_attached, Relaxed);
        return false;
    }
    app.game_started.set(started);
    app.game_closed.set(None);
    true
}

fn forget_game(app: &App) {
    app.shared.attached.store(0, Relaxed);
    app.game.replace(None);
    app.game_started.set(0);
    app.game_closed.set(None);
    let _ = std::fs::remove_file(ipc::game_file(&app.dir));
    app.state.revision.fetch_add(1, Relaxed);
}

/// Replaces the timer, closing the running session if there is one.
fn new_session(app: &App, timer: Timer) {
    replace_timer(app, timer, "Reset");
}

fn replace_timer(app: &App, timer: Timer, why: &'static str) {
    let old = std::mem::replace(&mut *app.shared.timer.lock().unwrap(), timer);
    if old.begun {
        app.marks.set(0);
        let _ = app.tx.send(Msg::Next { elapsed: old.elapsed(), why });
    } else if timer.begun {
        let _ = app.tx.send(Msg::Begin);
    }
    app.state.session.fetch_add(1, Relaxed);
}

/// Closes the session and waits for the next one. Errors are still recorded meanwhile.
fn end_session(app: &App, why: &'static str) -> bool {
    let begun = app.shared.timer.lock().unwrap().begun;
    if begun {
        replace_timer(app, Timer::idle(), why);
    }
    begun
}

/// Stops the clock when the game closes and picks it up again when it is started anew.
fn watch_game(app: &App) {
    let name = app.game.borrow().clone();
    let Some(name) = name else { return app.state.game.store(GAME_NONE, Relaxed) };
    let running = app.shared.attached.load(Relaxed) != 0;
    if !running && app.game_started.replace(0) != 0 {
        let mut t = app.shared.timer.lock().unwrap();
        if !t.paused() {
            t.toggle();
        }
        app.game_closed.set(Some(Instant::now()));
    }
    if !running && app.game_closed.get().is_some_and(|t| t.elapsed() > END_DELAY) {
        app.game_closed.set(None);
        // Unless the clock was resumed by hand.
        if app.on(Key::EndWithGame) && app.shared.timer.lock().unwrap().paused() {
            end_session(app, "Game đã đóng");
        }
    }
    if !running && app.next_scan.get().is_none_or(|t| Instant::now() > t) {
        app.next_scan.set(Some(Instant::now() + Duration::from_secs(2)));
        if let Some(pid) = find_process(&name)
            && let Some(started) = process_started(pid)
            && !follow_game(app, pid, started)
        {
            app.next_scan.set(Some(Instant::now() + Duration::from_secs(30)));
        }
    }
    let running = app.shared.attached.load(Relaxed) != 0;
    app.state.game.store(if running { GAME_RUNNING } else { GAME_CLOSED }, Relaxed);
}

/// Keeps the measuring processes in line with the settings and collects their results.
fn measure(app: &App) {
    let s = app.state;
    let on = app.on(Key::Metrics);
    s.sensors_want.store(on as u32, Relaxed);
    s.fps_want.store((on && app.on(Key::Fps)) as u32, Relaxed);

    let mut child = app.sensors.borrow_mut();
    if child.as_mut().is_some_and(|c| !matches!(c.try_wait(), Ok(None))) {
        *child = None;
    }
    if on && child.is_none() && app.retry.get().is_none_or(|t| Instant::now() > t) {
        app.retry.set(Some(Instant::now() + Duration::from_secs(10)));
        let pid = std::process::id().to_string();
        *child = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(["--sensors", &pid]).spawn()).ok();
    }

    let status = s.fps_status.load(Relaxed);
    if !app.on(Key::Fps) {
        s.fps_status.store(FPS_OFF, Relaxed);
    } else if status == FPS_DECLINED {
        s.fps_status.store(FPS_OFF, Relaxed);
        app.cfg.borrow_mut().set(Key::Fps, 0);
        app.dirty.set(true);
        warn(&app.shared, &app.tx, "Chưa đo được FPS vì chưa được cấp quyền admin.".into());
    } else if on && status == FPS_OFF && app.shared.timer.lock().unwrap().begun {
        // Not before the timer runs: no administrator prompt while just starting with Windows.
        start_fps(app);
    } else if status == FPS_RUNNING && !s.fps_alive() {
        s.fps_status.store(FPS_ERROR, Relaxed);
        s.fps_error.store(0, Relaxed);
    }

    let attached = app.shared.attached.load(Relaxed);
    let pid = if attached != 0 { attached } else { foreground_pid() };
    let mut target = app.target.borrow_mut();
    if target.0 != pid {
        *target = (pid, process_name(pid).unwrap_or_default());
        // Until the measuring processes have caught up, their numbers belong to the previous one.
        for v in [&s.fps, &s.low, &s.worst, &s.game_cpu, &s.game_ram_mb] {
            v.store(NONE, Relaxed);
        }
    }
    s.target_pid.store(pid, Relaxed);
    let mut sample = if on { s.sample() } else { Default::default() };
    if app.on(Key::RecordForeground) || attached != 0 {
        sample.game = target.1.clone();
    }

    let mut recent = app.recent.borrow_mut();
    let now = Instant::now();
    let due = app.next_point.get().unwrap_or(now);
    if !on {
        recent.clear();
    } else if now >= due {
        // Keep the pace, but do not catch up after the computer slept.
        let next = due + Duration::from_secs(1);
        app.next_point.set(Some(if next > now { next } else { now + Duration::from_secs(1) }));
        if recent.len() >= GRAPH_POINTS {
            recent.remove(0);
        }
        recent.push(sample.clone());
    }
    *app.shared.sample.lock().unwrap() = sample;
}

/// Starts the frame counter, which asks for administrator rights.
fn start_fps(app: &App) {
    let s = app.state;
    if s.fps_alive() {
        // Still running, for instance after switching off and on again quickly.
        s.fps_status.store(FPS_RUNNING, Relaxed);
        return;
    }
    if s.fps_status.swap(FPS_ASKING, Relaxed) == FPS_ASKING {
        return;
    }
    s.fps_want.store(1, Relaxed);
    // The prompt blocks until it is answered.
    std::thread::spawn(move || {
        let Ok(exe) = std::env::current_exe() else { return };
        let file = wide(&exe.to_string_lossy());
        let args = wide(&format!("--fps {} \"{}\"", std::process::id(), ipc::instance()));
        let verb = wide("runas");
        let ok = unsafe {
            let mut i: SHELLEXECUTEINFOW = std::mem::zeroed();
            i.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
            i.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
            i.lpVerb = verb.as_ptr();
            i.lpFile = file.as_ptr();
            i.lpParameters = args.as_ptr();
            i.nShow = SW_HIDE;
            ShellExecuteExW(&mut i) != 0
        };
        if !ok {
            s.fps_status.store(FPS_DECLINED, Relaxed);
            return;
        }
        std::thread::sleep(Duration::from_secs(10));
        if s.fps_status.compare_exchange(FPS_ASKING, FPS_ERROR, Relaxed, Relaxed).is_ok() {
            s.fps_error.store(0, Relaxed);
        }
    });
}

fn start_if_idle(app: &App) {
    if app.game.borrow().is_some() {
        return; // the game's own start counts
    }
    if !app.shared.timer.lock().unwrap().begun {
        begin(app);
    }
}

/// Starts the idle timer. With a game running it tells how long that has been open.
fn begin(app: &App) {
    let started = app.game_started.get();
    new_session(app, if started == 0 { Timer::start() } else { Timer::since(started) });
    let _ = app.tx.send(Msg::Log("TIMER", "Bắt đầu đếm".into()));
}

fn show_overlay(app: &App, hwnd: HWND) {
    refresh(app, hwnd);
    unsafe { ShowWindow(hwnd, if app.on(Key::Overlay) { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
}

fn set_autostart(on: bool) -> Result<(), u32> {
    let path = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let name = wide("FPSense");
    let err = unsafe {
        if on {
            let exe = std::env::current_exe().map_err(|_| 0u32)?;
            let v = wide(&format!("\"{}\" --background", exe.display()));
            RegSetKeyValueW(HKEY_CURRENT_USER, path.as_ptr(), name.as_ptr(), REG_SZ, v.as_ptr() as _, v.len() as u32 * 2)
        } else {
            match RegDeleteKeyValueW(HKEY_CURRENT_USER, path.as_ptr(), name.as_ptr()) {
                ERROR_FILE_NOT_FOUND => 0,
                e => e,
            }
        }
    };
    if err == 0 { Ok(()) } else { Err(err) }
}

/// Shows the manager window, starting its process if needed.
fn open_manager(app: &App, tab: u32) {
    app.state.goto_tab.store(tab + 1, Relaxed);
    unsafe {
        let h = FindWindowW(null(), wide(&manager_title()).as_ptr());
        if h.is_null() {
            AllowSetForegroundWindow(ASFW_ANY);
            let child = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg("--ui").spawn());
            if let Err(e) = child {
                warn(&app.shared, &app.tx, format!("Không mở được cửa sổ quản lý: {e}"));
            }
        } else {
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            }
            SetForegroundWindow(h);
        }
    }
}

fn warn(shared: &Shared, tx: &Sender<Msg>, text: String) {
    let _ = tx.send(Msg::Log("WARN", text.clone()));
    let mut n = shared.notice.lock().unwrap();
    *n = Some(n.take().map_or(text.clone(), |old| format!("{old}\n{text}")));
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(app) = APP.with(|a| a.get().copied()) else {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    };
    unsafe {
        match msg {
            WM_TIMER => tick(app, hwnd),
            WM_HOTKEY => command(app, hwnd, wp as u32),
            WM_MOUSEMOVE => {
                app.hover.set(true);
                app.hot.set(button_at(app, lp));
                refresh(app, hwnd);
            }
            WM_LBUTTONDOWN => match button_at(app, lp) {
                Some(b) => command(app, hwnd, BUTTONS[b].0),
                None => {
                    ReleaseCapture();
                    SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as usize, 0);
                }
            },
            WM_ENTERSIZEMOVE => app.dragging.set(true),
            WM_MOVE if app.dragging.get() => {
                let mut r = std::mem::zeroed();
                GetWindowRect(hwnd, &mut r);
                app.pos.set((r.left, r.top + bar_offset(app)));
            }
            WM_RBUTTONUP => menu(app, hwnd),
            WM_TRAY if lp as u32 == WM_RBUTTONUP => menu(app, hwnd),
            WM_TRAY if lp as u32 == WM_LBUTTONUP => open_manager(app, 0),
            WM_SHOW_AGAIN => open_manager(app, 0),
            WM_COMMAND_ID => command(app, hwnd, wp as u32),
            WM_SETTING => {
                if let Some(key) = KEYS.get(wp) {
                    set(app, hwnd, *key, lp as i32);
                }
            }
            WM_ATTACH_PID if wp == 0 => forget_game(app),
            WM_ATTACH_PID => drop(choose_game(app, wp as u32)),
            WM_SUSPEND_KEYS => {
                if app.keys_suspended.replace(Some(Instant::now())).is_none() {
                    unregister_hotkeys(hwnd);
                }
            }
            WM_EXITSIZEMOVE => {
                app.dragging.set(false);
                let (x, y) = app.pos.get();
                set(app, hwnd, Key::X, x);
                set(app, hwnd, Key::Y, y);
                refresh(app, hwnd);
            }
            WM_DISPLAYCHANGE => {
                keep_on_screen(app);
                app.view.replace(None);
                refresh(app, hwnd);
            }
            WM_DPICHANGED => refresh(app, hwnd),
            WM_ENDSESSION if wp != 0 => finish(app, "Windows tắt/đăng xuất"),
            WM_DESTROY => {
                tray(app, hwnd, NIM_DELETE, None);
                show_in_rtss(app, None);
                save_if_dirty(app);
                app.state.quit.store(1, Relaxed);
                finish(app, "Thoát app");
                PostQuitMessage(0);
            }
            m if m == app.taskbar_created => tray(app, hwnd, NIM_ADD, None),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
    0
}

fn finish(app: &App, why: &str) {
    if let Some(h) = app.worker.borrow_mut().take() {
        let _ = app.tx.send(Msg::Quit(why.into()));
        let _ = h.join();
    }
}

fn command(app: &App, hwnd: HWND, id: u32) {
    let flash = |s| app.flash.set(Some((s, Instant::now() + Duration::from_millis(1500))));
    let log = |k, s: String| drop(app.tx.send(Msg::Log(k, s)));
    match id {
        PAUSE => {
            let mut t = app.shared.timer.lock().unwrap();
            if t.begun {
                t.toggle();
                log("TIMER", if t.paused() { "Tạm dừng" } else { "Tiếp tục" }.into());
            } else {
                drop(t);
                begin(app);
            }
        }
        RESET => {
            *app.shared.last_crash.lock().unwrap() = None;
            // With a game chosen the clock always tells how long that has been running.
            let timer = match app.game_started.get() {
                0 if app.game.borrow().is_some() => Timer::idle(),
                0 => Timer::start(),
                started => Timer::since(started),
            };
            new_session(app, timer);
        }
        END => {
            if end_session(app, "Kết thúc phiên") {
                flash("Ended");
            }
        }
        MARK => {
            let fg = if app.on(Key::RecordForeground) { process_name(foreground_pid()) } else { None };
            log("MARK", format!("Đánh dấu bug{}", fg.map_or(String::new(), |f| format!(" (cửa sổ: {f})"))));
            app.marks.set(app.marks.get() + 1);
            flash("Marked");
        }
        ATTACH => flash(if choose_game(app, foreground_pid()) { "Attached" } else { "Failed" }),
        LOCK => set(app, hwnd, Key::Locked, 1 - app.get(Key::Locked)),
        OVERLAY => set(app, hwnd, Key::Overlay, 1 - app.get(Key::Overlay)),
        DISMISS_COVERED => app.state.covered.store(0, Relaxed),
        DISMISS_CRASH => *app.shared.last_crash.lock().unwrap() = None,
        _ if (OPEN..OPEN + 10).contains(&id) => open_manager(app, id - OPEN),
        MENU => return menu(app, hwnd),
        QUIT => {
            unsafe { DestroyWindow(hwnd) };
        }
        _ => {}
    }
    if id != QUIT {
        refresh(app, hwnd);
    }
}

fn menu(app: &App, hwnd: HWND) {
    if app.menu_open.replace(true) {
        return;
    }
    let id = unsafe {
        let m = CreatePopupMenu();
        let add = |id: u32, text: &str, checked: bool| {
            let key = HOTKEY_COMMANDS.iter().position(|c| *c == id).map_or(0, |i| app.state.hotkeys[i].load(Relaxed));
            let text = if key != 0 { format!("{text}\t{}", hotkey_name(key)) } else { text.to_string() };
            AppendMenuW(m, MF_STRING | if checked { MF_CHECKED } else { 0 }, id as usize, wide(&text).as_ptr());
        };
        let sep = || {
            AppendMenuW(m, MF_SEPARATOR, 0, null());
        };
        let t = *app.shared.timer.lock().unwrap();
        add(OPEN, "Mở FPSense", false);
        SetMenuDefaultItem(m, OPEN, 0);
        sep();
        add(OVERLAY, "Hiện overlay", app.on(Key::Overlay));
        add(LOCK, "Khóa, click xuyên qua", app.on(Key::Locked));
        sep();
        add(PAUSE, if !t.begun { "Bắt đầu" } else if t.paused() { "Tiếp tục" } else { "Tạm dừng" }, false);
        add(RESET, "Reset (phiên mới)", false);
        add(END, "Kết thúc phiên", false);
        if !t.begun {
            EnableMenuItem(m, END, MF_BYCOMMAND | MF_GRAYED);
        }
        add(MARK, "Đánh dấu bug", false);
        sep();
        add(OPEN + TAB_HISTORY, "Lịch sử lỗi", false);
        add(QUIT, "Thoát hẳn", false);

        let mut p = POINT { x: 0, y: 0 };
        GetCursorPos(&mut p);
        // Without this the menu would not close when clicking elsewhere.
        SetForegroundWindow(hwnd);
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, p.x, p.y, 0, hwnd, null());
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(m);
        id as u32
    };
    app.menu_open.set(false);
    if id != 0 {
        command(app, hwnd, id);
    }
}

fn tick(app: &App, hwnd: HWND) {
    watch_game(app);
    measure(app);
    watch_fullscreen(app);
    if app.hover.get() && !app.dragging.get() && !app.menu_open.get() {
        let mut p = POINT { x: 0, y: 0 };
        unsafe {
            GetCursorPos(&mut p);
            if WindowFromPoint(p) != hwnd {
                app.hover.set(false);
                app.hot.set(None);
            }
        }
    }
    refresh(app, hwnd);
    save_if_dirty(app);
    if app.keys_suspended.get().is_some_and(|t| t.elapsed() > Duration::from_secs(1)) {
        app.keys_suspended.set(None);
        register_hotkeys(app, hwnd, false);
    }
    // Games may put themselves above other topmost windows; go back on top, but not over our menu.
    if app.on(Key::Overlay) && !app.menu_open.get() {
        unsafe { SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER) };
    }
    // Windows drops notifications while a game is in exclusive fullscreen, so keep them until then.
    let notice = if app.exclusive.get().0 > 0 { None } else { app.shared.notice.lock().unwrap().take() };
    if let Some(text) = notice {
        tray(app, hwnd, NIM_MODIFY, Some(&text));
    }
}

/// Rebuilds the view and redraws only when something visible changed.
fn refresh(app: &App, hwnd: HWND) {
    let t = *app.shared.timer.lock().unwrap();
    if app.flash.get().is_some_and(|(_, until)| Instant::now() > until) {
        app.flash.set(None);
    }
    let paused = t.paused();
    let cell = |label, value, tone| Box_ { label, value, tone, narrow: false };
    // The first label doubles as feedback for hotkeys and as the hint for the hovered button.
    let hint = app.hot.get().map(|b| if b == 0 && paused { "Resume" } else { BUTTONS[b].1 });
    let closed = paused && app.game.borrow().is_some() && app.game_started.get() == 0;
    let idle = if closed { if t.begun { "Closed" } else { "Waiting" } } else if !t.begun { "Ready" } else if paused { "Paused" } else { "Elapsed" };
    let label = app.flash.get().map(|f| f.0).or(hint).unwrap_or(idle);
    let mut cells = vec![cell(label, elapsed(t.elapsed()), if paused { Tone::Dim } else { Tone::Normal })];
    let layout = LAYOUTS[app.get(Key::Layout) as usize].0;
    if layout != Layout::Compact {
        if app.on(Key::ShowStarted) {
            cells.push(cell("Started", if t.begun { hms(t.started) } else { "--:--:--".into() }, Tone::Normal));
        }
        if app.on(Key::Metrics) {
            cells.extend(metric_cells(&app.shared.sample.lock().unwrap(), |k| app.on(k)));
        }
        if app.on(Key::ShowMarks) && app.marks.get() > 0 {
            cells.push(cell("Marks", app.marks.get().to_string(), Tone::Normal));
        }
    }
    let errors = app.shared.errors.load(Relaxed);
    let crash = *app.shared.last_crash.lock().unwrap();
    if app.shared.log_failed.load(Relaxed) {
        cells.push(cell("Log file", "FAIL".into(), Tone::Alert));
    } else if !app.on(Key::ShowErrors) {
    } else if errors > 0 {
        cells.push(cell("Errors", errors.to_string(), Tone::Alert));
    } else if let Some(tag) = crash {
        cells.push(cell("Last run", tag.into(), Tone::Alert));
    }

    let seen = app.alerts.replace((errors, crash.is_some()));
    if errors > seen.0 || (crash.is_some() && !seen.1) {
        if app.on(Key::Pulse) && app.on(Key::Overlay) {
            app.pulse.set(Some(Instant::now()));
            unsafe { SetTimer(hwnd, 1, 33, None) };
        }
        if app.on(Key::Sound) {
            unsafe { MessageBeep(MB_ICONERROR) };
        }
        let quiet = app.last_notice.get().is_some_and(|t| t.elapsed() < Duration::from_secs(10));
        if errors > seen.0 && app.on(Key::Notify) && !quiet {
            app.last_notice.set(Some(Instant::now()));
            *app.shared.notice.lock().unwrap() = Some(app.shared.last_error.lock().unwrap().clone());
        }
    }
    let s = app.state;
    s.elapsed.store(t.elapsed(), Relaxed);
    s.started.store(if t.begun { t.started } else { 0 }, Relaxed);
    s.paused.store(paused as u32, Relaxed);
    s.errors.store(errors, Relaxed);
    s.marks.store(app.marks.get(), Relaxed);
    s.crash.store(crash.map_or(0, |c| if c == "BSOD" { 1 } else { 2 }), Relaxed);
    s.log_failed.store(app.shared.log_failed.load(Relaxed) as u32, Relaxed);
    show_in_rtss(app, app.on(Key::Rtss).then(|| rtss_text(&cells, layout)));
    if !app.on(Key::Overlay) {
        app.view.replace(None);
        return;
    }
    let mut pulse = 0;
    if let Some(start) = app.pulse.get() {
        let k = start.elapsed().as_secs_f32() / PULSE.as_secs_f32();
        if k < 1.0 {
            // Three beats, fading out.
            pulse = ((k * 3.0 * std::f32::consts::PI).sin().abs() * (1.0 - k) * 255.0) as u8;
        } else {
            app.pulse.set(None);
            unsafe { SetTimer(hwnd, 1, 100, None) };
        }
    }

    let graphs = if layout == Layout::Compact || !app.on(Key::Metrics) {
        Vec::new()
    } else {
        graphs(&app.recent.borrow(), s.ram_total_mb.load(Relaxed) as f32, |k| app.on(k))
    };
    let mut view = View {
        cells,
        graphs,
        scale: app.get(Key::Scale) as f32 / 100.0 * unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0,
        theme: app.get(Key::Theme) as usize,
        vertical: layout == Layout::Column,
        opacity: app.get(Key::Opacity) as u32,
        paused,
        bar: Bar::Hidden,
        wide_bar: layout == Layout::Row && app.on(Key::ShowStarted),
        hot: app.hot.get(),
        pulse,
    };
    if app.hover.get() && !app.on(Key::Locked) && app.on(Key::HoverBar) {
        let old = app.view.borrow().as_ref().map_or(Bar::Hidden, |v| v.bar);
        // Do not move the bar around under the cursor.
        view.bar = if old != Bar::Hidden { old } else { bar_side(app, &view) };
    }
    if app.view.borrow().as_ref() != Some(&view) {
        app.view.replace(Some(view));
        present(app, hwnd);
    }
}

/// Overlay graphs for the measurements that are switched on.
pub fn graphs(recent: &[Sample], ram_total_mb: f32, on: impl Fn(Key) -> bool) -> Vec<Graph> {
    if !on(Key::Graph) {
        return Vec::new();
    }
    let graph = |label, get: fn(&Sample) -> Option<f32>, range: Option<(f32, f32)>, text: &dyn Fn(f32) -> String, alert| {
        let values: Vec<_> = recent.iter().map(get).collect();
        let max = values.iter().flatten().copied().reduce(f32::max);
        // Low frame rates are the interesting ones, high values for everything else.
        let (word, worst) = match range {
            None => ("min", values.iter().flatten().copied().reduce(f32::min)),
            Some(_) => ("max", max),
        };
        let (lo, hi) = range.unwrap_or((0.0, nice(max.unwrap_or(0.0))));
        let points = values.iter().map(|v| v.map(|v| ((v - lo) / (hi - lo).max(1.0)).clamp(0.0, 1.0))).collect();
        Graph { label, note: worst.map_or(String::new(), |v| format!("{word} {}", text(v))), points, alert }
    };
    let pct = |v: f32| format!("{v:.0}%");
    let hot = recent.last().and_then(|s| s.gpu_temp).is_some_and(|t| t >= HOT);
    let mut out = Vec::new();
    if on(Key::Fps) && on(Key::GraphFps) {
        out.push(graph("FPS", |s| s.fps, None, &|v| format!("{v:.0}"), false));
    }
    if on(Key::GraphCpu) {
        out.push(graph("CPU", |s| s.cpu, Some((0.0, 100.0)), &pct, false));
    }
    if on(Key::GraphRam) {
        out.push(graph("RAM", |s| s.ram_mb, Some((0.0, ram_total_mb)), &|v| format!("{:.1}G", v / 1024.0), false));
    }
    if on(Key::GraphGpu) {
        out.push(graph("GPU", |s| s.gpu, Some((0.0, 100.0)), &pct, false));
    }
    if on(Key::GraphTemp) {
        out.push(graph("Temp", |s| s.gpu_temp, Some((20.0, 100.0)), &|v| format!("{v:.0}°C"), hot));
    }
    out
}

/// Rounds an axis end up to 1, 2, 2.5 or 5 times a power of ten.
pub fn nice(max: f32) -> f32 {
    let p = 10f32.powf(max.max(1.0).log10().floor());
    [1.0, 2.0, 2.5, 5.0, 10.0].iter().map(|k| k * p).find(|v| *v >= max).unwrap_or(max)
}

/// The clock on the first line and the measurements below, or one cell per line.
fn rtss_text(cells: &[Box_], layout: Layout) -> String {
    // RTSS draws a plain ASCII font.
    let one = |c: &Box_| format!("{} {}", c.label, c.value.replace('°', ""));
    if layout == Layout::Column {
        return cells.iter().map(one).collect::<Vec<_>>().join("\n");
    }
    let line = |narrow| cells.iter().filter(|c| c.narrow == narrow).map(one).collect::<Vec<_>>().join("  ");
    format!("{}\n{}", line(false), line(true)).trim_end().to_string()
}

/// Passes the text on when it changed, and every second in case RTSS was restarted.
fn show_in_rtss(app: &App, text: Option<String>) {
    let mut last = app.rtss.borrow_mut();
    let Some(text) = text else {
        if last.take().is_some() {
            // Another writer holds the memory only for a moment.
            for _ in 0..20 {
                if rtss::show(None) != Err(rtss::Error::Busy) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        return app.state.rtss.store(RTSS_OFF, Relaxed);
    };
    if last.as_ref().is_some_and(|(t, at)| *t == text && at.elapsed() < Duration::from_secs(1)) {
        return;
    }
    let status = match rtss::show(Some(&text)) {
        Err(rtss::Error::Busy) => return,
        Ok(()) => RTSS_SHOWN,
        Err(rtss::Error::NotRunning) => RTSS_NOT_RUNNING,
        Err(rtss::Error::Unusable) => RTSS_UNUSABLE,
    };
    app.state.rtss.store(status, Relaxed);
    *last = Some((text, Instant::now()));
}

/// Whether the overlay's text can be found on the screen. `None` if that cannot be told.
///
/// Exclusive fullscreen bypasses the compositor, so the overlay is missing from a capture as well.
fn overlay_on_screen(app: &App) -> Option<bool> {
    let (w, h, drawn) = app.view.borrow().as_ref().map(|v| (v.size().0, v.size().1, v.draw()))?;
    let (x, y) = (app.pos.get().0, app.pos.get().1 - bar_offset(app));
    let mut seen = vec![0u32; drawn.len()];
    let ok = unsafe {
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = -h;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        let screen = GetDC(null_mut());
        let dc = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(dc, bmp);
        let copied = BitBlt(dc, 0, 0, w, h, screen, x, y, SRCCOPY) != 0;
        SelectObject(dc, old);
        let lines = GetDIBits(dc, bmp, 0, h as u32, seen.as_mut_ptr() as _, &mut bi, DIB_RGB_COLORS);
        DeleteObject(bmp);
        DeleteDC(dc);
        ReleaseDC(null_mut(), screen);
        copied && lines == h
    };
    // A failed capture is what exclusive fullscreen may cause too.
    if ok { matches(&drawn, &seen) } else { Some(false) }
}

/// Compares the opaque pixels, which is the text; the panel lets the game shine through.
fn matches(drawn: &[u32], seen: &[u32]) -> Option<bool> {
    let near = |a: u32, b: u32| (0..3).all(|i| ((a >> (i * 8) & 0xFF) as i32 - (b >> (i * 8) & 0xFF) as i32).abs() <= 48);
    let text = drawn.iter().zip(seen).filter(|(d, _)| **d >> 24 == 255 && !near(**d, 0));
    let (all, hits) = text.fold((0, 0), |(all, hits), (d, s)| (all + 1, hits + near(*d, *s) as u32));
    // The clock may have moved on between drawing and looking.
    (all > 0).then_some(hits * 2 > all)
}

/// Tells once per game that its exclusive fullscreen hides the overlay.
fn watch_fullscreen(app: &App) {
    let (seconds, checked) = app.exclusive.get();
    if checked.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
        return;
    }
    let mut state = 0;
    let exclusive = unsafe { SHQueryUserNotificationState(&mut state) } == 0 && state == QUNS_RUNNING_D3D_FULL_SCREEN;
    let seconds = if exclusive { seconds + 1 } else { 0 };
    app.exclusive.set((seconds, Some(Instant::now())));
    // Twice in a row, so that a game just passing through that mode while starting does not count.
    if seconds < 2 || !app.on(Key::Overlay) || app.state.rtss.load(Relaxed) == RTSS_SHOWN {
        return;
    }
    let pid = foreground_pid();
    if pid == 0 || app.warned.borrow().contains(&pid) {
        return;
    }
    // Windows also reports this for games it quietly runs composited, where the overlay is fine.
    if overlay_on_screen(app) == Some(true) {
        return;
    }
    app.warned.borrow_mut().push(pid);
    app.state.covered.store(pid, Relaxed);
    let name = process_name(pid).filter(|_| app.on(Key::RecordForeground)).unwrap_or("Game".into());
    warn(&app.shared, &app.tx, format!("{name} chạy fullscreen độc quyền nên overlay bị che. Chuyển game sang Borderless hoặc bật \"Hiện qua RTSS\"."));
    if app.on(Key::Sound) {
        unsafe { MessageBeep(MB_ICONWARNING) };
    }
}

/// Overlay cells for the measurements that are switched on.
pub fn metric_cells(s: &Sample, on: impl Fn(Key) -> bool) -> Vec<Box_> {
    let hot = s.gpu_temp.is_some_and(|t| t >= HOT);
    let text = |v: Option<f32>, f: &dyn Fn(f32) -> String| v.map_or("--".into(), f);
    let pct = |v: f32| format!("{v:.0}%");
    [
        (on(Key::Fps) && on(Key::ShowFps), "FPS", text(s.fps, &|v| format!("{v:.0}")), false),
        (on(Key::ShowCpu), "CPU", text(s.cpu, &pct), false),
        (on(Key::ShowRam), "RAM", text(s.ram_mb, &|v| format!("{:.1}G", v / 1024.0)), false),
        (on(Key::ShowGpu), "GPU", text(s.gpu, &pct), false),
        (on(Key::ShowTemp), "Temp", text(s.gpu_temp, &|v| format!("{v:.0}°C")), hot),
    ]
    .into_iter()
    .filter(|c| c.0)
    .map(|(_, label, value, alert)| Box_ { label, value, tone: if alert { Tone::Alert } else { Tone::Normal }, narrow: true })
    .collect()
}

fn bar_side(app: &App, v: &View) -> Bar {
    let ((x, y), (w, h)) = (app.pos.get(), v.panel());
    let r = RECT { left: x, top: y, right: x + w, bottom: y + h };
    let mut mi: MONITORINFO = unsafe { std::mem::zeroed() };
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    unsafe { GetMonitorInfoW(MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST), &mut mi) };
    if r.bottom + v.bar_height() > mi.rcMonitor.bottom { Bar::Above } else { Bar::Below }
}

/// How far the window reaches above the panel.
fn bar_offset(app: &App) -> i32 {
    app.view.borrow().as_ref().map_or(0, |v| if v.bar == Bar::Above { v.bar_height() } else { 0 })
}

fn button_at(app: &App, lp: LPARAM) -> Option<usize> {
    let (x, y) = (lp as i16 as i32, (lp >> 16) as i16 as i32);
    app.view.borrow().as_ref()?.button_at(x, y)
}

/// Draws the current view and hands it to the compositor, position included.
fn present(app: &App, hwnd: HWND) {
    let offset = bar_offset(app);
    let (w, h, px) = match &*app.view.borrow() {
        Some(v) => (v.size().0, v.size().1, v.draw()),
        None => return,
    };
    let (x, y) = app.pos.get();
    unsafe {
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = -h;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        let mut bits = null_mut();
        let bmp = CreateDIBSection(null_mut(), &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bmp.is_null() {
            app.view.replace(None); // try again on the next tick
            return;
        }
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
        let dc = CreateCompatibleDC(null_mut());
        let old = SelectObject(dc, bmp);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let (dst, src, size) = (POINT { x, y: y - offset }, POINT { x: 0, y: 0 }, SIZE { cx: w, cy: h });
        let ok = UpdateLayeredWindow(hwnd, null_mut(), &dst, &size, dc, &src, 0, &blend, ULW_ALPHA);
        SelectObject(dc, old);
        DeleteDC(dc);
        DeleteObject(bmp);
        if ok == 0 {
            app.view.replace(None);
        }
    }
}

fn apply_style(app: &App, hwnd: HWND) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let t = WS_EX_TRANSPARENT as isize;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, if app.on(Key::Locked) { ex | t } else { ex & !t });
    }
}

/// Brings the overlay back if its monitor is gone.
fn keep_on_screen(app: &App) {
    let (x, y) = app.pos.get();
    let r = RECT { left: x, top: y, right: x + 60, bottom: y + 30 };
    if unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONULL) }.is_null() {
        app.pos.set((40, 40));
    }
}

fn tray(app: &App, hwnd: HWND, action: NOTIFY_ICON_MESSAGE, notice: Option<&str>) {
    fn put(dst: &mut [u16], s: &str) {
        let max = dst.len() - 1;
        for (d, c) in dst[..max].iter_mut().zip(s.encode_utf16()) {
            *d = c;
        }
    }
    unsafe {
        let mut n: NOTIFYICONDATAW = std::mem::zeroed();
        n.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        n.hWnd = hwnd;
        n.uID = 1;
        n.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        n.uCallbackMessage = WM_TRAY;
        n.hIcon = app.tray.get();
        // The struct may be packed on some targets, so fill copies of the arrays.
        let mut tip = [0u16; 128];
        put(&mut tip, "FPSense");
        n.szTip = tip;
        if let Some(text) = notice {
            n.uFlags |= NIF_INFO;
            let (mut info, mut title) = ([0u16; 256], [0u16; 64]);
            put(&mut info, text);
            put(&mut title, "FPSense");
            n.szInfo = info;
            n.szInfoTitle = title;
            n.dwInfoFlags = NIIF_WARNING;
        }
        Shell_NotifyIconW(action, &n);
    }
}

pub fn shell(verb: &str, file: &str, args: Option<&str>) {
    let args = args.map(wide);
    unsafe {
        ShellExecuteW(
            null_mut(),
            wide(verb).as_ptr(),
            wide(file).as_ptr(),
            args.as_ref().map_or(null(), |a| a.as_ptr()),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn message_box(text: &str, icon: MESSAGEBOX_STYLE) {
    unsafe { MessageBoxW(null_mut(), wide(text).as_ptr(), wide("FPSense").as_ptr(), icon) };
}

/// Runs elevated, as a separate short-lived process.
pub fn collect_dumps(dir: &Path) {
    match session::copy_minidumps(dir, 0) {
        Ok(v) if v.is_empty() => message_box("Không có minidump mới.", MB_ICONINFORMATION),
        Ok(v) => message_box(&format!("Đã lưu vào {}:\n{}", dir.display(), v.join("\n")), MB_ICONINFORMATION),
        Err(e) => message_box(&format!("Không lấy được minidump: {e}"), MB_ICONERROR),
    }
}

pub fn dumps_disabled() -> bool {
    let (mut v, mut len) = (0u32, 4u32);
    let err = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide("SYSTEM\\CurrentControlSet\\Control\\CrashControl").as_ptr(),
            wide("CrashDumpEnabled").as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            &mut v as *mut u32 as _,
            &mut len,
        )
    };
    err == 0 && v == 0
}

/// `logs` next to the exe, or under %LOCALAPPDATA% when that is read-only.
pub fn data_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("logs")));
    let local = std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("FPSense").join("logs"));
    [exe, local].into_iter().flatten().find(|d| {
        let probe = d.join(".write-test");
        let ok = std::fs::create_dir_all(d).is_ok() && std::fs::write(&probe, b"").is_ok();
        let _ = std::fs::remove_file(probe);
        ok
    })
}

fn save_if_dirty(app: &App) {
    if app.dirty.replace(false) {
        if app.cfg.borrow().save(&app.dir).is_err() {
            app.shared.log_failed.store(true, Relaxed);
        }
        app.state.revision.fetch_add(1, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtss_text_follows_the_layout() {
        let cell = |label, value: &str, narrow| Box_ { label, value: value.into(), tone: Tone::Normal, narrow };
        let cells = [cell("Elapsed", "0:00:32", false), cell("CPU", "40%", true), cell("Temp", "71°C", true), cell("Errors", "1", false)];
        assert_eq!(rtss_text(&cells, Layout::Row), "Elapsed 0:00:32  Errors 1\nCPU 40%  Temp 71C");
        assert_eq!(rtss_text(&cells[..2], Layout::Column), "Elapsed 0:00:32\nCPU 40%");
        assert_eq!(rtss_text(&cells[..1], Layout::Compact), "Elapsed 0:00:32");
    }

    #[test]
    fn graphs_scale_and_name_the_worst_value() {
        let s = |fps: f32, temp| Sample { fps: Some(fps), gpu_temp: Some(temp), ram_mb: Some(8192.0), ..Default::default() };
        let recent = [s(144.0, 60.0), Sample::default(), s(50.0, 90.0)];
        let all = graphs(&recent, 16384.0, |_| true);
        assert_eq!(all.iter().map(|g| g.label).collect::<Vec<_>>(), ["FPS", "CPU", "RAM", "GPU", "Temp"]);
        assert_eq!((all[0].note.as_str(), &all[0].points), ("min 50", &vec![Some(0.72), None, Some(0.25)]));
        assert_eq!((all[1].note.as_str(), all[2].note.as_str(), all[2].points[0]), ("", "max 8.0G", Some(0.5)));
        assert_eq!((all[4].note.as_str(), all[4].alert, all[4].points[0]), ("max 90°C", true, Some(0.5)));
        assert_eq!(graphs(&recent, 0.0, |k| k != Key::Fps).len(), 4);
        assert!(graphs(&recent, 0.0, |k| k != Key::Graph).is_empty());
    }

    #[test]
    fn recognises_the_overlay() {
        let view = View { cells: vec![Box_ { label: "Elapsed", value: "0:00:32".into(), tone: Tone::Normal, narrow: false }], graphs: Vec::new(), scale: 1.0, theme: 0, vertical: false, opacity: 90, paused: false, bar: Bar::Hidden, wide_bar: false, hot: None, pulse: 0 };
        let drawn = view.draw();
        // Text stays, the panel mixes with the game.
        let screen: Vec<u32> = drawn.iter().map(|p| if p >> 24 == 255 { *p } else { 0x60_8040 }).collect();
        assert_eq!(matches(&drawn, &screen), Some(true));
        assert_eq!(matches(&drawn, &vec![0; drawn.len()]), Some(false));
        assert_eq!(matches(&drawn, &vec![0x60_8040; drawn.len()]), Some(false));
        assert_eq!(matches(&[0; 4], &[0; 4]), None);
    }
}
