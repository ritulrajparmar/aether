//! Size-rotated engine log file (HANDOFF.md Phase 1 item 6): `logs/engine.log`, then
//! `engine.log.1` .. `engine.log.<keep>`, all 0600.
//!
//! The drain tasks must never block on disk (a stalled drain fills the ~64 KiB pipe and freezes
//! llama-server), so lines go through a bounded channel with `try_send` to one writer thread.
//! Lines that don't fit are counted and reported in the file as a marker line.

use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::time::{SystemTime, UNIX_EPOCH};

/// `[engine_log]` in config.toml.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogFileConfig {
    /// Write engine stdout/stderr to `logs/engine.log` (the in-memory ring is always kept).
    pub enabled: bool,
    /// Rotate when the current file would grow past this many bytes.
    pub max_bytes: u64,
    /// Rotated files to keep (`engine.log.1` is the newest). 0 keeps none.
    pub keep: u32,
}

impl Default for LogFileConfig {
    fn default() -> Self {
        LogFileConfig {
            enabled: true,
            max_bytes: 10 * 1024 * 1024,
            keep: 3,
        }
    }
}

impl LogFileConfig {
    pub const MIN_BYTES: u64 = 4096;
    pub const MAX_KEEP: u32 = 50;

    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.max_bytes >= Self::MIN_BYTES,
            "engine_log.max_bytes must be at least {}",
            Self::MIN_BYTES
        );
        anyhow::ensure!(
            self.keep <= Self::MAX_KEEP,
            "engine_log.keep must be at most {}",
            Self::MAX_KEEP
        );
        Ok(())
    }
}

/// Lines queued for the writer before new ones are dropped.
const QUEUE: usize = 8192;

/// Cheap, cloneable sender side. The writer thread exits when every clone is dropped.
#[derive(Clone)]
pub struct LogFile {
    tx: SyncSender<String>,
    dropped: Arc<AtomicU64>,
}

impl LogFile {
    /// Open (append) `path` and start the writer thread. Fails if the file can't be opened.
    pub fn start(path: PathBuf, cfg: &LogFileConfig) -> io::Result<LogFile> {
        let file = RotatingFile::open(path, cfg.max_bytes, cfg.keep)?;
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let dropped = Arc::new(AtomicU64::new(0));
        let d2 = dropped.clone();
        std::thread::Builder::new()
            .name("aether-engine-log".into())
            .spawn(move || writer(rx, file, d2))?;
        Ok(LogFile { tx, dropped })
    }

    /// Queue one line; never blocks. `stream` is "out" or "err".
    pub fn send(&self, stream: &str, line: &str) {
        let rec = format!("{} {stream} {line}", rfc3339_now());
        match self.tx.try_send(rec) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// Lines dropped since the last marker was written.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

fn writer(rx: Receiver<String>, mut file: RotatingFile, dropped: Arc<AtomicU64>) {
    let mut warned = false;
    let mut report = |r: io::Result<()>| {
        if let Err(e) = r
            && !warned
        {
            warned = true;
            tracing::warn!("engine log file: {e}; further write errors are not reported");
        }
    };
    loop {
        // Flush only when the queue is empty, so bursts are written in big chunks.
        let line = match rx.try_recv() {
            Ok(l) => l,
            Err(TryRecvError::Empty) => {
                report(file.flush());
                match rx.recv() {
                    Ok(l) => l,
                    Err(_) => break,
                }
            }
            Err(TryRecvError::Disconnected) => break,
        };
        let n = dropped.swap(0, Ordering::Relaxed);
        if n > 0 {
            let marker = format!("{} aetherd {n} engine log lines dropped (writer behind)", rfc3339_now());
            report(file.write_line(&marker));
        }
        report(file.write_line(&line));
    }
    report(file.flush());
}

/// The file itself. Synchronous; used only from the writer thread (and tests).
pub struct RotatingFile {
    path: PathBuf,
    max_bytes: u64,
    keep: u32,
    out: BufWriter<File>,
    size: u64,
}

fn open_private(path: &Path) -> io::Result<File> {
    let f = OpenOptions::new().create(true).append(true).mode(0o600).open(path)?;
    // `mode` only applies on create; tighten a pre-existing file too.
    f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(f)
}

impl RotatingFile {
    pub fn open(path: PathBuf, max_bytes: u64, keep: u32) -> io::Result<Self> {
        let f = open_private(&path)?;
        let size = f.metadata()?.len();
        Ok(RotatingFile {
            path,
            max_bytes: max_bytes.max(2),
            keep,
            out: BufWriter::with_capacity(64 * 1024, f),
            size,
        })
    }

    fn rotated(&self, i: u32) -> PathBuf {
        let mut s = self.path.clone().into_os_string();
        s.push(format!(".{i}"));
        PathBuf::from(s)
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.out.flush()?;
        if self.keep == 0 {
            std::fs::remove_file(&self.path)?;
        } else {
            let _ = std::fs::remove_file(self.rotated(self.keep));
            for i in (1..self.keep).rev() {
                let from = self.rotated(i);
                if from.exists() {
                    std::fs::rename(&from, self.rotated(i + 1))?;
                }
            }
            std::fs::rename(&self.path, self.rotated(1))?;
        }
        self.out = BufWriter::with_capacity(64 * 1024, open_private(&self.path)?);
        self.size = 0;
        Ok(())
    }

    /// Append `line` plus '\n'. A line longer than `max_bytes` is cut so no file exceeds it.
    pub fn write_line(&mut self, line: &str) -> io::Result<()> {
        let cap = (self.max_bytes - 1) as usize;
        let mut bytes = line.as_bytes();
        if bytes.len() > cap {
            let mut end = cap;
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            bytes = &bytes[..end];
        }
        let need = bytes.len() as u64 + 1;
        if self.size > 0 && self.size + need > self.max_bytes {
            self.rotate()?;
        }
        self.out.write_all(bytes)?;
        self.out.write_all(b"\n")?;
        self.size += need;
        Ok(())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` (UTC), without a date-time dependency.
pub fn rfc3339_now() -> String {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    rfc3339(d.as_secs() as i64, d.subsec_millis())
}

fn rfc3339(secs: i64, millis: u32) -> String {
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        sod / 3600,
        sod / 60 % 60,
        sod % 60
    )
}

/// Days since 1970-01-01 to (year, month, day); Howard Hinnant's `civil_from_days`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn timestamps() {
        assert_eq!(rfc3339(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339(951_782_400, 7), "2000-02-29T00:00:00.007Z");
        assert_eq!(rfc3339(1_796_225_433, 999), "2026-12-02T15:30:33.999Z");
        assert_eq!(rfc3339_now().len(), 24);
    }

    #[test]
    fn appends_to_existing_file_and_tightens_mode() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("engine.log");
        std::fs::write(&p, "old line\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        let mut f = RotatingFile::open(p.clone(), 1 << 20, 3).unwrap();
        f.write_line("new line").unwrap();
        f.flush().unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "old line\nnew line\n");
        assert_eq!(mode(&p), 0o600);
    }

    #[test]
    fn rotation_is_bounded_by_size_and_keep() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("engine.log");
        let mut f = RotatingFile::open(p.clone(), 100, 2).unwrap();
        for i in 0..100 {
            f.write_line(&format!("line {i:04} ...................")).unwrap(); // 30 bytes + \n
        }
        f.flush().unwrap();
        let names: Vec<String> = {
            let mut v: Vec<_> = std::fs::read_dir(d.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        };
        assert_eq!(names, ["engine.log", "engine.log.1", "engine.log.2"]);
        for n in &names {
            let q = d.path().join(n);
            assert!(std::fs::metadata(&q).unwrap().len() <= 100, "{n}");
            assert_eq!(mode(&q), 0o600, "{n}");
        }
        // Newest last line in engine.log; .1 holds the lines just before it.
        let cur = std::fs::read_to_string(&p).unwrap();
        assert!(cur.ends_with("line 0099 ...................\n"), "{cur}");
        let one = std::fs::read_to_string(d.path().join("engine.log.1")).unwrap();
        assert!(one.contains("line 0096"), "{one}");
    }

    #[test]
    fn keep_zero_and_oversized_lines() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("engine.log");
        let mut f = RotatingFile::open(p.clone(), 10, 0).unwrap();
        f.write_line("aaaa").unwrap();
        f.write_line("ééééééééé").unwrap(); // 18 bytes: cut at a char boundary
        f.flush().unwrap();
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
        let t = std::fs::read_to_string(&p).unwrap();
        assert_eq!(t, "éééé\n");
    }

    #[test]
    fn full_queue_drops_and_counts_instead_of_blocking() {
        let (tx, rx) = mpsc::sync_channel(4);
        let lf = LogFile {
            tx,
            dropped: Arc::default(),
        };
        for i in 0..10 {
            lf.send("err", &format!("l{i}"));
        }
        assert_eq!(lf.dropped(), 6);
        // The writer reports the drop before the next line.
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("engine.log");
        let file = RotatingFile::open(p.clone(), 1 << 20, 1).unwrap();
        let dropped = lf.dropped.clone();
        drop(lf);
        writer(rx, file, dropped);
        let t = std::fs::read_to_string(&p).unwrap();
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines.len(), 5, "{t}");
        assert!(lines[0].ends_with("aetherd 6 engine log lines dropped (writer behind)"));
        assert!(lines[1].ends_with(" err l0") && lines[4].ends_with(" err l3"), "{t}");
    }

    #[test]
    fn config_validation() {
        assert!(LogFileConfig::default().validate().is_ok());
        let mut c = LogFileConfig {
            max_bytes: 100,
            ..Default::default()
        };
        assert!(c.validate().is_err());
        c.max_bytes = 4096;
        c.keep = 51;
        assert!(c.validate().is_err());
    }
}
