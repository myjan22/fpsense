//! Settings. Every value is an integer, so one can be sent to the core process in a single
//! window message. The core is the only writer of the file; the manager window only reads it.

use std::path::Path;

macro_rules! settings {
    ($($key:ident $name:literal $default:expr, $min:expr, $max:expr;)*) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        #[repr(usize)]
        pub enum Key { $($key),* }
        pub const KEYS: &[Key] = &[$(Key::$key),*];
        const SPEC: &[(&str, i32, i32, i32)] = &[$(($name, $default, $min, $max)),*];
    };
}

const CTRL_ALT: i32 = 0x300;

settings! {
    Overlay "overlay" 0, 0, 1;
    X "x" 40, -100_000, 100_000;
    Y "y" 40, -100_000, 100_000;
    Scale "scale" 100, 50, 400;
    Opacity "opacity" 90, 10, 100;
    Theme "theme" 0, 0, crate::render::THEMES.len() as i32 - 1;
    Layout "layout" 0, 0, crate::render::LAYOUTS.len() as i32 - 1;
    Locked "locked" 0, 0, 1;
    ShowStarted "show_started" 1, 0, 1;
    ShowMarks "show_marks" 1, 0, 1;
    ShowErrors "show_errors" 1, 0, 1;
    HoverBar "hover_bar" 1, 0, 1;
    Pulse "pulse" 1, 0, 1;
    Sound "sound" 0, 0, 1;
    Notify "notify" 1, 0, 1;
    MonApp "monitor_app" 1, 0, 1;
    MonGpu "monitor_gpu" 1, 0, 1;
    MonHardware "monitor_hardware" 1, 0, 1;
    MonDisk "monitor_disk" 1, 0, 1;
    MonMemory "monitor_memory" 1, 0, 1;
    RecordForeground "record_foreground" 1, 0, 1;
    Autostart "autostart" 0, 0, 1;
    KeepInTray "keep_in_tray" 1, 0, 1;
    KeyPause "key_pause" CTRL_ALT | b'S' as i32, 0, 0xFFF;
    KeyReset "key_reset" CTRL_ALT | b'R' as i32, 0, 0xFFF;
    KeyMark "key_mark" CTRL_ALT | b'M' as i32, 0, 0xFFF;
    KeyAttach "key_attach" CTRL_ALT | b'G' as i32, 0, 0xFFF;
    KeyLock "key_lock" CTRL_ALT | b'L' as i32, 0, 0xFFF;
    KeyOverlay "key_overlay" CTRL_ALT | b'H' as i32, 0, 0xFFF;
    Metrics "metrics" 1, 0, 1;
    Fps "fps" 0, 0, 1;
    ShowFps "show_fps" 1, 0, 1;
    ShowCpu "show_cpu" 1, 0, 1;
    ShowRam "show_ram" 1, 0, 1;
    ShowGpu "show_gpu" 1, 0, 1;
    ShowTemp "show_temp" 1, 0, 1;
    Rtss "rtss" 0, 0, 1;
    Graph "graph" 1, 0, 1;
    GraphFps "graph_fps" 1, 0, 1;
    GraphCpu "graph_cpu" 1, 0, 1;
    GraphRam "graph_ram" 0, 0, 1;
    GraphGpu "graph_gpu" 1, 0, 1;
    GraphTemp "graph_temp" 0, 0, 1;
    Glass "glass" 1, 0, 1;
    KeyEnd "key_end" CTRL_ALT | b'E' as i32, 0, 0xFFF;
    EndWithGame "end_with_game" 1, 0, 1;
    CheckUpdates "check_updates" 1, 0, 1;
}

/// Hotkey settings in the order of `ipc::HOTKEY_COMMANDS`.
pub const HOTKEYS: [Key; 7] = [Key::KeyPause, Key::KeyReset, Key::KeyEnd, Key::KeyMark, Key::KeyAttach, Key::KeyLock, Key::KeyOverlay];

#[derive(Clone, PartialEq, Debug)]
pub struct Config(Vec<i32>);

impl Default for Config {
    fn default() -> Self {
        Config(SPEC.iter().map(|s| s.1).collect())
    }
}

impl Config {
    pub fn get(&self, k: Key) -> i32 {
        self.0[k as usize]
    }

    pub fn on(&self, k: Key) -> bool {
        self.get(k) != 0
    }

    /// Returns whether the value changed.
    pub fn set(&mut self, k: Key, v: i32) -> bool {
        let (_, _, min, max) = SPEC[k as usize];
        let v = v.clamp(min, max);
        std::mem::replace(&mut self.0[k as usize], v) != v
    }

    fn parse(text: &str) -> Config {
        let mut c = Config::default();
        for (name, value) in text.lines().filter_map(|l| l.split_once('=')) {
            let key = SPEC.iter().position(|s| s.0 == name.trim());
            if let (Some(i), Ok(v)) = (key, value.trim().parse()) {
                c.set(KEYS[i], v);
            }
        }
        c
    }

    fn to_text(&self) -> String {
        SPEC.iter().zip(&self.0).map(|(s, v)| format!("{}={v}\r\n", s.0)).collect()
    }

    pub fn load(dir: &Path) -> Config {
        Config::parse(&std::fs::read_to_string(dir.join("config.ini")).unwrap_or_default())
    }

    /// Replaces the file in one step, so a reader or a power cut never sees half of it.
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let tmp = dir.join("config.tmp");
        std::fs::write(&tmp, self.to_text())?;
        std::fs::rename(tmp, dir.join("config.ini"))
    }
}

pub const ALT: i32 = 0x100;
pub const CTRL: i32 = 0x200;
pub const SHIFT: i32 = 0x400;

/// Hotkeys are stored as modifiers (Win32 MOD_* flags) << 8 | virtual key; 0 is "none".
pub fn hotkey_name(k: i32) -> String {
    let vk = (k & 0xFF) as u8;
    let key = match vk {
        b'A'..=b'Z' | b'0'..=b'9' => (vk as char).to_string(),
        0x70..=0x7B => format!("F{}", vk - 0x6F),
        _ => return "Không dùng".into(),
    };
    let mods = [(CTRL, "Ctrl+"), (ALT, "Alt+"), (SHIFT, "Shift+")];
    mods.iter().filter(|(m, _)| k & m != 0).map(|(_, n)| *n).collect::<String>() + &key
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_old_files() {
        let mut c = Config::default();
        assert!(c.set(Key::Theme, 3) && !c.set(Key::Theme, 3));
        c.set(Key::X, -500);
        assert_eq!(Config::parse(&c.to_text()), c);
        // Written by the previous version; junk and out-of-range values are tolerated.
        let old = Config::parse("x=1685\r\ny=968\r\nscale=9999\r\nlocked=0\r\njunk\r\ntheme=abc\r\n");
        assert_eq!((old.get(Key::X), old.get(Key::Scale), old.get(Key::Theme)), (1685, 400, 0));
        assert!(!old.on(Key::Overlay));
    }

    #[test]
    fn hotkey_names() {
        assert_eq!(hotkey_name(Config::default().get(Key::KeyPause)), "Ctrl+Alt+S");
        assert_eq!(hotkey_name(SHIFT | 0x7B), "Shift+F12");
        assert_eq!(hotkey_name(0), "Không dùng");
    }
}
