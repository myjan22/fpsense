//! Measuring processes. Both write into the shared state and end with the core.
//!
//! `--sensors` reads CPU, RAM and GPU. It is separate because it loads the GPU vendor's library,
//! which must not be able to take the recorder down.
//! `--fps` counts frames through Event Tracing for Windows, which needs administrator rights.
//! It listens to what Windows reports about presented frames; games are never touched.

use crate::ipc::{self, FPS_ERROR, FPS_RUNNING, NONE, State};
use crate::util::{now_ms, wide};
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::ptr::null;
use std::sync::Mutex;
use std::sync::atomic::Ordering::Relaxed;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Diagnostics::Etw::*;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::ProcessStatus::*;
use windows_sys::Win32::System::SystemInformation::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::core::GUID;

/// Handle used to notice that the core has ended.
fn open_core(pid: u32) -> Option<HANDLE> {
    let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    (!h.is_null()).then_some(h)
}

fn ended(h: HANDLE, wait_ms: u32) -> bool {
    unsafe { WaitForSingleObject(h, wait_ms) != WAIT_TIMEOUT }
}

// ---- CPU, RAM, GPU ----------------------------------------------------------------------------

pub fn main(core_pid: u32) {
    let (Some(state), Some(core)) = (ipc::state(), open_core(core_pid)) else { return };
    let nvml = Nvml::load();
    let mut cpu = system_times();
    let mut game: Option<(u32, HANDLE, u64)> = None;
    while !ended(core, 1000) && state.sensors_want.load(Relaxed) != 0 {
        let now = system_times();
        let total = now.1.saturating_sub(cpu.1);
        let busy = total.saturating_sub(now.0.saturating_sub(cpu.0));
        cpu = now;
        let pct = |part: u64| if total == 0 { NONE } else { (part * 1000 / total).min(1000) as i32 };
        state.cpu.store(pct(busy), Relaxed);

        let mut mem: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        mem.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 {
            state.ram_mb.store(((mem.ullTotalPhys - mem.ullAvailPhys) >> 20) as i32, Relaxed);
            state.ram_total_mb.store((mem.ullTotalPhys >> 20) as i32, Relaxed);
        }

        let (gpu, temp, vram) = nvml.as_ref().map_or((None, None, None), |n| n.read());
        state.gpu.store(gpu.map_or(NONE, |v| v as i32), Relaxed);
        state.gpu_temp.store(temp.map_or(NONE, |v| v as i32), Relaxed);
        state.vram_mb.store(vram.map_or(NONE, |v| (v.0 >> 20) as i32), Relaxed);
        state.vram_total_mb.store(vram.map_or(NONE, |v| (v.1 >> 20) as i32), Relaxed);

        // The game itself.
        let pid = state.target_pid.load(Relaxed);
        if game.is_none_or(|g| g.0 != pid) {
            if let Some(g) = game.take() {
                unsafe { CloseHandle(g.1) };
            }
            let h = if pid == 0 { std::ptr::null_mut() } else { unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) } };
            game = (!h.is_null()).then(|| (pid, h, process_time(h)));
            state.game_cpu.store(NONE, Relaxed);
        } else if let Some(g) = &mut game {
            let t = process_time(g.1);
            state.game_cpu.store(pct(t.saturating_sub(g.2)), Relaxed);
            g.2 = t;
        }
        state.game_ram_mb.store(game.and_then(|g| process_ram(g.1)).map_or(NONE, |b| (b >> 20) as i32), Relaxed);
        state.sensors_beat.store(now_ms(), Relaxed);
    }
}

fn ticks(f: FILETIME) -> u64 {
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
}

/// (idle, total) over all cores.
fn system_times() -> (u64, u64) {
    unsafe {
        let (mut i, mut k, mut u) = std::mem::zeroed();
        GetSystemTimes(&mut i, &mut k, &mut u);
        (ticks(i), ticks(k) + ticks(u)) // kernel time includes idle time
    }
}

fn process_time(h: HANDLE) -> u64 {
    unsafe {
        let (mut c, mut e, mut k, mut u) = std::mem::zeroed();
        if GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) == 0 { 0 } else { ticks(k) + ticks(u) }
    }
}

fn process_ram(h: HANDLE) -> Option<u64> {
    unsafe {
        let mut m: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        (K32GetProcessMemoryInfo(h, &mut m, size) != 0).then_some(m.WorkingSetSize as u64)
    }
}

type Device = *mut c_void;

/// NVIDIA's management library, part of the driver.
struct Nvml {
    device: Device,
    utilization: unsafe extern "C" fn(Device, *mut [u32; 2]) -> i32,
    temperature: unsafe extern "C" fn(Device, u32, *mut u32) -> i32,
    memory: unsafe extern "C" fn(Device, *mut [u64; 3]) -> i32,
}

impl Nvml {
    fn load() -> Option<Nvml> {
        unsafe {
            let lib = LoadLibraryExW(wide("nvml.dll").as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if lib.is_null() {
                return None;
            }
            let sym = |name: &[u8]| GetProcAddress(lib, name.as_ptr());
            // SAFETY: names and signatures as documented in nvml.h.
            let init: unsafe extern "C" fn() -> i32 = std::mem::transmute(sym(b"nvmlInit_v2\0")?);
            let first: unsafe extern "C" fn(u32, *mut Device) -> i32 = std::mem::transmute(sym(b"nvmlDeviceGetHandleByIndex_v2\0")?);
            let mut n = Nvml {
                device: std::ptr::null_mut(),
                utilization: std::mem::transmute::<_, unsafe extern "C" fn(Device, *mut [u32; 2]) -> i32>(sym(b"nvmlDeviceGetUtilizationRates\0")?),
                temperature: std::mem::transmute::<_, unsafe extern "C" fn(Device, u32, *mut u32) -> i32>(sym(b"nvmlDeviceGetTemperature\0")?),
                memory: std::mem::transmute::<_, unsafe extern "C" fn(Device, *mut [u64; 3]) -> i32>(sym(b"nvmlDeviceGetMemoryInfo\0")?),
            };
            (init() == 0 && first(0, &mut n.device) == 0).then_some(n)
        }
    }

    /// (usage %, temperature C, (used, total) bytes)
    fn read(&self) -> (Option<u32>, Option<u32>, Option<(u64, u64)>) {
        let (mut u, mut t, mut m) = ([0; 2], 0, [0; 3]);
        unsafe {
            let u = ((self.utilization)(self.device, &mut u) == 0).then_some(u[0]);
            let t = ((self.temperature)(self.device, 0, &mut t) == 0).then_some(t);
            let m = ((self.memory)(self.device, &mut m) == 0).then_some((m[2], m[0]));
            (u, t, m)
        }
    }
}

// ---- FPS --------------------------------------------------------------------------------------

/// Timestamps are in 100 ns.
const SECOND: i64 = 10_000_000;
/// Histogram of frame times in 0.1 ms steps, up to half a second.
const BINS: usize = 5000;

#[derive(Default)]
struct Track {
    recent: VecDeque<i64>,
    bins: Vec<u32>,
    frames: u64,
}

impl Track {
    fn add(&mut self, t: i64) {
        if let Some(last) = self.recent.back() {
            let dt = t - last;
            if dt <= 0 {
                return;
            }
            // Longer gaps are the game being minimised or loading, not a slow frame.
            if dt < 2 * SECOND {
                self.bins.resize(BINS, 0);
                self.bins[((dt / 1000) as usize).min(BINS - 1)] += 1;
                self.frames += 1;
            }
        }
        self.recent.push_back(t);
        while self.recent.front().is_some_and(|f| t - f > SECOND) {
            self.recent.pop_front();
        }
    }

    fn alive(&self, now: i64) -> bool {
        // Events arrive about a second late.
        self.recent.back().is_some_and(|t| now - t < 3 * SECOND)
    }

    /// (fps, longest frame in ms) over the last second of events.
    fn rate(&self) -> Option<(f32, f32)> {
        let (first, last) = (self.recent.front()?, self.recent.back()?);
        let worst = self.recent.iter().zip(self.recent.iter().skip(1)).map(|(a, b)| b - a).max()?;
        Some(((self.recent.len() - 1) as f32 * SECOND as f32 / (last - first) as f32, worst as f32 / 10_000.0))
    }

    /// FPS equivalent of the 99th percentile frame time.
    fn low(&self) -> Option<f32> {
        if self.frames < 100 {
            return None;
        }
        let mut left = self.frames / 100;
        let bin = self.bins.iter().rposition(|n| {
            let hit = *n as u64 > left;
            left = left.saturating_sub(*n as u64);
            hit
        })?;
        Some(1000.0 / ((bin as f32 + 0.5) / 10.0))
    }
}

#[derive(Default)]
struct Process {
    /// One per swap chain, reported by DXGI or Direct3D 9.
    chains: HashMap<u64, Track>,
    /// Reported by the graphics kernel: also covers Vulkan and OpenGL.
    kernel: Track,
}

#[derive(Default)]
struct Frames(HashMap<u32, Process>);

impl Frames {
    fn add(&mut self, pid: u32, chain: Option<u64>, t: i64) {
        let p = self.0.entry(pid).or_default();
        match chain {
            Some(c) => p.chains.entry(c).or_default().add(t),
            None => p.kernel.add(t),
        }
    }

    /// The busiest live swap chain. The same frames also show up in the kernel's events, so those
    /// are only used when there is no chain.
    fn track(&self, pid: u32, now: i64) -> Option<&Track> {
        let p = self.0.get(&pid)?;
        // The id settles ties, so that the choice does not flip between equally busy chains.
        let best = p.chains.iter().filter(|(_, t)| t.alive(now)).max_by_key(|(id, t)| (t.recent.len(), **id));
        best.map(|b| b.1).or(Some(&p.kernel).filter(|t| t.alive(now)))
    }

    fn prune(&mut self, now: i64) {
        self.0.retain(|_, p| {
            let recent = |t: &Track| t.recent.back().is_some_and(|l| now - l < 600 * SECOND);
            p.chains.retain(|_, t| recent(t));
            !p.chains.is_empty() || recent(&p.kernel)
        });
    }

    fn reset_statistics(&mut self) {
        for t in self.0.values_mut().flat_map(|p| p.chains.values_mut().chain([&mut p.kernel])) {
            t.bins.clear();
            t.frames = 0;
        }
    }
}

const DXGI: GUID = GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9);
const D3D9: GUID = GUID::from_u128(0x783aca0a_790e_4d7f_8451_aa850511c6b9);
const DXGKRNL: GUID = GUID::from_u128(0x802ec45a_1e99_4b83_9920_87c98277ba9d);
/// (provider, keyword, ids of the events that mark a presented frame)
const PROVIDERS: [(GUID, u64, &[u16]); 3] = [
    (DXGI, 0, &[42, 55]),       // Present, PresentMultiplaneOverlay
    (D3D9, 0, &[1]),            // Present
    (DXGKRNL, 0x800_0000, &[184]), // Present
];

fn same(a: &GUID, b: &GUID) -> bool {
    (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
}

unsafe extern "system" fn on_event(r: *mut EVENT_RECORD) {
    // SAFETY: Context is the leaked Mutex set up in `fps_main`.
    let (r, frames) = unsafe { (&*r, &*((*r).UserContext as *const Mutex<Frames>)) };
    let h = &r.EventHeader;
    let id = h.EventDescriptor.Id;
    let Some(p) = PROVIDERS.iter().find(|p| same(&p.0, &h.ProviderId)) else { return };
    if !p.2.contains(&id) {
        return;
    }
    let mut chain = None;
    if !same(&p.0, &DXGKRNL) {
        // Layout: swap chain pointer, then u32 flags.
        let ptr = if h.Flags & EVENT_HEADER_FLAG_32_BIT_HEADER as u16 != 0 { 4 } else { 8 };
        let data = unsafe { std::slice::from_raw_parts(r.UserData as *const u8, if r.UserData.is_null() { 0 } else { r.UserDataLength as usize }) };
        if data.len() < ptr + 4 {
            return;
        }
        let mut v = [0u8; 8];
        v[..ptr].copy_from_slice(&data[..ptr]);
        let flags = u32::from_le_bytes([data[ptr], data[ptr + 1], data[ptr + 2], data[ptr + 3]]);
        if same(&p.0, &DXGI) && flags & 1 != 0 {
            return; // DXGI_PRESENT_TEST shows nothing
        }
        chain = Some(u64::from_le_bytes(v));
    }
    frames.lock().unwrap().add(h.ProcessId, chain, h.TimeStamp);
}

/// `EVENT_TRACE_PROPERTIES` followed by room for the session name.
fn properties() -> Vec<u64> {
    let size = size_of::<EVENT_TRACE_PROPERTIES>() + 512;
    let mut buf = vec![0u64; size.div_ceil(8)];
    let p = unsafe { &mut *(buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES) };
    p.Wnode.BufferSize = size as u32;
    p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    p.Wnode.ClientContext = 1;
    p.BufferSize = 64;
    p.MinimumBuffers = 16;
    p.MaximumBuffers = 64;
    p.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
    p.FlushTimer = 1;
    p.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    buf
}

fn stop_trace(name: &[u16]) {
    let mut p = properties();
    unsafe { ControlTraceW(std::mem::zeroed(), name.as_ptr(), p.as_mut_ptr() as _, EVENT_TRACE_CONTROL_STOP) };
}

fn start_trace(name: &[u16], frames: &'static Mutex<Frames>) -> Result<(), u32> {
    let check = |e: u32| if e == 0 { Ok(()) } else { Err(e) };
    // A session outlives its process if that was killed.
    stop_trace(name);
    unsafe {
        let mut session = std::mem::zeroed();
        check(StartTraceW(&mut session, name.as_ptr(), properties().as_mut_ptr() as _))?;
        for (provider, keyword, ids) in &PROVIDERS {
            // EVENT_FILTER_EVENT_ID: FilterIn, Reserved, Count, Events[]
            let mut ids: Vec<u16> = [&[1u16, ids.len() as u16][..], ids].concat();
            let mut filter: EVENT_FILTER_DESCRIPTOR = std::mem::zeroed();
            filter.Ptr = ids.as_mut_ptr() as u64;
            filter.Size = (ids.len() * 2) as u32;
            filter.Type = EVENT_FILTER_TYPE_EVENT_ID;
            let mut params: ENABLE_TRACE_PARAMETERS = std::mem::zeroed();
            params.Version = ENABLE_TRACE_PARAMETERS_VERSION_2;
            params.EnableFilterDesc = &mut filter;
            params.FilterDescCount = 1;
            check(EnableTraceEx2(session, provider, EVENT_CONTROL_CODE_ENABLE_PROVIDER, 4, *keyword, 0, 0, &params))?;
        }
        let mut log: EVENT_TRACE_LOGFILEW = std::mem::zeroed();
        log.LoggerName = name.as_ptr() as _;
        log.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        log.Anonymous2.EventRecordCallback = Some(on_event);
        log.Context = frames as *const _ as _;
        let trace = OpenTraceW(&mut log);
        if trace.Value == u64::MAX {
            return Err(GetLastError());
        }
        std::thread::spawn(move || ProcessTrace(&trace, 1, null(), null()));
    }
    Ok(())
}

pub fn fps_main(core_pid: u32) {
    let (Some(state), Some(core)) = (ipc::state(), open_core(core_pid)) else { return };
    if !ipc::single_instance("Fps") {
        return;
    }
    let name = wide(&ipc::trace_name());
    let frames: &'static Mutex<Frames> = Box::leak(Box::new(Mutex::new(Frames::default())));
    if let Err(e) = start_trace(&name, frames) {
        stop_trace(&name);
        state.fps_error.store(e, Relaxed);
        state.fps_status.store(FPS_ERROR, Relaxed);
        return;
    }
    let mut session = state.session.load(Relaxed);
    let mut rounds = 0u32;
    state.fps_beat.store(now_ms(), Relaxed);
    state.fps_status.store(FPS_RUNNING, Relaxed);
    while !ended(core, 500) && state.fps_want.load(Relaxed) != 0 {
        let now = (now_ms() + 11_644_473_600_000) * 10_000;
        let mut f = frames.lock().unwrap();
        if state.session.load(Relaxed) != session {
            session = state.session.load(Relaxed);
            f.reset_statistics();
        }
        rounds += 1;
        if rounds % 120 == 0 {
            f.prune(now);
        }
        publish(state, f.track(state.target_pid.load(Relaxed), now));
    }
    stop_trace(&name);
}

fn publish(state: &State, t: Option<&Track>) {
    let ten = |v: Option<f32>| v.map_or(NONE, |v| (v * 10.0).round() as i32);
    let rate = t.and_then(|t| t.rate());
    state.fps.store(ten(rate.map(|r| r.0)), Relaxed);
    state.worst.store(ten(rate.map(|r| r.1)), Relaxed);
    state.low.store(ten(t.and_then(|t| t.low())), Relaxed);
    state.fps_beat.store(now_ms(), Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_rate_and_stutter() {
        let mut f = Frames::default();
        let mut t = 0;
        for i in 0..1000 {
            t += if i % 50 == 49 { 500_000 } else { 100_000 }; // 10 ms, every 50th frame 50 ms
            f.add(7, Some(1), t);
            f.add(7, None, t); // same frames seen by the kernel
            if i % 3 == 0 {
                f.add(7, Some(2), t); // a second, slower chain
            }
        }
        let track = f.track(7, t).unwrap();
        let (fps, worst) = track.rate().unwrap();
        assert!((88.0..100.0).contains(&fps), "{fps}");
        assert_eq!(worst, 50.0);
        // 2% of the frames take 50 ms, so the slowest 1% run at 20 FPS.
        assert!((19.0..21.0).contains(&track.low().unwrap()), "{:?}", track.low());
        assert!(f.track(7, t + 4 * SECOND).is_none(), "stale");
        assert!(f.track(8, t).is_none());
    }

    #[test]
    fn kernel_events_cover_other_apis_and_reset_works() {
        let mut f = Frames::default();
        for i in 1..=200 {
            f.add(7, None, i * 166_667);
        }
        let now = 200 * 166_667;
        assert!((59.0..61.0).contains(&f.track(7, now).unwrap().rate().unwrap().0));
        assert!((59.0..61.0).contains(&f.track(7, now).unwrap().low().unwrap()));
        f.reset_statistics();
        assert_eq!(f.track(7, now).unwrap().low(), None);
        f.prune(now + 700 * SECOND);
        assert!(f.0.is_empty());
    }

    #[test]
    fn cpu_times_advance() {
        let a = system_times();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let b = system_times();
        assert!(b.1 > a.1 && b.0 >= a.0);
    }
}
