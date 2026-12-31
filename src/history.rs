//! Reads the session logs back for the manager window.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Outcome {
    Running,
    Clean,
    Bsod,
    PowerLoss,
    AppKilled,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    /// Start time, readable.
    pub title: String,
    pub outcome: Outcome,
    pub errors: usize,
    pub marks: usize,
    pub duration: String,
    pub lines: Vec<String>,
    /// Has measurements, in `path` with the extension csv.
    pub measured: bool,
}

#[derive(Default)]
pub struct History {
    cache: HashMap<PathBuf, ((u64, Option<SystemTime>, bool, bool), Entry)>,
    /// Newest first.
    pub entries: Vec<Entry>,
}

const MAX_BYTES: usize = 2_000_000;

impl History {
    /// Rescans the folder, re-reading only files that changed.
    pub fn refresh(&mut self, dir: &Path) {
        let mut cache = HashMap::new();
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = e.path();
            let Ok(meta) = e.metadata() else { continue };
            if path.extension().is_none_or(|x| x != "log") {
                continue;
            }
            let running = path.with_extension("live").exists();
            let stamp = (meta.len(), meta.modified().ok(), running, path.with_extension("csv").exists());
            let old = self.cache.remove(&path).filter(|c| c.0 == stamp);
            let item = old.or_else(|| {
                let bytes = std::fs::read(&path).ok()?;
                let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_BYTES)]);
                Some((stamp, parse(&path, &text, running)))
            });
            if let Some(i) = item {
                cache.insert(path, i);
            }
        }
        self.cache = cache;
        self.entries = self.cache.values().map(|c| c.1.clone()).collect();
        self.entries.sort_by(|a, b| b.path.cmp(&a.path));
    }
}

fn parse(path: &Path, text: &str, running: bool) -> Entry {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let outcome = match () {
        _ if running => Outcome::Running,
        _ if stem.ends_with("_BSOD") => Outcome::Bsod,
        _ if stem.ends_with("_POWERLOSS") => Outcome::PowerLoss,
        _ if stem.ends_with("_APPKILLED") => Outcome::AppKilled,
        _ => Outcome::Clean,
    };
    let title = match (stem.get(..10), stem.get(11..19)) {
        (Some(d), Some(t)) => format!("{d}  {}", t.replace('-', ":")),
        _ => stem.to_string(),
    };
    let lines: Vec<String> = text.lines().map(String::from).collect();
    let count = |k: &str| lines.iter().filter(|l| kind(l) == Some(k)).count();
    let duration = lines.iter().rev().find_map(|l| l.split_once("[+")?.1.split_once(']')).map_or("", |d| d.0);
    // After a crash the report knows better than the last log line.
    let reported = lines.iter().rev().find_map(|l| l.starts_with("Lần cuối").then(|| l.split_once("| timer "))?).map(|r| r.1);
    Entry {
        path: path.into(),
        title,
        outcome,
        errors: count("ERROR"),
        marks: count("MARK"),
        duration: reported.unwrap_or(duration).split(' ').next().unwrap_or_default().into(),
        lines,
        measured: path.with_extension("csv").exists(),
    }
}

/// `[10:02:30] [+0:00:05] ERROR  text` -> `ERROR`
pub fn kind(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('[')?.split_once("[+")?.1.split_once("] ")?.1;
    rest.split_whitespace().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_crashed_session() {
        let text = "[10:02:26] [+0:00:00] START  x\r\n[10:02:29] [+0:00:03] MARK   #1 ERROR\r\n[10:02:30] [+0:00:05] ERROR  CRASH a.exe\r\n\r\n===== P =====\r\nLần cuối còn sống: 2026-12-31 10:03:00 | timer 0:00:34 (đang pause)\r\n";
        let e = parse(Path::new("C:/x/2026-12-31_10-02-26_BSOD.log"), text, false);
        assert_eq!((e.title.as_str(), e.outcome, e.errors, e.marks, e.duration.as_str()), ("2026-12-31  10:02:26", Outcome::Bsod, 1, 1, "0:00:34"));
        let e = parse(Path::new("ổ.log"), "[10:02:26] [+0:00:07] END    x", true);
        assert_eq!((e.outcome, e.duration.as_str()), (Outcome::Running, "0:00:07"));
    }
}
