//! Small Win32 helpers: strings, wall-clock time, process names.

use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::System::Time::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Milliseconds since the Unix epoch, UTC.
pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn uptime_ms() -> i64 {
    unsafe { GetTickCount64() as i64 }
}

fn utc(ms: i64) -> SYSTEMTIME {
    let t = ((ms + 11_644_473_600_000) * 10_000) as u64;
    let ft = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
    let mut st = unsafe { std::mem::zeroed() };
    unsafe { FileTimeToSystemTime(&ft, &mut st) };
    st
}

fn local(ms: i64) -> SYSTEMTIME {
    let u = utc(ms);
    let mut l = u;
    unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &u, &mut l) };
    l
}

pub fn hms(ms: i64) -> String {
    let t = local(ms);
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}

pub fn date_time(ms: i64) -> String {
    let t = local(ms);
    format!("{:04}-{:02}-{:02} {}", t.wYear, t.wMonth, t.wDay, hms(ms))
}

/// UTC timestamp as used in event log XPath filters.
pub fn iso_utc(ms: i64) -> String {
    let t = utc(ms);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

/// Parses `2026-12-30T09:58:51.9247623Z`.
pub fn parse_iso(s: &str) -> Option<i64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    // Days since the epoch, proleptic Gregorian calendar.
    let y2 = if m <= 2 { y - 1 } else { y };
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let days = 365 * y2 + y2 / 4 - y2 / 100 + y2 / 400 + doy - 719_468;
    let secs = days * 86_400 + n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)?;
    Some(secs * 1000 + n(20, 23).unwrap_or(0))
}

pub fn elapsed(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Process id owning the foreground window (0 if none).
pub fn foreground_pid() -> u32 {
    let mut pid = 0;
    unsafe {
        let h = GetForegroundWindow();
        if !h.is_null() {
            GetWindowThreadProcessId(h, &mut pid);
        }
    }
    pid
}

pub fn process_name(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        let path = (ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))?;
        Some(path.rsplit('\\').next()?.to_string())
    }
}

/// When a process was started, in Unix milliseconds.
pub fn process_started(pid: u32) -> Option<i64> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let (mut created, mut e, mut k, mut u) = std::mem::zeroed::<(FILETIME, FILETIME, FILETIME, FILETIME)>();
        let ok = GetProcessTimes(h, &mut created, &mut e, &mut k, &mut u);
        CloseHandle(h);
        let t = (created.dwHighDateTime as i64) << 32 | created.dwLowDateTime as i64;
        (ok != 0 && t != 0).then(|| t / 10_000 - 11_644_473_600_000)
    }
}

/// What a bug report needs to know about this computer: (name, value).
pub fn system_info() -> Vec<(&'static str, String)> {
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::System::Registry::*;
    use windows_sys::Win32::System::SystemInformation::*;
    let text = |path: &str, name: &str| {
        let mut buf = [0u16; 256];
        let mut size = size_of_val(&buf) as u32;
        let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, wide(path).as_ptr(), wide(name).as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr() as _, &mut size) };
        let s = String::from_utf16_lossy(&buf);
        (r == 0).then(|| s.split('\0').next().unwrap_or_default().trim().to_string()).filter(|s| !s.is_empty())
    };
    let mut out = Vec::new();
    let version = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
    if let Some(build) = text(version, "CurrentBuildNumber") {
        // The registry still calls Windows 11 "Windows 10".
        let name = if build.parse::<u32>().is_ok_and(|b| b >= 22000) { "Windows 11" } else { "Windows 10" };
        out.push(("Windows", format!("{name} {} (build {build})", text(version, "DisplayVersion").unwrap_or_default())));
    }
    out.extend(text("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0", "ProcessorNameString").map(|c| ("CPU", c)));
    let mut gpus: Vec<String> = Vec::new();
    unsafe {
        let mut d: DISPLAY_DEVICEW = std::mem::zeroed();
        d.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        let mut i = 0;
        while EnumDisplayDevicesW(std::ptr::null(), i, &mut d, 0) != 0 {
            let s = String::from_utf16_lossy(&d.DeviceString);
            let s = s.split('\0').next().unwrap_or_default().to_string();
            if !s.is_empty() && !gpus.contains(&s) {
                gpus.push(s);
            }
            i += 1;
        }
        out.push(("GPU", gpus.join(", ")));
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        GlobalMemoryStatusEx(&mut m);
        out.push(("RAM", format!("{:.0} GB", m.ullTotalPhys as f64 / (1u64 << 30) as f64)));
    }
    out
}

/// (pid, exe name) of every process.
pub fn processes() -> Vec<(u32, String)> {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snap, &mut e);
        while more != 0 {
            let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            out.push((e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile[..len])));
            more = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
    }
    out
}

/// The longest running process with this exe name.
pub fn find_process(name: &str) -> Option<u32> {
    let same = processes().into_iter().filter(|p| p.1.eq_ignore_ascii_case(name));
    same.filter_map(|p| Some((process_started(p.0)?, p.0))).min().map(|p| p.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_round_trip() {
        assert_eq!(parse_iso("1970-01-01T00:00:00.0000000Z"), Some(0));
        assert_eq!(parse_iso("2000-03-01T00:00:00.5Z"), Some(951_868_800_000));
        for ms in [1_709_164_800_123, 1_798_700_331_924, now_ms()] {
            assert_eq!(parse_iso(&iso_utc(ms)), Some(ms));
        }
        assert_eq!(parse_iso("rubbish"), None);
    }

    #[test]
    fn system_info_is_complete() {
        let info = system_info();
        assert_eq!(info.iter().map(|i| i.0).collect::<Vec<_>>(), ["Windows", "CPU", "GPU", "RAM"]);
        assert!(info.iter().all(|i| !i.1.is_empty() && !i.1.contains('\0')), "{info:?}");
    }

    #[test]
    fn finds_this_process() {
        let me = std::process::id();
        let name = process_name(me).unwrap();
        assert!(processes().contains(&(me, name.clone())));
        let age = now_ms() - process_started(me).unwrap();
        assert!((0..120_000).contains(&age), "{age}");
        assert!(find_process(&name.to_uppercase()).is_some());
        assert_eq!(find_process("no such thing.exe"), None);
    }

    #[test]
    fn elapsed_format() {
        assert_eq!(elapsed(32_999), "0:00:32");
        assert_eq!(elapsed(360_000_000), "100:00:00");
    }
}
