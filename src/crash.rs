//! Works out how a session that never closed properly ended.

use crate::events::Event;

#[derive(Debug, PartialEq, Clone)]
pub enum Verdict {
    Bsod { code: u32, detail: String, dump: String },
    /// Machine stopped with no bugcheck recorded.
    PowerLoss { button: bool },
    /// Only this app died, the machine kept running.
    AppKilled,
    /// Windows was restarted normally but the app was not closed first.
    CleanReboot,
}

impl Verdict {
    /// Shown on the overlay; `None` when the machine itself did not go down.
    pub fn tag(&self) -> Option<&'static str> {
        match self {
            Verdict::Bsod { .. } => Some("BSOD"),
            Verdict::PowerLoss { .. } => Some("POWER"),
            _ => None,
        }
    }

    pub fn file_suffix(&self) -> &'static str {
        match self {
            Verdict::Bsod { .. } => "_BSOD",
            Verdict::PowerLoss { .. } => "_POWERLOSS",
            Verdict::AppKilled => "_APPKILLED",
            Verdict::CleanReboot => "",
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Verdict::Bsod { code, detail, dump } => {
                let (name, hint) = bugcheck(*code);
                let mut s = format!("MÀN HÌNH XANH (BSoD) 0x{code:08X} {name}");
                if !detail.is_empty() {
                    s += &format!("\n    Tham số : {detail}");
                }
                if !hint.is_empty() {
                    s += &format!("\n    Gợi ý   : {hint}");
                }
                if !dump.is_empty() {
                    s += &format!("\n    Dump    : {dump}");
                }
                s
            }
            Verdict::PowerLoss { button: true } => "MÁY BỊ TẮT BẰNG NÚT NGUỒN (thường là do treo cứng), Windows không ghi được mã lỗi".into(),
            Verdict::PowerLoss { button: false } => {
                "MÁY TẮT/RESET ĐỘT NGỘT, Windows không ghi được mã BSoD nào (mất điện, nguồn yếu, quá nhiệt, treo cứng, hoặc BSoD nhưng không kịp ghi dump)".into()
            }
            Verdict::AppKilled => "Chỉ fpsense bị tắt đột ngột (End task/crash), máy vẫn chạy bình thường".into(),
            Verdict::CleanReboot => "Windows khởi động lại bình thường nhưng fpsense không kịp đóng phiên".into(),
        }
    }
}

/// Events within this long after the last heartbeat are treated as the machine's dying moments.
pub const DYING_MS: i64 = 120_000;
/// Boot events may be stamped slightly before the kernel's own boot event.
pub const BOOT_SLACK_MS: i64 = 5_000;

/// First boot after the last heartbeat.
pub fn boot_after(heartbeat: i64, events: &[Event], current_boot: i64) -> i64 {
    boots(events).find(|t| *t > heartbeat).unwrap_or(current_boot)
}

fn boots(events: &[Event]) -> impl Iterator<Item = i64> + '_ {
    events.iter().filter(|e| e.id == 12 && e.provider == "Microsoft-Windows-Kernel-General").map(|e| e.time)
}

/// `alive_after`: the machine kept logging long after the last heartbeat and before `boot`.
/// Must only be called once the machine has rebooted since the heartbeat.
pub fn classify(events: &[Event], boot: i64, alive_after: bool) -> Verdict {
    if alive_after {
        return Verdict::AppKilled;
    }
    let end = boots(events).find(|t| *t > boot).map_or(i64::MAX, |t| t - BOOT_SLACK_MS);
    let find = |provider: &str, id: u32| {
        events.iter().find(|e| e.id == id && e.provider == provider && e.time >= boot - BOOT_SLACK_MS && e.time < end)
    };
    if let Some(e) = find("Microsoft-Windows-WER-SystemErrorReporting", 1001) {
        let val = |i: usize| e.data.get(i).map_or("", |d| d.1.as_str());
        let (code, detail) = val(0).split_once(' ').unwrap_or((val(0), ""));
        return Verdict::Bsod { code: hex(code), detail: detail.into(), dump: val(1).into() };
    }
    let power = find("Microsoft-Windows-Kernel-Power", 41);
    if let Some(e) = power {
        let code = e.get("BugcheckCode").parse().unwrap_or(0);
        if code != 0 {
            let p: Vec<_> = (1..=4).map(|i| e.get(&format!("BugcheckParameter{i}"))).collect();
            return Verdict::Bsod { code, detail: format!("({})", p.join(", ")), dump: String::new() };
        }
    }
    if power.is_some() || find("EventLog", 6008).is_some() {
        let button = power.is_some_and(|e| {
            e.get("LongPowerButtonPressDetected") == "true" || !matches!(e.get("PowerButtonTimestamp"), "" | "0")
        });
        return Verdict::PowerLoss { button };
    }
    Verdict::CleanReboot
}

fn hex(s: &str) -> u32 {
    u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).unwrap_or(0)
}

fn bugcheck(code: u32) -> (&'static str, &'static str) {
    const RAM: &str = "hay gặp do driver lỗi hoặc RAM (thử tắt XMP/OC, chạy memtest)";
    const GPU: &str = "liên quan GPU/driver đồ họa (cập nhật hoặc cài sạch driver, bỏ OC/undervolt)";
    const DISK: &str = "liên quan ổ đĩa/storage (kiểm tra SMART, cáp, firmware SSD)";
    match code {
        0x0A => ("IRQL_NOT_LESS_OR_EQUAL", RAM),
        0x1A => ("MEMORY_MANAGEMENT", RAM),
        0x1E => ("KMODE_EXCEPTION_NOT_HANDLED", RAM),
        0x3B => ("SYSTEM_SERVICE_EXCEPTION", RAM),
        0x50 => ("PAGE_FAULT_IN_NONPAGED_AREA", RAM),
        0x7A => ("KERNEL_DATA_INPAGE_ERROR", DISK),
        0x7E => ("SYSTEM_THREAD_EXCEPTION_NOT_HANDLED", "thường do driver"),
        0x7F => ("UNEXPECTED_KERNEL_MODE_TRAP", RAM),
        0x9F => ("DRIVER_POWER_STATE_FAILURE", "driver lỗi khi sleep/wake"),
        0xC2 => ("BAD_POOL_CALLER", "thường do driver"),
        0xC5 => ("DRIVER_CORRUPTED_EXPOOL", "thường do driver"),
        0xD1 => ("DRIVER_IRQL_NOT_LESS_OR_EQUAL", "thường do driver (mạng, âm thanh, anti-cheat...)"),
        0xEF => ("CRITICAL_PROCESS_DIED", "tiến trình hệ thống chết (file hệ thống hoặc ổ đĩa)"),
        0xF4 => ("CRITICAL_OBJECT_TERMINATION", DISK),
        0xFC => ("ATTEMPTED_EXECUTE_OF_NOEXECUTE_MEMORY", "thường do driver"),
        0x101 => ("CLOCK_WATCHDOG_TIMEOUT", "CPU không phản hồi (OC/undervolt/BIOS)"),
        0x109 => ("CRITICAL_STRUCTURE_CORRUPTION", RAM),
        0x10E => ("VIDEO_MEMORY_MANAGEMENT_INTERNAL", GPU),
        0x113 => ("VIDEO_DXGKRNL_FATAL_ERROR", GPU),
        0x116 => ("VIDEO_TDR_FAILURE", GPU),
        0x117 => ("VIDEO_TDR_TIMEOUT_DETECTED", GPU),
        0x119 => ("VIDEO_SCHEDULER_INTERNAL_ERROR", GPU),
        0x124 => ("WHEA_UNCORRECTABLE_ERROR", "lỗi phần cứng: CPU/RAM/PCIe, điện áp hoặc nhiệt độ"),
        0x133 => ("DPC_WATCHDOG_VIOLATION", "driver chạy quá lâu, hay gặp ở driver SSD/GPU/mạng"),
        0x139 => ("KERNEL_SECURITY_CHECK_FAILURE", RAM),
        0x13A => ("KERNEL_MODE_HEAP_CORRUPTION", "thường do driver"),
        0x141 => ("VIDEO_ENGINE_TIMEOUT_DETECTED", GPU),
        0x154 => ("UNEXPECTED_STORE_EXCEPTION", DISK),
        0x18B => ("SECURE_KERNEL_ERROR", ""),
        0x1CA => ("SYNTHETIC_WATCHDOG_TIMEOUT", "hệ thống treo"),
        0xE2 => ("MANUALLY_INITIATED_CRASH", "BSoD tự kích hoạt bằng bàn phím"),
        _ => ("(tra mã trên Microsoft Learn: Bug Check Code Reference)", ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(time: i64, provider: &str, id: u32, data: &[(&str, &str)]) -> Event {
        Event {
            time,
            provider: provider.into(),
            id,
            level: 1,
            data: data.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(),
            message: String::new(),
        }
    }
    const BOOT: i64 = 60_000;
    fn boot(t: i64) -> Event {
        ev(t, "Microsoft-Windows-Kernel-General", 12, &[])
    }
    fn k41(t: i64, code: &str, button: &str) -> Event {
        ev(t, "Microsoft-Windows-Kernel-Power", 41, &[("BugcheckCode", code), ("BugcheckParameter1", "0x1"), ("PowerButtonTimestamp", button)])
    }
    fn wer(t: i64) -> Event {
        ev(t, "Microsoft-Windows-WER-SystemErrorReporting", 1001, &[("param1", "0x00000116 (0xffff, 0x2)"), ("param2", "C:\\WINDOWS\\MEMORY.DMP")])
    }

    #[test]
    fn bsod_from_wer_event() {
        let v = classify(&[boot(BOOT), k41(61_000, "278", "0"), wer(90_000)], BOOT, false);
        assert_eq!(v, Verdict::Bsod { code: 0x116, detail: "(0xffff, 0x2)".into(), dump: "C:\\WINDOWS\\MEMORY.DMP".into() });
        assert!(v.describe().contains("VIDEO_TDR_FAILURE"));
    }

    #[test]
    fn bsod_from_kernel_power_only() {
        let v = classify(&[boot(BOOT), k41(61_000, "292", "0")], BOOT, false);
        assert!(matches!(v, Verdict::Bsod { code: 0x124, .. }));
    }

    #[test]
    fn power_loss_and_button() {
        let c = |b| classify(&[boot(BOOT), k41(61_000, "0", b)], BOOT, false);
        assert_eq!(c("0"), Verdict::PowerLoss { button: false });
        assert_eq!(c("133000000000"), Verdict::PowerLoss { button: true });
        assert_eq!(classify(&[boot(BOOT), ev(BOOT, "EventLog", 6008, &[])], BOOT, false), Verdict::PowerLoss { button: false });
    }

    #[test]
    fn clean_reboot_and_app_killed() {
        assert_eq!(classify(&[boot(BOOT)], BOOT, false), Verdict::CleanReboot);
        assert_eq!(classify(&[boot(BOOT), wer(90_000)], BOOT, true), Verdict::AppKilled);
    }

    #[test]
    fn later_crash_is_not_blamed_on_this_session() {
        let ev = [boot(BOOT), boot(9_000_000), k41(9_001_000, "278", "0"), wer(9_030_000)];
        assert_eq!(boot_after(1000, &ev, 9_000_000), BOOT);
        assert_eq!(classify(&ev, BOOT, false), Verdict::CleanReboot);
    }
}
