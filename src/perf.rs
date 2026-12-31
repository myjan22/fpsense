//! Performance samples: the CSV written next to each log, and its summary.

use std::path::Path;

/// One second of measurements. `None` means "not available", never zero.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Sample {
    pub fps: Option<f32>,
    /// 1% low of the whole session, in FPS.
    pub low: Option<f32>,
    /// Longest frame of the last second, in milliseconds.
    pub worst: Option<f32>,
    pub cpu: Option<f32>,
    pub ram_mb: Option<f32>,
    pub gpu: Option<f32>,
    pub gpu_temp: Option<f32>,
    pub vram_mb: Option<f32>,
    pub game: String,
    pub game_cpu: Option<f32>,
    pub game_ram_mb: Option<f32>,
}

/// A sample with its position on the timer, in seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub at: f32,
    pub s: Sample,
}

pub const HEADER: &str = "time,elapsed_s,fps,fps_1pct_low,worst_frame_ms,cpu_pct,ram_mb,gpu_pct,gpu_temp_c,vram_mb,game,game_cpu_pct,game_ram_mb\r\n";

impl Sample {
    pub fn is_empty(&self) -> bool {
        self.fps.is_none() && self.cpu.is_none() && self.ram_mb.is_none() && self.gpu.is_none()
    }

    pub fn to_csv(&self, time: &str, elapsed_ms: i64) -> String {
        let f = |v: Option<f32>, digits: usize| v.map_or(String::new(), |v| format!("{v:.digits$}"));
        let game: String = self.game.chars().filter(|c| !matches!(c, ',' | '"' | '\r' | '\n')).collect();
        format!(
            "{time},{},{},{},{},{},{},{},{},{},{game},{},{}\r\n",
            elapsed_ms / 1000,
            f(self.fps, 1),
            f(self.low, 1),
            f(self.worst, 1),
            f(self.cpu, 0),
            f(self.ram_mb, 0),
            f(self.gpu, 0),
            f(self.gpu_temp, 0),
            f(self.vram_mb, 0),
            f(self.game_cpu, 0),
            f(self.game_ram_mb, 0),
        )
    }

    /// `FPS 143 | CPU 45% | ...`, only what is known.
    pub fn describe(&self) -> String {
        let mut v = Vec::new();
        let mut add = |x: Option<f32>, f: &dyn Fn(f32) -> String| v.extend(x.map(f));
        add(self.fps, &|x| format!("FPS {x:.0}"));
        add(self.worst, &|x| format!("frame chậm nhất {x:.0} ms"));
        add(self.cpu, &|x| format!("CPU {x:.0}%"));
        add(self.ram_mb, &|x| format!("RAM {:.1} GB", x / 1024.0));
        add(self.gpu, &|x| format!("GPU {x:.0}%"));
        add(self.gpu_temp, &|x| format!("GPU {x:.0}°C"));
        add(self.vram_mb, &|x| format!("VRAM {:.1} GB", x / 1024.0));
        v.join(" | ")
    }
}

fn parse_line(line: &str) -> Option<Row> {
    let c: Vec<_> = line.split(',').collect();
    if c.len() != 13 {
        return None;
    }
    let n = |i: usize| c[i].parse::<f32>().ok().filter(|v| v.is_finite());
    Some(Row {
        at: n(1)?,
        s: Sample {
            fps: n(2),
            low: n(3),
            worst: n(4),
            cpu: n(5),
            ram_mb: n(6),
            gpu: n(7),
            gpu_temp: n(8),
            vram_mb: n(9),
            game: c[10].into(),
            game_cpu: n(11),
            game_ram_mb: n(12),
        },
    })
}

/// Skips the header and anything a crash left damaged.
pub fn read(path: &Path) -> Vec<Row> {
    let bytes = std::fs::read(path).unwrap_or_default();
    String::from_utf8_lossy(&bytes).lines().filter_map(parse_line).collect()
}

/// The program that was measured longest while it was producing frames.
pub fn main_game(rows: &[Row]) -> Option<&str> {
    let mut seen: Vec<(&str, usize)> = Vec::new();
    for r in rows.iter().filter(|r| r.s.fps.is_some() && !r.s.game.is_empty()) {
        match seen.iter_mut().find(|s| s.0 == r.s.game) {
            Some(s) => s.1 += 1,
            None => seen.push((&r.s.game, 1)),
        }
    }
    seen.into_iter().max_by_key(|s| s.1).map(|s| s.0)
}

pub fn summary(rows: &[Row]) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(game) = main_game(rows) {
        let fps: Vec<f32> = rows.iter().filter(|r| r.s.game == game).filter_map(|r| r.s.fps).collect();
        let low = rows.iter().rev().filter(|r| r.s.game == game).find_map(|r| r.s.low);
        parts.push(format!("{game}: FPS trung bình {:.0}", fps.iter().sum::<f32>() / fps.len() as f32));
        parts.extend(low.map(|l| format!("1% low {l:.0}")));
    }
    let col = |f: fn(&Sample) -> Option<f32>| {
        let v: Vec<f32> = rows.iter().filter_map(|r| f(&r.s)).collect();
        (!v.is_empty()).then(|| (v.iter().sum::<f32>() / v.len() as f32, v.iter().copied().fold(f32::MIN, f32::max)))
    };
    parts.extend(col(|s| s.cpu).map(|(a, m)| format!("CPU {a:.0}% (cao nhất {m:.0}%)")));
    parts.extend(col(|s| s.gpu).map(|(a, m)| format!("GPU {a:.0}% (cao nhất {m:.0}%)")));
    parts.extend(col(|s| s.gpu_temp).map(|(_, m)| format!("GPU nóng nhất {m:.0}°C")));
    parts.extend(col(|s| s.ram_mb).map(|(_, m)| format!("RAM cao nhất {:.1} GB", m / 1024.0)));
    (!parts.is_empty()).then(|| parts.join(" | "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(fps: Option<f32>, game: &str) -> Sample {
        Sample { fps, low: fps.map(|f| f / 2.0), cpu: Some(40.0), gpu_temp: Some(71.0), ram_mb: Some(14_540.0), game: game.into(), ..Default::default() }
    }

    #[test]
    fn csv_round_trip_survives_damage() {
        let dir = std::env::temp_dir().join(format!("fpsense-perf-{}.csv", std::process::id()));
        let mut text = HEADER.to_string();
        text += &sample(Some(143.5), "a,b.exe").to_csv("10:00:00", 5_400);
        text += &sample(None, "").to_csv("10:00:01", 6_400);
        let mut bytes = text.into_bytes();
        bytes.extend([0u8; 300]); // what NTFS may leave behind after a power cut
        std::fs::write(&dir, bytes).unwrap();
        let rows = read(&dir);
        std::fs::remove_file(dir).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].at, rows[0].s.fps, rows[0].s.game.as_str()), (5.0, Some(143.5), "ab.exe"));
        assert_eq!((rows[1].s.fps, rows[1].s.gpu), (None, None));
        assert_eq!(rows[0].s.describe(), "FPS 144 | CPU 40% | RAM 14.2 GB | GPU 71°C");
    }

    #[test]
    fn summary_ignores_other_programs() {
        let row = |fps, game| Row { at: 0.0, s: sample(fps, game) };
        let rows = [row(Some(100.0), "game.exe"), row(Some(120.0), "game.exe"), row(Some(10.0), "chrome.exe"), row(None, "")];
        let s = summary(&rows).unwrap();
        assert!(s.starts_with("game.exe: FPS trung bình 110 | 1% low 60 | CPU 40%"), "{s}");
        assert_eq!(summary(&[]), None);
    }
}
