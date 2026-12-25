//! Finalized 1m closes shared by the line-9 bots of one host (D55): one file
//! per symbol, a 4-byte slot per minute since the epoch. A start reads the HSL
//! history here instead of downloading 90 days of it.
//!
//! A slot holds the close as a little-endian f32, or 0 for a minute nobody has
//! written. Only settled closes are written: read from REST at least a minute
//! after the minute ended. A bar read right at its end can still change, and a
//! wrong close would outlive every start. Writers put the same value in a slot,
//! so they need no lock. The files are sparse: only written minutes take disk. A
//! symbol listed inside the history window has no close at its start, so its
//! shorter history is downloaded at every start.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

use super::hsl::MinuteClose;

const MINUTE_MS: u64 = 60_000;
const SLOT: u64 = 4;

/// The shared files. Every failure leaves the caller to download, as without
/// them.
#[derive(Debug, Default)]
pub struct SharedCloses {
    dir: Option<PathBuf>,
}

impl SharedCloses {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir: Some(dir) }
    }

    pub fn is_on(&self) -> bool {
        self.dir.is_some()
    }

    fn path(&self, symbol: &str) -> Option<PathBuf> {
        let name: String = symbol
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '_' })
            .collect();
        Some(self.dir.as_ref()?.join(format!("{name}.1m.settled")))
    }

    /// The closes from `since` through `end` or the first minute not written.
    pub fn read(&self, symbol: &str, since: u64, end: u64) -> Vec<MinuteClose> {
        let Some(path) = self.path(symbol) else {
            return Vec::new();
        };
        match read_slots(&path, since, end) {
            Ok(rows) => rows,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                tracing::warn!(symbol, error = %e, "[closes] shared file not read");
                Vec::new()
            }
        }
    }

    /// Store settled `rows`.
    pub fn write(&mut self, symbol: &str, rows: &[MinuteClose]) {
        let Some(path) = self.path(symbol).filter(|_| !rows.is_empty()) else {
            return;
        };
        let written = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .and_then(|file| write_rows(&file, rows));
        if let Err(e) = written {
            tracing::warn!(symbol, error = %e, "[closes] shared files not writable; going on without them");
            self.dir = None;
        }
    }

    /// Drop a file whose closes differ from the exchange's. One that stays
    /// would be read and refused every cycle, so the store goes off.
    pub fn discard(&mut self, symbol: &str) {
        match self.path(symbol).map(std::fs::remove_file) {
            Some(Err(e)) if e.kind() != io::ErrorKind::NotFound => {
                tracing::warn!(symbol, error = %e, "[closes] shared file not removable; going on without them");
                self.dir = None;
            }
            _ => {}
        }
    }
}

fn read_slots(path: &PathBuf, since: u64, end: u64) -> io::Result<Vec<MinuteClose>> {
    let file = File::open(path)?;
    let (first, stop) = (since.div_ceil(MINUTE_MS), end / MINUTE_MS + 1);
    let stop = stop.min(file.metadata()?.len() / SLOT);
    let mut bytes = vec![0; (stop.saturating_sub(first) * SLOT) as usize];
    file.read_exact_at(&mut bytes, first * SLOT)?;
    let slots = bytes
        .chunks_exact(SLOT as usize)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    Ok((first..)
        .zip(slots)
        .take_while(|(_, close)| close.is_finite() && *close > 0.0)
        .map(|(minute, close)| MinuteClose {
            ts: minute * MINUTE_MS,
            close,
        })
        .collect())
}

fn write_rows(file: &File, rows: &[MinuteClose]) -> io::Result<()> {
    for run in rows.chunk_by(|a, b| a.ts + MINUTE_MS == b.ts) {
        let bytes: Vec<u8> = run.iter().flat_map(|c| c.close.to_le_bytes()).collect();
        file.write_all_at(&bytes, run[0].ts / MINUTE_MS * SLOT)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_798_000_020_000 / MINUTE_MS * MINUTE_MS;

    fn at(minute: u64) -> u64 {
        T0 + minute * MINUTE_MS
    }

    fn rows(minutes: std::ops::Range<u64>) -> Vec<MinuteClose> {
        minutes
            .map(|m| MinuteClose {
                ts: at(m),
                close: 1.0 + m as f32 / 8.0,
            })
            .collect()
    }

    fn store(name: &str) -> SharedCloses {
        let dir = std::env::temp_dir().join(format!("closes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        SharedCloses::new(dir)
    }

    #[test]
    fn a_second_bot_reads_what_the_first_wrote_up_to_the_first_gap() {
        let mut first = store("gap");
        let mut second = SharedCloses::new(first.dir.clone().unwrap());
        assert!(second.read("A/USDT:USDT", at(0), at(9)).is_empty());
        first.write("A/USDT:USDT", &rows(0..5));
        first.write("A/USDT:USDT", &rows(6..9));
        assert_eq!(second.read("A/USDT:USDT", at(1), at(8)), rows(1..5));
        first.write("A/USDT:USDT", &rows(4..6));
        assert_eq!(second.read("A/USDT:USDT", at(0), at(7)), rows(0..8));
        assert_eq!(second.read("A/USDT:USDT", at(0), at(500)), rows(0..9));
        assert!(second.read("A/USDT:USDT", at(9), at(500)).is_empty());
        assert!(second.read("B/USDT:USDT", at(0), at(9)).is_empty());
        // Not written from the start of the window: nothing to build on.
        first.write("C/USDT:USDT", &rows(3..9));
        assert!(second.read("C/USDT:USDT", at(0), at(8)).is_empty());
        second.discard("A/USDT:USDT");
        assert!(first.read("A/USDT:USDT", at(0), at(9)).is_empty());
    }

    #[test]
    fn a_file_that_cannot_be_removed_turns_the_store_off() {
        let mut store = store("stuck");
        store.discard("A/USDT:USDT");
        assert!(store.dir.is_some(), "nothing to remove");
        std::fs::create_dir(store.path("A/USDT:USDT").unwrap()).unwrap();
        store.discard("A/USDT:USDT");
        assert!(store.dir.is_none());
    }

    #[test]
    fn an_unusable_directory_turns_the_store_off() {
        let mut store = SharedCloses::new("/proc/none".into());
        store.write("A/USDT:USDT", &rows(0..2));
        assert!(store.dir.is_none());
        assert!(store.read("A/USDT:USDT", at(0), at(2)).is_empty());
    }
}
