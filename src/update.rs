//! Updates from the releases on GitHub. Runs in the manager window only, so the recorder never
//! waits for the network.

use crate::{ipc, util::wide};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Networking::WinHttp::*;
use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

const REPO: &str = env!("CARGO_PKG_REPOSITORY");
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Name of the file attached to every release.
const ASSET: &str = "fpsense.exe";
const MAX_SIZE: u64 = 200 << 20;

#[derive(Clone, PartialEq, Debug)]
pub struct Release {
    pub version: String,
    url: String,
    sha256: String,
    pub size: u64,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Step {
    Idle,
    Checking,
    Latest,
    Available(Release),
    Downloading(Release),
    /// Downloaded and verified, waiting next to the exe.
    Ready(Release),
    Failed(String),
}

pub struct Updater {
    step: Arc<Mutex<Step>>,
    received: Arc<AtomicU64>,
    checked: Option<Instant>,
}

impl Updater {
    pub fn new() -> Self {
        Updater { step: Arc::new(Mutex::new(Step::Idle)), received: Arc::default(), checked: None }
    }

    pub fn step(&self) -> Step {
        self.step.lock().unwrap().clone()
    }

    pub fn received(&self) -> u64 {
        self.received.load(Relaxed)
    }

    /// Checks when the window opens and then once a day.
    pub fn check_daily(&mut self) {
        let due = self.checked.is_none_or(|t| t.elapsed() > Duration::from_secs(24 * 3600));
        if due && matches!(self.step(), Step::Idle | Step::Latest | Step::Failed(_)) {
            self.check();
        }
    }

    pub fn check(&mut self) {
        self.checked = Some(Instant::now());
        self.run(Step::Checking, |_| {
            Ok(match latest()? {
                Some(r) if version(&r.version) > version(VERSION) => Step::Available(r),
                _ => Step::Latest,
            })
        });
    }

    pub fn download(&self, r: Release) {
        self.run(Step::Downloading(r.clone()), move |received| {
            let data = get(&r.url, MAX_SIZE, received)?;
            if data.len() as u64 != r.size || sha256(&data) != r.sha256 {
                return Err("File tải về bị hỏng, hãy thử lại".into());
            }
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            std::fs::write(exe.with_extension("new"), data).map_err(|e| format!("Không ghi được vào thư mục của app: {e}"))?;
            Ok(Step::Ready(r))
        });
    }

    fn run(&self, now: Step, work: impl FnOnce(&AtomicU64) -> Result<Step, String> + Send + 'static) {
        *self.step.lock().unwrap() = now;
        self.received.store(0, Relaxed);
        let (step, received) = (self.step.clone(), self.received.clone());
        std::thread::spawn(move || {
            let next = work(&received).unwrap_or_else(Step::Failed);
            *step.lock().unwrap() = next;
        });
    }

    /// Puts the new exe in place and starts it; it waits for the running processes to end.
    /// Returns whether the window should close.
    pub fn install(&self) -> bool {
        let start = || {
            let exe = std::env::current_exe()?;
            swap(&exe)?;
            if let Err(e) = std::process::Command::new(&exe).arg("--updated").spawn() {
                std::fs::remove_file(&exe)?;
                std::fs::rename(exe.with_extension("old"), &exe)?;
                return Err(e);
            }
            Ok(())
        };
        match start() {
            Ok(()) => {
                ipc::command(ipc::QUIT);
                true
            }
            Err(e) => {
                *self.step.lock().unwrap() = Step::Failed(format!("Không thay được file của app: {e}"));
                false
            }
        }
    }
}

/// A running exe cannot be overwritten or deleted, but it can be renamed.
fn swap(exe: &Path) -> std::io::Result<()> {
    let (new, old) = (exe.with_extension("new"), exe.with_extension("old"));
    new.metadata()?;
    std::fs::rename(exe, &old)?;
    std::fs::rename(new, exe).inspect_err(|_| drop(std::fs::rename(&old, exe)))
}

/// Deletes the previous exe, which its last processes may keep open for a few seconds.
pub fn clean_up() {
    let Ok(old) = std::env::current_exe().map(|e| e.with_extension("old")) else { return };
    std::thread::spawn(move || {
        for _ in 0..10 {
            if !old.exists() || std::fs::remove_file(&old).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

/// `v1.2.3` or `1.2.3`; `None`, which is older than everything, for anything else.
fn version(s: &str) -> Option<[u32; 3]> {
    let parts: Vec<u32> = s.trim_start_matches('v').split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    parts.try_into().ok()
}

fn latest() -> Result<Option<Release>, String> {
    let url = format!("{}/releases/latest", REPO.replacen("github.com", "api.github.com/repos", 1));
    match get(&url, 4 << 20, &AtomicU64::new(0)) {
        Ok(json) => parse(&json).map(Some),
        Err(e) if e == status_error(404) => Ok(None), // nothing released yet
        Err(e) => Err(e),
    }
}

fn parse(json: &[u8]) -> Result<Release, String> {
    let read = || {
        let v: serde_json::Value = serde_json::from_slice(json).ok()?;
        let tag = v["tag_name"].as_str()?;
        version(tag)?;
        let asset = v["assets"].as_array()?.iter().find(|a| a["name"] == ASSET)?;
        let url = asset["browser_download_url"].as_str()?;
        let r = Release {
            version: tag.trim_start_matches('v').into(),
            url: url.into(),
            sha256: asset["digest"].as_str()?.strip_prefix("sha256:")?.to_lowercase(),
            size: asset["size"].as_u64()?,
        };
        url.starts_with(&format!("{REPO}/releases/download/")).then_some(r)
    };
    read().ok_or("Không đọc được thông tin bản mới từ GitHub".into())
}

fn sha256(data: &[u8]) -> String {
    let mut out = [0u8; 32];
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, null(), 0, data.as_ptr(), data.len() as u32, out.as_mut_ptr(), 32) };
    if status != 0 {
        return String::new(); // matches no digest
    }
    out.iter().map(|b| format!("{b:02x}")).collect()
}

fn status_error(status: u32) -> String {
    format!("GitHub trả về lỗi {status}")
}

struct Handle(*mut core::ffi::c_void);

impl Handle {
    fn new(h: *mut core::ffi::c_void) -> Result<Handle, String> {
        if h.is_null() { Err(network_error()) } else { Ok(Handle(h)) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn network_error() -> String {
    format!("Không kết nối được GitHub (mã {})", unsafe { GetLastError() })
}

/// Fetches an https address with the proxy and certificates of Windows. Redirects are followed,
/// but never to plain http.
fn get(url: &str, max: u64, received: &AtomicU64) -> Result<Vec<u8>, String> {
    let (host, path) = url.strip_prefix("https://").and_then(|u| u.split_once('/')).ok_or("Địa chỉ không hợp lệ")?;
    let ok = |r: i32| if r == 0 { Err(network_error()) } else { Ok(()) };
    unsafe {
        let agent = wide(&format!("FPSense/{VERSION}"));
        let session = Handle::new(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0))?;
        ok(WinHttpSetTimeouts(session.0, 15_000, 15_000, 15_000, 30_000))?;
        let connection = Handle::new(WinHttpConnect(session.0, wide(host).as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0))?;
        let (verb, path) = (wide("GET"), wide(&format!("/{path}")));
        let request = Handle::new(WinHttpOpenRequest(connection.0, verb.as_ptr(), path.as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE))?;
        ok(WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0))?;
        ok(WinHttpReceiveResponse(request.0, null_mut()))?;
        let (mut status, mut len) = (0u32, 4u32);
        let what = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        ok(WinHttpQueryHeaders(request.0, what, null(), &mut status as *mut u32 as _, &mut len, null_mut()))?;
        if status != 200 {
            return Err(status_error(status));
        }
        let (mut data, mut buf) = (Vec::new(), vec![0u8; 64 << 10]);
        loop {
            let mut n = 0;
            ok(WinHttpReadData(request.0, buf.as_mut_ptr() as _, buf.len() as u32, &mut n))?;
            if n == 0 {
                return Ok(data);
            }
            data.extend_from_slice(&buf[..n as usize]);
            received.store(data.len() as u64, Relaxed);
            if data.len() as u64 > max {
                return Err("File tải về lớn bất thường".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(version("v1.0.1") > version("1.0.0"));
        assert!(version("1.10.0") > version("1.9.9"));
        assert_eq!(version("v1.0.0"), version("1.0.0"));
        assert!(version("nightly") < version("0.0.1"));
        assert!(version("1.0").is_none() && version("1.0.0-beta").is_none());
        assert!(version(VERSION).is_some());
    }

    #[test]
    fn reads_a_release() {
        let json = |url: &str, digest: &str| {
            format!(
                r#"{{"tag_name":"v1.2.0","body":"\"tag_name\":\"v9.9.9\"","assets":[{{"name":"notes.txt","size":1}},
                {{"name":"fpsense.exe","size":7,"digest":{digest},"browser_download_url":"{url}"}}]}}"#
            )
        };
        let url = format!("{REPO}/releases/download/v1.2.0/fpsense.exe");
        let r = parse(json(&url, r#""sha256:ABCD""#).as_bytes()).unwrap();
        assert_eq!((r.version.as_str(), r.sha256.as_str(), r.size), ("1.2.0", "abcd", 7));
        // No checksum, a file from elsewhere, no exe attached, not JSON.
        assert!(parse(json(&url, "null").as_bytes()).is_err());
        assert!(parse(json("https://example.com/fpsense.exe", r#""sha256:ab""#).as_bytes()).is_err());
        assert!(parse(br#"{"tag_name":"v1.2.0","assets":[]}"#).is_err());
        assert!(parse(b"<html>").is_err());
    }

    #[test]
    fn hashes() {
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn swaps_the_exe_or_leaves_it_alone() {
        let dir = std::env::temp_dir().join(format!("fpsense-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("fpsense.exe");
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
        std::fs::write(&exe, "1").unwrap();
        assert!(swap(&exe).is_err());
        assert_eq!(read("fpsense.exe").as_deref(), Some("1"));
        std::fs::write(dir.join("fpsense.new"), "2").unwrap();
        std::fs::write(dir.join("fpsense.old"), "0").unwrap();
        swap(&exe).unwrap();
        assert_eq!((read("fpsense.exe").as_deref(), read("fpsense.old").as_deref(), read("fpsense.new")), (Some("2"), Some("1"), None));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Needs the network: cargo test -- --ignored
    #[test]
    #[ignore]
    fn asks_github() {
        latest().unwrap();
        assert_eq!(get(&format!("{REPO}/no-such-page"), 1 << 20, &AtomicU64::new(0)), Err(status_error(404)));
        assert!(get("https://expired.badssl.com/", 1 << 20, &AtomicU64::new(0)).is_err());
    }
}
