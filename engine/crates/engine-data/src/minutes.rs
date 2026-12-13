//! The engine's 1m store for intrabar matching: `<dir>/<SYMBOL>/<day>.npy`,
//! one file per 30-day block starting `day` days after the epoch, rows
//! `[ts, o, h, l, c, volume, turnover]`. Only the symbol-hours a backtest
//! asks for are kept, so the store stays small; passivbot's caches fill it
//! before anything is downloaded.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use engine_core::domain::market::{Candle, DAY_MS, HOUR_MS, Ms};
use engine_core::ports::{IntrabarSource, MinuteSource, PortError};

use crate::fetch::Fetcher;
use crate::npy;
use crate::source::{STORE_COLS, port, sort_unique_by_ts};

pub const BLOCK_MS: Ms = 30 * DAY_MS;
/// Blocks kept in memory; each is about 2.5 MB.
const CACHE_BLOCKS: usize = 64;

type Rows = Arc<Vec<[f64; STORE_COLS]>>;

pub struct MinuteStore {
    pub dir: PathBuf,
    cache: Mutex<BTreeMap<(String, Ms), Rows>>,
}

/// Start of the 30-day block holding `ts`.
pub fn block_of(ts: Ms) -> Ms {
    ts.div_euclid(BLOCK_MS) * BLOCK_MS
}

impl MinuteStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            cache: Mutex::new(BTreeMap::new()),
        }
    }

    fn path(&self, symbol: &str, block: Ms) -> PathBuf {
        self.dir
            .join(symbol)
            .join(format!("{}.npy", block / DAY_MS))
    }

    /// Rows of one block, sorted and unique by ts.
    pub fn block(&self, symbol: &str, block: Ms) -> Result<Rows> {
        let key = (symbol.to_string(), block);
        if let Some(r) = self.cache.lock().expect("cache lock").get(&key) {
            return Ok(Arc::clone(r));
        }
        let p = self.path(symbol, block);
        let mut rows: Vec<[f64; STORE_COLS]> = Vec::new();
        if p.exists() {
            let t = npy::read(&p)?;
            anyhow::ensure!(t.cols >= STORE_COLS, "{}: {} columns", p.display(), t.cols);
            rows = t
                .rows()
                .map(|r| r[..STORE_COLS].try_into().expect("7 columns"))
                .collect();
            sort_unique_by_ts(&mut rows, |r| r[0] as Ms);
        }
        let rows = Arc::new(rows);
        let mut c = self.cache.lock().expect("cache lock");
        if c.len() >= CACHE_BLOCKS {
            c.clear();
        }
        c.insert(key, Arc::clone(&rows));
        Ok(rows)
    }

    /// Merges `new` (all inside `block`) into the block; stored minutes are
    /// kept. Returns how many rows were added.
    pub fn merge(&self, symbol: &str, block: Ms, new: &[[f64; STORE_COLS]]) -> Result<usize> {
        let old = self.block(symbol, block)?;
        let mut all: Vec<[f64; STORE_COLS]> = old.to_vec();
        all.extend(new.iter().filter(|r| block_of(r[0] as Ms) == block));
        sort_unique_by_ts(&mut all, |r| r[0] as Ms);
        let added = all.len() - old.len();
        if added > 0 {
            let p = self.path(symbol, block);
            fs::create_dir_all(p.parent().expect("block file has a parent"))?;
            let flat: Vec<f64> = all.iter().flatten().copied().collect();
            npy::write(&p, STORE_COLS, &flat)?;
            self.cache
                .lock()
                .expect("cache lock")
                .remove(&(symbol.to_string(), block));
        }
        Ok(added)
    }

    /// Minutes of `[hour, hour + 1h)` held for `symbol`.
    fn hour_rows(&self, symbol: &str, hour: Ms) -> Result<Vec<[f64; STORE_COLS]>> {
        let rows = self.block(symbol, block_of(hour))?;
        let lo = rows.partition_point(|r| (r[0] as Ms) < hour);
        let hi = rows.partition_point(|r| (r[0] as Ms) < hour + HOUR_MS);
        Ok(rows[lo..hi].to_vec())
    }
}

impl IntrabarSource for MinuteStore {
    fn minutes(&self, symbol: &str, hour: Ms) -> Result<Option<Vec<Candle>>, PortError> {
        let rows = self.hour_rows(symbol, hour).map_err(port)?;
        if rows.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            rows.iter()
                .map(|r| Candle {
                    ts: r[0] as Ms,
                    open: r[1],
                    high: r[2],
                    low: r[3],
                    close: r[4],
                    turnover: r[6],
                })
                .collect(),
        ))
    }
}

/// What [`fill_minutes`] did for one symbol.
#[derive(Debug, Default, PartialEq)]
pub struct MinuteFill {
    pub from_cache: usize,
    pub downloaded: usize,
    /// Hours still without minutes (the exchange has none, or they are not closed yet).
    pub still_missing: usize,
}

/// Puts the minutes of `hours` (hour starts) into `store`: passivbot's
/// caches first, then `fetch` for whole hours neither holds. Hours that
/// have not closed by `now` are skipped.
pub fn fill_minutes(
    store: &MinuteStore,
    cache: Option<&dyn MinuteSource>,
    fetch: &dyn Fetcher,
    symbol: &str,
    hours: &BTreeSet<Ms>,
    now: Ms,
) -> Result<MinuteFill> {
    let closed_before = now.div_euclid(HOUR_MS) * HOUR_MS;
    let mut todo: BTreeSet<Ms> = BTreeSet::new();
    for &h in hours.iter().filter(|&&h| h < closed_before) {
        if store.hour_rows(symbol, h)?.is_empty() {
            todo.insert(h);
        }
    }
    let mut out = MinuteFill::default();
    if todo.is_empty() {
        return Ok(out);
    }
    if let Some(c) = cache {
        let mins = c.minutes(symbol).map_err(|e| anyhow::anyhow!("{e}"))?;
        let mut by_block: BTreeMap<Ms, Vec<[f64; STORE_COLS]>> = BTreeMap::new();
        for m in &mins {
            if todo.contains(&m.ts.div_euclid(HOUR_MS).saturating_mul(HOUR_MS)) {
                by_block.entry(block_of(m.ts)).or_default().push([
                    m.ts as f64,
                    m.open,
                    m.high,
                    m.low,
                    m.close,
                    m.volume,
                    m.volume * m.close,
                ]);
            }
        }
        for (b, rows) in by_block {
            out.from_cache += store.merge(symbol, b, &rows)?;
        }
        todo.retain(|&h| store.hour_rows(symbol, h).is_ok_and(|r| r.is_empty()));
    }
    for (lo, hi) in runs(&todo) {
        let rows = fetch.klines(symbol, 1, lo, hi)?;
        let mut by_block: BTreeMap<Ms, Vec<[f64; STORE_COLS]>> = BTreeMap::new();
        for r in rows {
            by_block.entry(block_of(r[0] as Ms)).or_default().push(r);
        }
        for (b, rows) in by_block {
            out.downloaded += store.merge(symbol, b, &rows)?;
        }
    }
    for &h in &todo {
        if store.hour_rows(symbol, h)?.is_empty() {
            out.still_missing += 1;
        }
    }
    Ok(out)
}

/// Consecutive hours merged into `[start, end)` ranges.
fn runs(hours: &BTreeSet<Ms>) -> Vec<(Ms, Ms)> {
    let mut out: Vec<(Ms, Ms)> = Vec::new();
    for &h in hours {
        match out.last_mut() {
            Some(r) if r.1 == h => r.1 = h + HOUR_MS,
            _ => out.push((h, h + HOUR_MS)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::domain::market::MINUTE_MS;

    struct Fake;
    impl Fetcher for Fake {
        fn klines(
            &self,
            _: &str,
            interval_min: i64,
            start: Ms,
            end: Ms,
        ) -> Result<Vec<[f64; STORE_COLS]>> {
            let step = interval_min * MINUTE_MS;
            Ok((start / step..end / step)
                .map(|i| {
                    let t = (i * step) as f64;
                    [t, 1.0, 2.0, 0.5, 1.5, 10.0, 15.0]
                })
                .collect())
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("engine-minutes-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn fills_only_requested_hours_and_reads_them_back() {
        let d = tmp("fill");
        let store = MinuteStore::new(&d);
        let h0 = BLOCK_MS - HOUR_MS; // the last hour of block 0
        let hours = BTreeSet::from([h0, h0 + HOUR_MS, h0 + 5 * HOUR_MS]);
        let r = fill_minutes(&store, None, &Fake, "AUSDT", &hours, 10 * BLOCK_MS).unwrap();
        assert_eq!(r.downloaded, 180);
        assert_eq!(r.still_missing, 0);
        let m = store.minutes("AUSDT", h0 + HOUR_MS).unwrap().unwrap();
        assert_eq!(m.len(), 60);
        assert_eq!(m[0].ts, BLOCK_MS);
        assert!(store.minutes("AUSDT", h0 + 2 * HOUR_MS).unwrap().is_none());
        // Already held: nothing to do.
        let again = fill_minutes(&store, None, &Fake, "AUSDT", &hours, 10 * BLOCK_MS).unwrap();
        assert_eq!(again, MinuteFill::default());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn skips_hours_not_closed_yet() {
        let d = tmp("open");
        let store = MinuteStore::new(&d);
        let now = 5 * HOUR_MS + 30 * MINUTE_MS;
        let hours = BTreeSet::from([4 * HOUR_MS, 5 * HOUR_MS]);
        let r = fill_minutes(&store, None, &Fake, "AUSDT", &hours, now).unwrap();
        assert_eq!(r.downloaded, 60);
        assert!(store.minutes("AUSDT", 5 * HOUR_MS).unwrap().is_none());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn merges_consecutive_hours() {
        let h = BTreeSet::from([0, HOUR_MS, 3 * HOUR_MS]);
        assert_eq!(runs(&h), vec![(0, 2 * HOUR_MS), (3 * HOUR_MS, 4 * HOUR_MS)]);
    }
}
