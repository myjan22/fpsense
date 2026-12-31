//! Link between the core process (recorder and overlay) and the manager window.
//!
//! They are separate processes on purpose: a GPU driver reset can take down any process that
//! renders with the GPU, and the recorder has to survive exactly that.
//! State flows out through shared memory, commands flow in as window messages.

use crate::config::{HOTKEYS, Key};
use crate::perf::Sample;
use crate::util::{now_ms, wide};
use std::path::{Path, PathBuf};
use std::ptr::null;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU32, Ordering::Relaxed};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const WM_COMMAND_ID: u32 = WM_APP + 3;
pub const WM_SETTING: u32 = WM_APP + 4;
/// Chooses the game by process id; 0 means none.
pub const WM_ATTACH_PID: u32 = WM_APP + 5;
/// Sent repeatedly while a new hotkey is being recorded.
pub const WM_SUSPEND_KEYS: u32 = WM_APP + 6;

pub const PAUSE: u32 = 1;
pub const RESET: u32 = 2;
pub const MARK: u32 = 3;
pub const ATTACH: u32 = 4;
pub const LOCK: u32 = 5;
pub const OVERLAY: u32 = 6;
pub const HOTKEY_COMMANDS: [u32; HOTKEYS.len()] = [PAUSE, RESET, END, MARK, ATTACH, LOCK, OVERLAY];
pub const MENU: u32 = 7;
pub const QUIT: u32 = 8;
pub const DISMISS_CRASH: u32 = 9;
pub const DISMISS_COVERED: u32 = 10;
pub const END: u32 = 11;
/// OPEN + n opens the manager window on tab n.
pub const OPEN: u32 = 20;
pub const TAB_PERF: u32 = 1;
pub const TAB_HISTORY: u32 = 5;

/// A measurement that is not available.
pub const NONE: i32 = -1;

pub const GAME_NONE: u32 = 0;
pub const GAME_RUNNING: u32 = 1;
/// Chosen but not running.
pub const GAME_CLOSED: u32 = 2;

/// Values of `State::rtss`.
pub const RTSS_OFF: u32 = 0;
pub const RTSS_SHOWN: u32 = 1;
pub const RTSS_NOT_RUNNING: u32 = 2;
pub const RTSS_UNUSABLE: u32 = 3;

/// Values of `State::fps_status`.
pub const FPS_OFF: u32 = 0;
/// Waiting for the administrator prompt.
pub const FPS_ASKING: u32 = 1;
pub const FPS_RUNNING: u32 = 2;
pub const FPS_DECLINED: u32 = 3;
pub const FPS_ERROR: u32 = 4;

/// All zeroes is a valid initial state: measurements only count while their `beat` is recent.
#[repr(C)]
pub struct State {
    pub elapsed: AtomicI64,
    /// 0 until the timer has been started.
    pub started: AtomicI64,
    pub paused: AtomicU32,
    pub errors: AtomicU32,
    pub marks: AtomicU32,
    /// 0 none, 1 BSoD, 2 power loss.
    pub crash: AtomicU32,
    pub log_failed: AtomicU32,
    /// Set when the core exits on purpose.
    pub quit: AtomicU32,
    /// Bumped whenever the settings file was rewritten.
    pub revision: AtomicU32,
    /// Tab the manager should switch to, plus one.
    pub goto_tab: AtomicU32,
    /// Hotkeys as actually registered; 0 when that failed.
    pub hotkeys: [AtomicI32; HOTKEYS.len()],
    /// Bumped whenever a session starts or ends.
    pub session: AtomicU32,
    /// The game: the attached process, else the one in the foreground.
    pub target_pid: AtomicU32,
    /// `GAME_*`; the name is in `game_file`.
    pub game: AtomicU32,

    /// `RTSS_*`
    pub rtss: AtomicU32,
    /// Last process seen in exclusive fullscreen, which hides the overlay; 0 if none.
    pub covered: AtomicU32,

    /// Written by `--sensors`; the core clears `want` to stop it.
    pub sensors_want: AtomicU32,
    pub sensors_beat: AtomicI64,
    /// Tenths of a percent.
    pub cpu: AtomicI32,
    pub ram_mb: AtomicI32,
    pub ram_total_mb: AtomicI32,
    pub gpu: AtomicI32,
    pub gpu_temp: AtomicI32,
    pub vram_mb: AtomicI32,
    pub vram_total_mb: AtomicI32,
    pub game_cpu: AtomicI32,
    pub game_ram_mb: AtomicI32,

    /// Written by `--fps`.
    pub fps_want: AtomicU32,
    pub fps_beat: AtomicI64,
    pub fps_status: AtomicU32,
    pub fps_error: AtomicU32,
    /// Tenths of a frame per second, and of a millisecond.
    pub fps: AtomicI32,
    pub low: AtomicI32,
    pub worst: AtomicI32,
}

impl State {
    /// Current measurements, leaving out those whose process stopped reporting.
    pub fn sample(&self) -> Sample {
        let now = now_ms();
        let get = |beat: &AtomicI64, v: &AtomicI32, div: f32| {
            let v = v.load(Relaxed);
            (now - beat.load(Relaxed) < 4000 && v != NONE).then(|| v as f32 / div)
        };
        let (s, f) = (&self.sensors_beat, &self.fps_beat);
        Sample {
            fps: get(f, &self.fps, 10.0),
            low: get(f, &self.low, 10.0),
            worst: get(f, &self.worst, 10.0),
            cpu: get(s, &self.cpu, 10.0),
            ram_mb: get(s, &self.ram_mb, 1.0),
            gpu: get(s, &self.gpu, 1.0),
            gpu_temp: get(s, &self.gpu_temp, 1.0),
            vram_mb: get(s, &self.vram_mb, 1.0),
            game: String::new(),
            game_cpu: get(s, &self.game_cpu, 10.0),
            game_ram_mb: get(s, &self.game_ram_mb, 1.0),
        }
    }

    pub fn fps_alive(&self) -> bool {
        now_ms() - self.fps_beat.load(Relaxed) < 4000
    }
}

static INSTANCE: OnceLock<String> = OnceLock::new();

/// Elevated processes do not inherit the environment, so they get the instance as an argument.
pub fn set_instance(name: String) {
    let _ = INSTANCE.set(name);
}

/// Suffix that keeps a test instance apart from the one in use.
pub fn instance() -> &'static str {
    INSTANCE.get_or_init(|| std::env::var("FPSENSE_INSTANCE").unwrap_or_default())
}

pub fn trace_name() -> String {
    format!("FPSenseFps{}", instance())
}

pub fn overlay_class() -> Vec<u16> {
    wide(&format!("FPSenseOverlay{}", instance()))
}

pub fn manager_title() -> String {
    format!("FPSense{}", instance())
}

/// Takes the named lock for the lifetime of the process; false if another process has it.
pub fn single_instance(role: &str) -> bool {
    let name = wide(&format!("Local\\FPSense{role}{}", instance()));
    unsafe {
        windows_sys::Win32::System::Threading::CreateMutexW(null(), 0, name.as_ptr());
        GetLastError() != ERROR_ALREADY_EXISTS
    }
}

/// Waits until no process holds the lock, or gives up after a while.
pub fn wait_for_exit(role: &str) {
    use windows_sys::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    let name = wide(&format!("Local\\FPSense{role}{}", instance()));
    for _ in 0..300 {
        unsafe {
            let h = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr());
            if h.is_null() {
                return;
            }
            CloseHandle(h);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Maps the shared state for the lifetime of the process.
pub fn state() -> Option<&'static State> {
    let name = wide(&format!("Local\\FPSenseState5{}", instance()));
    unsafe {
        let h = CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE, 0, size_of::<State>() as u32, name.as_ptr());
        if h.is_null() {
            return None;
        }
        // SAFETY: page-aligned, zero-initialised, never unmapped, and only accessed through atomics.
        (MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, size_of::<State>()).Value as *const State).as_ref()
    }
}

pub fn core_window() -> HWND {
    unsafe { FindWindowW(overlay_class().as_ptr(), null()) }
}

/// Holds the exe name of the chosen game. Only the core writes it.
pub fn game_file(dir: &Path) -> PathBuf {
    dir.join("game.txt")
}

pub fn chosen_game(dir: &Path) -> Option<String> {
    let name = std::fs::read_to_string(game_file(dir)).ok()?.trim().to_string();
    (!name.is_empty()).then_some(name)
}

fn post(msg: u32, wp: usize, lp: isize) {
    let h = core_window();
    if !h.is_null() {
        unsafe { PostMessageW(h, msg, wp, lp) };
    }
}

pub fn command(id: u32) {
    post(WM_COMMAND_ID, id as usize, 0);
}

pub fn set(key: Key, value: i32) {
    post(WM_SETTING, key as usize, value as isize);
}

pub fn attach(pid: u32) {
    post(WM_ATTACH_PID, pid as usize, 0);
}

pub fn suspend_hotkeys() {
    post(WM_SUSPEND_KEYS, 0, 0);
}
