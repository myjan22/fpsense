//! Session logs that survive a sudden power-off.
//!
//! While a session runs, `<name>.live` gets a heartbeat every second, flushed through to the disk.
//! A clean exit deletes it. If one is still there at startup, the previous run ended abruptly and
//! the Windows event log is asked why.

use crate::crash::{self, Verdict};
use crate::events::{self, Event};
use crate::perf::{self, Sample};
use crate::util::*;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Copy)]
pub struct Timer {
    pub started: i64,
    /// False until the timer is started for the first time.
    pub begun: bool,
    acc: Duration,
    since: Option<Instant>,
}

impl Timer {
    pub fn idle() -> Self {
        Timer { started: now_ms(), begun: false, acc: Duration::ZERO, since: None }
    }
    pub fn start() -> Self {
        Timer { begun: true, since: Some(Instant::now()), ..Timer::idle() }
    }
    /// A timer that has been running since `started`, for a process that is already open.
    pub fn since(started: i64) -> Self {
        Timer { started, acc: Duration::from_millis((now_ms() - started).max(0) as u64), ..Timer::start() }
    }
    pub fn elapsed(&self) -> i64 {
        (self.acc + self.since.map_or(Duration::ZERO, |s| s.elapsed())).as_millis() as i64
    }
    pub fn paused(&self) -> bool {
        self.since.is_none()
    }
    pub fn toggle(&mut self) {
        if !self.begun {
            *self = Timer::start();
            return;
        }
        match self.since.take() {
            Some(s) => self.acc += s.elapsed(),
            None => self.since = Some(Instant::now()),
        }
    }
}

/// State shared between the UI and the worker threads.
pub struct Shared {
    pub timer: Mutex<Timer>,
    pub errors: AtomicU32,
    pub log_failed: AtomicBool,
    /// Event categories to log, see `events`.
    pub monitor: AtomicU32,
    pub record_foreground: AtomicBool,
    pub last_error: Mutex<String>,
    /// Latest measurements; empty while measuring is off.
    pub sample: Mutex<Sample>,
    /// Process being watched with `attach`, 0 if none.
    pub attached: AtomicU32,
    /// How the previous run ended, if the machine went down.
    pub last_crash: Mutex<Option<&'static str>>,
    /// Text waiting to be shown as a tray notification.
    pub notice: Mutex<Option<String>>,
}

impl Shared {
    pub fn new() -> Self {
        Shared {
            timer: Mutex::new(Timer::idle()),
            errors: AtomicU32::new(0),
            log_failed: AtomicBool::new(false),
            monitor: AtomicU32::new(u32::MAX),
            record_foreground: AtomicBool::new(true),
            last_error: Mutex::new(String::new()),
            sample: Mutex::new(Sample::default()),
            attached: AtomicU32::new(0),
            last_crash: Mutex::new(None),
            notice: Mutex::new(None),
        }
    }
}

pub enum Msg {
    Log(&'static str, String),
    /// Like Log, and counted as an error.
    Error(String),
    Event(Event),
    /// The timer left its idle state: time the log from here instead of from when the app got ready.
    Begin,
    /// Close this session and open a new one (the timer has already been replaced).
    Next { elapsed: i64, why: &'static str },
    Quit(String),
}

impl From<Event> for Msg {
    fn from(e: Event) -> Self {
        Msg::Event(e)
    }
}

// ---- heartbeat file ---------------------------------------------------------------------------

const SLOT: u64 = 4096;

#[derive(Debug, PartialEq, Clone, Default)]
struct Beat {
    seq: u64,
    wall: i64,
    elapsed: i64,
    paused: bool,
    foreground: String,
}

fn checksum(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

impl Beat {
    fn encode(&self) -> Vec<u8> {
        let fg: String = self.foreground.chars().filter(|c| *c != '|' && !c.is_control()).take(100).collect();
        let body = format!("TD1|{}|{}|{}|{}|{fg}", self.seq, self.wall, self.elapsed, self.paused as u8);
        let mut b = format!("{body}|{:016x}\n", checksum(&body)).into_bytes();
        b.resize(512, b' ');
        b
    }

    fn decode(slot: &[u8]) -> Option<Beat> {
        let line = std::str::from_utf8(&slot[..slot.iter().position(|b| *b == b'\n')?]).ok()?;
        let (body, sum) = line.rsplit_once('|')?;
        if u64::from_str_radix(sum, 16).ok()? != checksum(body) {
            return None;
        }
        let f: Vec<_> = body.split('|').collect();
        let ["TD1", seq, wall, elapsed, paused, fg] = f[..] else { return None };
        Some(Beat {
            seq: seq.parse().ok()?,
            wall: wall.parse().ok()?,
            elapsed: elapsed.parse().ok()?,
            paused: paused == "1",
            foreground: fg.into(),
        })
    }

    /// Two slots are written alternately, so a write torn by the crash leaves the previous one intact.
    fn latest(data: &[u8]) -> Option<Beat> {
        data.chunks(SLOT as usize).filter_map(Beat::decode).max_by_key(|b| b.seq)
    }
}

// ---- the running session ----------------------------------------------------------------------

struct Session {
    log: File,
    live: File,
    live_path: PathBuf,
    csv: Option<File>,
    seq: u64,
    marks: u32,
    /// Holds something worth keeping even if the timer never ran.
    notable: bool,
    seen: HashMap<(String, u32), u32>,
}

impl Session {
    fn open(dir: &Path, t: &Timer, shared: &Shared) -> io::Result<Session> {
        let stamp = date_time(now_ms()).replace(' ', "_").replace(':', "-");
        let mut name = stamp.clone();
        let mut n = 1;
        let log = loop {
            match OpenOptions::new().append(true).create_new(true).open(dir.join(format!("{name}.log"))) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 100 => {
                    n += 1;
                    name = format!("{stamp}_{n}");
                }
                r => break r?,
            }
        };
        let live_path = dir.join(format!("{name}.live"));
        let live = File::create(&live_path)?;
        let mut s = Session { log, live, live_path, csv: None, seq: 0, marks: 0, notable: false, seen: HashMap::new() };
        s.write(now_ms(), t.elapsed(), "START", &format!("Mở phiên lúc {}", date_time(now_ms())))?;
        s.beat(t, shared.record_foreground.load(Relaxed))?;
        Ok(s)
    }

    fn write(&mut self, wall: i64, elapsed_ms: i64, kind: &str, text: &str) -> io::Result<()> {
        writeln_sync(&mut self.log, &format!("[{}] [+{}] {kind:<6} {text}", hms(wall), elapsed(elapsed_ms)))
    }

    fn beat(&mut self, t: &Timer, foreground: bool) -> io::Result<()> {
        self.seq += 1;
        let b = Beat {
            seq: self.seq,
            wall: now_ms(),
            elapsed: t.elapsed(),
            paused: t.paused(),
            foreground: if foreground { process_name(foreground_pid()).unwrap_or_default() } else { String::new() },
        };
        self.live.seek(SeekFrom::Start(self.seq % 2 * SLOT))?;
        self.live.write_all(&b.encode())?;
        self.live.sync_data()
    }

    /// One line of measurements per second, flushed like the heartbeat.
    fn measure(&mut self, t: &Timer, s: &Sample) -> io::Result<()> {
        if t.paused() || s.is_empty() {
            return Ok(());
        }
        if self.csv.is_none() {
            let mut f = OpenOptions::new().append(true).create(true).open(self.live_path.with_extension("csv"))?;
            f.write_all(perf::HEADER.as_bytes())?;
            self.csv = Some(f);
        }
        let Some(f) = &mut self.csv else { return Ok(()) };
        f.write_all(s.to_csv(&hms(now_ms()), t.elapsed()).as_bytes())?;
        f.sync_all()
    }

    /// Drops the log of a session in which nothing happened. The marker goes first: a log without
    /// one is harmless, the reverse would be reported as a crash.
    fn discard(self) -> io::Result<()> {
        let path = self.live_path;
        drop((self.live, self.log, self.csv));
        fs::remove_file(&path)?;
        let _ = fs::remove_file(path.with_extension("csv"));
        fs::remove_file(path.with_extension("log"))
    }

    fn close(mut self, elapsed_ms: i64, errors: u32, why: &str) -> io::Result<()> {
        if self.csv.take().is_some()
            && let Some(text) = perf::summary(&perf::read(&self.live_path.with_extension("csv")))
        {
            self.write(now_ms(), elapsed_ms, "PERF", &text)?;
        }
        self.write(now_ms(), elapsed_ms, "END", &format!("{why} | tổng {} | {errors} lỗi", elapsed(elapsed_ms)))?;
        drop(self.live);
        fs::remove_file(self.live_path)
    }
}

fn writeln_sync(f: &mut File, line: &str) -> io::Result<()> {
    f.write_all(format!("{line}\r\n").as_bytes())?;
    f.sync_all()
}

/// Owns the log files. Runs until `Msg::Quit`; disk stalls here never block the overlay.
pub fn worker(dir: PathBuf, shared: Arc<Shared>, rx: Receiver<Msg>) {
    let timer = || *shared.timer.lock().unwrap();
    let mut session = None;
    let mut next_beat = Instant::now();
    loop {
        if session.is_none() {
            session = Session::open(&dir, &timer(), &shared).ok();
            shared.log_failed.store(session.is_none(), Relaxed);
        }
        let msg = rx.recv_timeout(next_beat.saturating_duration_since(Instant::now()));
        let t = timer();
        let result = match (msg, &mut session) {
            (Err(RecvTimeoutError::Timeout), s) => {
                next_beat = Instant::now() + Duration::from_secs(1);
                s.as_mut().map_or(Ok(()), |s| {
                    s.beat(&t, shared.record_foreground.load(Relaxed))?;
                    let sample = shared.sample.lock().unwrap().clone();
                    s.measure(&t, &sample)
                })
            }
            (Err(RecvTimeoutError::Disconnected), _) => return,
            (Ok(Msg::Quit(why)), s) => {
                if let Some(s) = s.take() {
                    let _ = if !t.begun && !s.notable { s.discard() } else { s.close(t.elapsed(), shared.errors.load(Relaxed), &why) };
                }
                return;
            }
            (Ok(Msg::Next { elapsed, why }), s) => {
                let errors = shared.errors.swap(0, Relaxed);
                s.take().map_or(Ok(()), |s| s.close(elapsed, errors, why))
            }
            (Ok(Msg::Begin), s) => s.take_if(|s| !s.notable).map_or(Ok(()), Session::discard),
            (Ok(Msg::Event(e)), _) if e.category() & shared.monitor.load(Relaxed) == 0 => Ok(()),
            (Ok(m), s) => {
                let error = match &m {
                    Msg::Error(text) => Some(text.clone()),
                    Msg::Event(e) if e.is_error() => Some(e.summary()),
                    _ => None,
                };
                if let Some(text) = error {
                    *shared.last_error.lock().unwrap() = text;
                    shared.errors.fetch_add(1, Relaxed);
                }
                s.as_mut().map_or(Ok(()), |s| log_msg(s, &t, m))
            }
        };
        // Stays on until the next session: lines may have been lost.
        if result.is_err() {
            shared.log_failed.store(true, Relaxed);
        }
    }
}

fn log_msg(s: &mut Session, t: &Timer, m: Msg) -> io::Result<()> {
    let (wall, e) = (now_ms(), t.elapsed());
    s.notable |= !matches!(m, Msg::Log("GAME", _));
    match m {
        Msg::Log("MARK", text) => {
            s.marks += 1;
            let n = s.marks;
            s.write(wall, e, "MARK", &format!("#{n} {text}"))
        }
        Msg::Log(kind, text) => s.write(wall, e, kind, &text),
        Msg::Error(text) => s.write(wall, e, "ERROR", &text),
        Msg::Event(ev) => {
            // A failing PCIe link can report thousands of identical errors: thin those out.
            let n = s.seen.entry((ev.provider.clone(), ev.id)).or_insert(0);
            *n += 1;
            let n = *n;
            if n > 20 && n % 100 != 0 {
                return Ok(());
            }
            let kind = if ev.is_error() { "ERROR" } else { "WARN" };
            let repeat = if n > 20 { format!(" (lần thứ {n})") } else { String::new() };
            s.write(ev.time, e, kind, &(ev.summary() + &repeat))
        }
        Msg::Begin | Msg::Next { .. } | Msg::Quit(_) => Ok(()),
    }
}

// ---- after a crash ----------------------------------------------------------------------------

/// Sessions left open by an earlier run. Call before starting a new one.
pub fn unfinished(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "live"))
        .collect();
    v.sort();
    v
}

/// Windows writes the bugcheck report up to a few minutes after booting, so until then an
/// inconclusive answer is retried. If the app is closed meanwhile, the next start resumes.
const SETTLE_MS: i64 = 5 * 60_000;

pub fn recover(live: &Path, shared: &Shared) {
    let data = fs::read(live).unwrap_or_default();
    let beat = Beat::latest(&data).unwrap_or_else(|| Beat { wall: mtime(live), ..Default::default() });
    let (verdict, events) = loop {
        let boot_now = now_ms() - uptime_ms();
        if boot_now <= beat.wall {
            break (Verdict::AppKilled, Vec::new());
        }
        let settled = uptime_ms() > SETTLE_MS;
        if let Ok(ev) = events::since(beat.wall) {
            let boot = crash::boot_after(beat.wall, &ev, boot_now);
            let alive = events::any_between(beat.wall + crash::DYING_MS, boot - crash::BOOT_SLACK_MS);
            let v = crash::classify(&ev, boot, alive);
            let complete = matches!(&v, Verdict::Bsod { dump, .. } if !dump.is_empty()) || v == Verdict::AppKilled;
            if complete || settled {
                // Keep what was reported around the crash and shortly after the reboot.
                let near = |e: &Event| e.time < boot + SETTLE_MS && (e.time < beat.wall + crash::DYING_MS || e.time > boot - crash::BOOT_SLACK_MS);
                let ev = if v.tag().is_some() { ev.into_iter().filter(near).collect() } else { Vec::new() };
                break (v, ev);
            }
            // Already certain, only the dump path is still missing.
            if matches!(v, Verdict::Bsod { .. }) {
                *shared.last_crash.lock().unwrap() = v.tag();
            }
        } else if settled {
            // Event log unavailable: leave the marker for the next start.
            *shared.notice.lock().unwrap() = Some("Không đọc được Event Log để phân tích phiên trước.".into());
            return;
        }
        std::thread::sleep(Duration::from_secs(5));
    };

    if let Err(e) = write_report(live, &beat, &verdict, &events) {
        *shared.notice.lock().unwrap() = Some(format!("Không ghi được báo cáo crash: {e}"));
        return;
    }
    if let Some(tag) = verdict.tag() {
        *shared.last_crash.lock().unwrap() = Some(tag);
        let first = verdict.describe().lines().next().unwrap_or_default().to_string();
        *shared.notice.lock().unwrap() = Some(format!("Phiên trước (chạy được {}): {first}", elapsed(beat.elapsed)));
    }
}

fn write_report(live: &Path, beat: &Beat, verdict: &Verdict, events: &[Event]) -> io::Result<()> {
    let log = live.with_extension("log");
    let mut f = OpenOptions::new().append(true).create(true).open(&log)?;
    let mut r = format!(
        "\r\n===== PHIÊN KẾT THÚC BẤT THƯỜNG =====\r\nKết luận     : {}\r\nLần cuối còn sống: {} | timer {}{}\r\n",
        verdict.describe().replace('\n', "\r\n"),
        date_time(beat.wall),
        elapsed(beat.elapsed),
        if beat.paused { " (đang pause)" } else { "" },
    );
    if !beat.foreground.is_empty() {
        r += &format!("Cửa sổ đang mở: {}\r\n", beat.foreground);
    }
    let csv = live.with_extension("csv");
    let rows = perf::read(&csv);
    if let Some(last) = rows.last() {
        r += &format!("Thông số cuối: {}\r\n", last.s.describe());
    }
    if let Some(text) = perf::summary(&rows) {
        r += &format!("Cả phiên     : {text}\r\n");
    }
    if matches!(verdict, Verdict::Bsod { .. }) {
        r += &match copy_minidumps(live.parent().unwrap_or(Path::new(".")), beat.wall) {
            Ok(v) if !v.is_empty() => format!("Minidump đã lưu: {}\r\n", v.join(", ")),
            Ok(_) => "Minidump: không có file mới trong C:\\Windows\\Minidump\r\n".into(),
            Err(_) => "Minidump: cần quyền admin, mở tab Theo dõi lỗi > \"Lấy minidump (admin)\"\r\n".into(),
        };
    }
    let mut related = events.iter().filter(|e| e.id != 12).peekable();
    if related.peek().is_some() {
        r += "Sự kiện liên quan trong Event Log:\r\n";
    }
    for e in related.take(100) {
        r += &format!("  {}  {}\r\n", date_time(e.time), e.summary());
    }
    writeln_sync(&mut f, &r)?;
    drop(f);
    let stem = live.file_stem().unwrap_or_default().to_string_lossy();
    let name = |ext: &str| live.with_file_name(format!("{stem}{}.{ext}", verdict.file_suffix()));
    fs::rename(&log, name("log"))?;
    if csv.exists() {
        fs::rename(&csv, name("csv"))?;
    }
    fs::remove_file(live)
}

fn mtime(p: &Path) -> i64 {
    fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64)
}

/// Copies minidumps written after `since` into `dir`. Windows normally only lets admins read them.
pub fn copy_minidumps(dir: &Path, since: i64) -> io::Result<Vec<String>> {
    let src = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into())).join("Minidump");
    let entries = match fs::read_dir(src) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        r => r?,
    };
    let mut done = Vec::new();
    for e in entries {
        let p = e?.path();
        let to = dir.join(p.file_name().unwrap_or_default());
        if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dmp")) && mtime(&p) >= since && !to.exists() {
            fs::copy(&p, &to)?;
            done.push(to.file_name().unwrap_or_default().to_string_lossy().into_owned());
        }
    }
    Ok(done)
}

/// Watches a process and logs how it exits. Catches crashes that
/// never reach the event log because the engine handles them itself.
///
/// `opened` runs once the process is known to be accessible, before anything is logged about it.
pub fn attach(pid: u32, shared: &Arc<Shared>, tx: Sender<Msg>, opened: impl FnOnce()) -> bool {
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::System::Threading::*;
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    let name = process_name(pid).unwrap_or_else(|| format!("pid {pid}"));
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid) };
    if h.is_null() {
        let e = io::Error::last_os_error();
        let _ = tx.send(Msg::Log("WARN", format!("Không theo dõi được {name}: {e}")));
        return false;
    }
    opened();
    let _ = tx.send(Msg::Log("GAME", format!("Theo dõi {name} (pid {pid})")));
    let h = h as usize;
    shared.attached.store(pid, Relaxed);
    let shared = shared.clone();
    std::thread::spawn(move || {
        let mut code = 0;
        let ok = unsafe {
            WaitForSingleObject(h as HANDLE, INFINITE);
            let ok = GetExitCodeProcess(h as HANDLE, &mut code);
            CloseHandle(h as HANDLE);
            ok != 0
        };
        let _ = tx.send(match code {
            _ if !ok => Msg::Log("WARN", format!("{name} đã thoát, không đọc được exit code")),
            0 => Msg::Log("GAME", format!("{name} thoát bình thường (exit code 0)")),
            c => Msg::Error(format!("{name} thoát bất thường, exit code {} (0x{c:08X}) {}", c as i32, events::ntstatus_name(c))),
        });
        // Last, so that the line above is in the log before the session can be ended.
        // Only if no other game was attached meanwhile.
        let _ = shared.attached.compare_exchange(pid, 0, Relaxed, Relaxed);
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_waits_until_started() {
        let mut t = Timer::idle();
        assert!(t.paused() && !t.begun && t.elapsed() == 0);
        t.toggle();
        assert!(t.begun && !t.paused());
        t.toggle();
        assert!(t.begun && t.paused());
        let t = Timer::since(now_ms() - 3_600_000);
        assert!(t.begun && !t.paused() && (3_600_000..3_601_000).contains(&t.elapsed()));
    }

    #[test]
    fn disabled_category_is_not_counted() {
        let dir = temp("filter");
        let shared = Arc::new(Shared::new());
        shared.monitor.store(events::GPU, Relaxed);
        let (tx, rx) = std::sync::mpsc::channel();
        for provider in ["Application Error", "Display"] {
            tx.send(Msg::Event(Event { provider: provider.into(), level: 2, ..Default::default() })).unwrap();
        }
        tx.send(Msg::Quit("bye".into())).unwrap();
        worker(dir.clone(), shared.clone(), rx);
        assert_eq!(shared.errors.load(Relaxed), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    fn beat(seq: u64, wall: i64) -> Beat {
        Beat { seq, wall, elapsed: 32_000, paused: false, foreground: "game.exe".into() }
    }

    fn live_file(beats: &[Beat]) -> Vec<u8> {
        let mut d = vec![0u8; SLOT as usize * 2];
        for b in beats {
            let at = (b.seq % 2 * SLOT) as usize;
            d[at..at + 512].copy_from_slice(&b.encode());
        }
        d
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fpsense-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn torn_heartbeat_falls_back_to_previous() {
        let mut d = live_file(&[beat(6, 100), beat(7, 200)]);
        assert_eq!(Beat::latest(&d).unwrap().seq, 7);
        d[SLOT as usize + 8] ^= 0xFF;
        assert_eq!(Beat::latest(&d).unwrap(), beat(6, 100));
        assert_eq!(Beat::latest(&vec![0; 8192]), None);
    }

    #[test]
    fn worker_leaves_marker_until_clean_exit() {
        let dir = temp("worker");
        let shared = Arc::new(Shared::new());
        let (tx, rx) = std::sync::mpsc::channel();
        shared.timer.lock().unwrap().toggle();
        *shared.sample.lock().unwrap() = Sample { cpu: Some(12.0), ..Default::default() };
        let (d, s) = (dir.clone(), shared.clone());
        let h = std::thread::spawn(move || worker(d, s, rx));
        tx.send(Msg::Log("MARK", "x".into())).unwrap();
        tx.send(Msg::Error("boom".into())).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let live = unfinished(&dir);
        assert_eq!(live.len(), 1);
        assert!(Beat::latest(&fs::read(&live[0]).unwrap()).unwrap().seq >= 2);
        tx.send(Msg::Next { elapsed: 1000, why: "Kết thúc phiên" }).unwrap();
        tx.send(Msg::Quit("bye".into())).unwrap();
        h.join().unwrap();
        assert!(unfinished(&dir).is_empty());
        let mut logs: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().unwrap() == "log").collect();
        logs.sort();
        let text = fs::read_to_string(&logs[0]).unwrap();
        assert!(perf::read(&logs[0].with_extension("csv")).len() >= 2);
        assert!(text.contains("PERF   CPU 12%"), "{text}");
        assert!(text.contains("MARK   #1 x") && text.contains("ERROR  boom") && text.contains("Kết thúc phiên | tổng 0:00:01 | 1 lỗi"), "{text}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn idle_sessions_leave_no_log_unless_something_happened() {
        let logs = |name: &str, begin: bool, msgs: Vec<Msg>| {
            let dir = temp(name);
            let shared = Arc::new(Shared::new());
            let (tx, rx) = std::sync::mpsc::channel();
            msgs.into_iter().for_each(|m| tx.send(m).unwrap());
            if begin {
                shared.timer.lock().unwrap().toggle();
                tx.send(Msg::Begin).unwrap();
            }
            tx.send(Msg::Quit("bye".into())).unwrap();
            worker(dir.clone(), shared, rx);
            assert!(unfinished(&dir).is_empty());
            let texts: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| fs::read_to_string(e.unwrap().path()).unwrap()).collect();
            fs::remove_dir_all(dir).unwrap();
            texts
        };
        let game = || Msg::Log("GAME", "game.exe thoát".into());
        assert!(logs("idle", false, vec![game()]).is_empty());
        assert_eq!(logs("idle-error", false, vec![Msg::Error("boom".into())]).len(), 1);
        // The log starts with the timer, but keeps what was recorded while waiting for it.
        let begun = logs("begin", true, vec![game()]);
        assert!(begun.len() == 1 && !begun[0].contains("GAME"), "{begun:?}");
        let begun = logs("begin-error", true, vec![Msg::Error("boom".into())]);
        assert!(begun.len() == 1 && begun[0].contains("boom"), "{begun:?}");
    }

    #[test]
    fn same_boot_means_only_the_app_died() {
        let dir = temp("killed");
        let live = dir.join("s.live");
        fs::write(&live, live_file(&[beat(1, now_ms() - 3000)])).unwrap();
        let shared = Shared::new();
        recover(&live, &shared);
        assert!(dir.join("s_APPKILLED.log").exists() && !live.exists());
        assert_eq!(*shared.last_crash.lock().unwrap(), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bsod_report_contains_the_essentials() {
        let dir = temp("bsod");
        let live = dir.join("s.live");
        fs::write(&live, b"").unwrap();
        fs::write(dir.join("s.log"), "START\r\n").unwrap();
        let s = Sample { fps: Some(58.0), gpu_temp: Some(87.0), cpu: Some(66.0), game: "game.exe".into(), ..Default::default() };
        fs::write(dir.join("s.csv"), perf::HEADER.to_string() + &s.to_csv("10:00:00", 32_000)).unwrap();
        let v = Verdict::Bsod { code: 0x116, detail: "(0x1)".into(), dump: "C:\\WINDOWS\\MEMORY.DMP".into() };
        write_report(&live, &beat(1, now_ms()), &v, &[]).unwrap();
        let text = fs::read_to_string(dir.join("s_BSOD.log")).unwrap();
        for s in ["START", "0x00000116 VIDEO_TDR_FAILURE", "0:00:32", "game.exe", "MEMORY.DMP", "Thông số cuối: FPS 58 | CPU 66% | GPU 87°C"] {
            assert!(text.contains(s), "missing {s}: {text}");
        }
        assert!(!live.exists() && dir.join("s_BSOD.csv").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
