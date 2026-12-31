//! Windows Event Log access: live subscription and queries over past events.

use crate::util::{iso_utc, parse_iso, wide};
use std::ptr::{null, null_mut};
use std::sync::mpsc::Sender;
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::System::EventLog::*;

#[derive(Clone, Debug, Default)]
pub struct Event {
    pub time: i64,
    pub provider: String,
    pub id: u32,
    pub level: u32,
    /// EventData in order: (name, value); the name is empty for unnamed values.
    pub data: Vec<(String, String)>,
    pub message: String,
}

/// Monitoring categories, as bits.
pub const APP: u32 = 1;
pub const GPU: u32 = 2;
pub const HARDWARE: u32 = 4;
pub const DISK: u32 = 8;
pub const MEMORY: u32 = 16;

impl Event {
    pub fn category(&self) -> u32 {
        match self.provider.as_str() {
            "Application Error" | "Application Hang" | ".NET Runtime" => APP,
            "Microsoft-Windows-WHEA-Logger" => HARDWARE,
            "disk" | "stornvme" | "storahci" | "Ntfs" | "Microsoft-Windows-Ntfs" => DISK,
            "Microsoft-Windows-Resource-Exhaustion-Detector" => MEMORY,
            // Display, the vendor drivers and LiveKernelEvent.
            _ => GPU,
        }
    }

    pub fn get(&self, name: &str) -> &str {
        self.data.iter().find(|(n, _)| n == name).map_or("", |(_, v)| v)
    }

    /// Does this count as an error (as opposed to background information)?
    pub fn is_error(&self) -> bool {
        matches!(self.level, 1 | 2) || self.id == 4101 || self.is_live_kernel()
    }

    fn is_live_kernel(&self) -> bool {
        self.provider == "Windows Error Reporting"
    }

    pub fn summary(&self) -> String {
        if self.provider == "Application Error" && !self.get("AppName").is_empty() {
            let code = self.get("ExceptionCode");
            let name = u32::from_str_radix(code.trim_start_matches("0x"), 16).map_or("", ntstatus_name);
            return format!(
                "CRASH {} | module {} | exception 0x{} {}| offset 0x{} | {}",
                self.get("AppName"),
                self.get("ModuleName"),
                code,
                if name.is_empty() { String::new() } else { format!("({name}) ") },
                self.get("FaultingOffset"),
                self.get("AppPath"),
            );
        }
        let body = if self.message.is_empty() {
            self.data.iter().map(|(_, v)| v.as_str()).filter(|v| !v.is_empty()).collect::<Vec<_>>().join(" | ")
        } else {
            self.message.clone()
        };
        let prefix = if self.is_live_kernel() { "LIVE KERNEL EVENT (GPU/driver treo) " } else { "" };
        let body: String = body.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(1500).collect();
        format!("{prefix}[{} #{}] {body}", self.provider, self.id)
    }
}

pub fn ntstatus_name(code: u32) -> &'static str {
    match code {
        0xC0000005 => "ACCESS_VIOLATION",
        0xC0000006 => "IN_PAGE_ERROR",
        0xC0000017 => "NO_MEMORY",
        0xC000001D => "ILLEGAL_INSTRUCTION",
        0xC0000094 => "INTEGER_DIVIDE_BY_ZERO",
        0xC00000FD => "STACK_OVERFLOW",
        0xC0000135 => "DLL_NOT_FOUND",
        0xC000013A => "CTRL_C_EXIT",
        0xC0000142 => "DLL_INIT_FAILED",
        0xC0000374 => "HEAP_CORRUPTION",
        0xC0000409 => "STACK_BUFFER_OVERRUN / FAIL_FAST",
        0x80000003 => "BREAKPOINT",
        0xE0434352 => "CLR_EXCEPTION",
        0xE06D7363 => "CPP_EXCEPTION",
        0x887A0005 => "DXGI_DEVICE_REMOVED",
        0x887A0006 => "DXGI_DEVICE_HUNG",
        _ => "",
    }
}

const APP_FILTERS: &[&str] = &[
    "Provider[@Name='Application Error'] and EventID=1000",
    "Provider[@Name='Application Hang'] and EventID=1002",
    "Provider[@Name='.NET Runtime'] and (EventID=1023 or EventID=1025 or EventID=1026)",
];
const SYS_FILTERS: &[&str] = &[
    "Provider[@Name='Display'] and EventID=4101",
    "Provider[@Name='nvlddmkm' or @Name='amdkmdag' or @Name='amduw23g' or @Name='amdwddmg' or @Name='igfx' or @Name='igfxn' or @Name='igfxnd'] and (Level=1 or Level=2 or Level=3)",
    "Provider[@Name='Microsoft-Windows-WHEA-Logger'] and (Level=1 or Level=2 or Level=3)",
    "Provider[@Name='disk' or @Name='stornvme' or @Name='storahci' or @Name='Ntfs' or @Name='Microsoft-Windows-Ntfs'] and (Level=1 or Level=2 or Level=3)",
    "Provider[@Name='Microsoft-Windows-Resource-Exhaustion-Detector'] and EventID=2004",
];
/// What Windows records about an unexpected stop, on the next boot.
const BOOT_FILTERS: &[&str] = &[
    "Provider[@Name='Microsoft-Windows-Kernel-General'] and EventID=12",
    "Provider[@Name='Microsoft-Windows-Kernel-Power'] and EventID=41",
    "Provider[@Name='EventLog'] and EventID=6008",
    "Provider[@Name='Microsoft-Windows-WER-SystemErrorReporting'] and EventID=1001",
    "Provider[@Name='volmgr'] and (Level=1 or Level=2)",
];

fn query_xml(boot: bool, since: Option<i64>) -> String {
    let time = since.map_or(String::new(), |t| format!(" and TimeCreated[@SystemTime&gt;='{}']", iso_utc(t)));
    let sel = |path: &str, f: &[&str]| {
        f.iter().map(|c| format!("<Select Path='{path}'>*[System[({c}){time}]]</Select>")).collect::<String>()
    };
    // Windows Error Reporting also logs plenty of harmless telemetry: keep only kernel-side hangs.
    let wer = if time.is_empty() {
        "*[System[Provider[@Name='Windows Error Reporting'] and EventID=1001]] and *[EventData[Data='LiveKernelEvent']]".into()
    } else {
        format!("*[System[Provider[@Name='Windows Error Reporting'] and EventID=1001{time}]] and *[EventData[Data='LiveKernelEvent']]")
    };
    format!(
        "<QueryList><Query Id='0' Path='System'>{}{}{}<Select Path='Application'>{wer}</Select></Query></QueryList>",
        sel("System", SYS_FILTERS),
        if boot { sel("System", BOOT_FILTERS) } else { String::new() },
        sel("Application", APP_FILTERS),
    )
}

/// Error, crash and boot events since `since`, oldest first.
pub fn since(since: i64) -> Result<Vec<Event>, u32> {
    query(null(), &query_xml(true, Some(since)), 5000)
}

/// Was anything at all written to the System log in (from, to)?
pub fn any_between(from: i64, to: i64) -> bool {
    if from >= to {
        return false;
    }
    let q = format!(
        "*[System[TimeCreated[@SystemTime>'{}' and @SystemTime<'{}']]]",
        iso_utc(from),
        iso_utc(to)
    );
    query(wide("System").as_ptr(), &q, 1).is_ok_and(|v| !v.is_empty())
}

fn query(path: *const u16, q: &str, max: usize) -> Result<Vec<Event>, u32> {
    let mut out = Vec::new();
    unsafe {
        let flags = EvtQueryChannelPath | EvtQueryForwardDirection;
        let rs = EvtQuery(0, path, wide(q).as_ptr(), flags);
        if rs == 0 {
            return Err(GetLastError());
        }
        let (mut h, mut n) = (0isize, 0u32);
        while out.len() < max && EvtNext(rs, 1, &mut h, 5000, 0, &mut n) != 0 {
            out.extend(read(h));
            EvtClose(h);
        }
        EvtClose(rs);
    }
    out.sort_by_key(|e: &Event| e.time);
    Ok(out)
}

/// Delivers new error events to `tx` for the rest of the process lifetime.
pub fn subscribe<T: From<Event> + Send + 'static>(tx: Sender<T>) -> Result<(), u32> {
    unsafe extern "system" fn deliver<T: From<Event> + Send>(
        action: EVT_SUBSCRIBE_NOTIFY_ACTION,
        ctx: *const core::ffi::c_void,
        h: EVT_HANDLE,
    ) -> u32 {
        if action == EvtSubscribeActionDeliver {
            // SAFETY: ctx is the leaked Sender below; Sender is Sync.
            let tx = unsafe { &*(ctx as *const Sender<T>) };
            if let Some(e) = unsafe { read(h) } {
                let _ = tx.send(e.into());
            }
        }
        0
    }
    let ctx = Box::into_raw(Box::new(tx));
    unsafe {
        let q = wide(&query_xml(false, None));
        let h = EvtSubscribe(0, null_mut(), null(), q.as_ptr(), 0, ctx as _, Some(deliver::<T>), EvtSubscribeToFutureEvents);
        if h == 0 {
            let err = GetLastError();
            drop(Box::from_raw(ctx));
            return Err(err);
        }
    }
    Ok(())
}

unsafe fn read(h: EVT_HANDLE) -> Option<Event> {
    unsafe {
        let mut used = 0;
        let mut count = 0;
        EvtRender(0, h, EvtRenderEventXml, 0, null_mut(), &mut used, &mut count);
        let mut buf = vec![0u16; used as usize / 2 + 1];
        if EvtRender(0, h, EvtRenderEventXml, buf.len() as u32 * 2, buf.as_mut_ptr() as _, &mut used, &mut count) == 0 {
            return None;
        }
        let mut e = parse(&from_wide(&buf))?;
        e.message = message(h, &e.provider);
        Some(e)
    }
}

unsafe fn message(h: EVT_HANDLE, provider: &str) -> String {
    unsafe {
        let meta = EvtOpenPublisherMetadata(0, wide(provider).as_ptr(), null(), 0, 0);
        if meta == 0 {
            return String::new();
        }
        let mut used = 0;
        EvtFormatMessage(meta, h, 0, 0, null(), EvtFormatMessageEvent as u32, 0, null_mut(), &mut used);
        let mut buf = vec![0u16; used as usize + 1];
        let ok = EvtFormatMessage(meta, h, 0, 0, null(), EvtFormatMessageEvent as u32, buf.len() as u32, buf.as_mut_ptr(), &mut used);
        EvtClose(meta);
        if ok != 0 { from_wide(&buf) } else { String::new() }
    }
}

fn from_wide(b: &[u16]) -> String {
    String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())])
}

/// Minimal reader for the fixed XML layout EvtRender produces.
fn parse(xml: &str) -> Option<Event> {
    let attr = |tag: &str, name: &str| -> Option<String> {
        let t = &xml[xml.find(&format!("<{tag} "))?..];
        attr_of(&t[..t.find('>')?], name)
    };
    let text = |tag: &str| -> Option<&str> {
        let t = &xml[xml.find(&format!("<{tag}"))?..];
        let t = &t[t.find('>')? + 1..];
        Some(&t[..t.find('<')?])
    };
    let mut e = Event {
        time: parse_iso(&attr("TimeCreated", "SystemTime")?)?,
        provider: attr("Provider", "Name")?,
        id: text("EventID")?.trim().parse().ok()?,
        level: text("Level").and_then(|l| l.trim().parse().ok()).unwrap_or(4),
        ..Default::default()
    };
    let mut rest = xml.find("<EventData").map_or("", |i| &xml[i..]);
    while let Some(i) = rest.find("<Data") {
        rest = &rest[i + 5..];
        let Some(gt) = rest.find('>') else { break };
        let (tag, after) = (&rest[..gt], &rest[gt + 1..]);
        let name = attr_of(tag, "Name").unwrap_or_default();
        if tag.ends_with('/') {
            e.data.push((name, String::new()));
            rest = after;
            continue;
        }
        let end = after.find("</Data>").unwrap_or(after.len());
        e.data.push((name, unescape(&after[..end])));
        rest = &after[end..];
    }
    Some(e)
}

fn attr_of(tag: &str, name: &str) -> Option<String> {
    let i = tag.find(&format!("{name}="))? + name.len() + 1;
    let quote = tag[i..].chars().next()?;
    let v = &tag[i + 1..];
    Some(unescape(&v[..v.find(quote)?]))
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_application_error() {
        let xml = "<Event><System><Provider Name='Application Error' Guid='{x}'/><EventID>1000</EventID><Version>0</Version><Level>2</Level><TimeCreated SystemTime='1970-01-01T00:00:01.2500000Z'/></System><EventData><Data Name='AppName'>a&amp;b.exe</Data><Data Name='Empty'/><Data Name='ExceptionCode'>c0000005</Data></EventData></Event>";
        let e = parse(xml).unwrap();
        assert_eq!((e.time, e.id, e.level), (1250, 1000, 2));
        assert_eq!(e.get("AppName"), "a&b.exe");
        assert!(e.summary().contains("ACCESS_VIOLATION"), "{}", e.summary());
        assert!(e.is_error());
        assert_eq!(e.category(), APP);
    }

    #[test]
    fn parses_unnamed_data() {
        let xml = "<Event><System><Provider Name='EventLog'/><EventID Qualifiers='32768'>6008</EventID><Level>2</Level><TimeCreated SystemTime='1970-01-01T00:00:01Z'/></System><EventData><Data>x</Data><Data></Data><Binary>00</Binary></EventData></Event>";
        let e = parse(xml).unwrap();
        assert_eq!(e.id, 6008);
        assert_eq!(e.data, [("".into(), "x".into()), ("".into(), "".into())]);
    }

    /// Runs against the real event log of this machine: proves Windows accepts the queries.
    #[test]
    fn real_queries_are_accepted() {
        let week = crate::util::now_ms() - 7 * 86_400_000;
        let ev = since(week).expect("query rejected");
        assert!(ev.iter().all(|e| e.time >= week));
        let (tx, _rx) = std::sync::mpsc::channel::<Event>();
        subscribe(tx).expect("subscription rejected");
    }
}
