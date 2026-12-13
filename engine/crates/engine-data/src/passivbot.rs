//! Read-only view of a passivbot checkout's 1m candles.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use engine_core::domain::market::Ms;
use engine_core::ports::{Minute, MinuteSource, PortError};

use crate::npy;
use crate::source::{port, sort_unique_by_ts};

/// passivbot's v8 coin directory for a Bybit USDT symbol: the quote is dropped
/// and a `1000`/`10000`/... multiplier removed wherever it sits
/// (`1000PEPEUSDT` -> `PEPE`), as passivbot's `symbol_to_coin` does.
pub fn passivbot_coin(symbol: &str) -> String {
    let coin = symbol.strip_suffix("USDT").unwrap_or(symbol);
    match coin.find("1000") {
        Some(i) => {
            let j = i + 1 + coin[i + 1..].bytes().take_while(|&b| b == b'0').count();
            format!("{}{}", &coin[..i], &coin[j..])
        }
        None => coin.to_string(),
    }
}

/// Directories are looked up from `symbols` (the exchange's instrument
/// list), never listed blindly, so a passivbot directory name can't become a
/// symbol the exchange doesn't have.
///
/// Layouts, in priority order where they overlap:
/// - v9: `caches/ohlcv/<exchange>/1m/<BASE>_USDT_USDT/YYYY-MM-DD.npy`, a
///   structured array `(ts, o, h, l, c, bv)`; `BASE` keeps the multiplier.
/// - v8: `historical_data/ohlcvs_<exchange>/<COIN>/*.npy`, plain
///   `[ts, o, h, l, c, volume]` rows; `COIN` per [`passivbot_coin`]. A coin
///   two known symbols map to (`PEPEUSDT` and `1000PEPEUSDT`) is ambiguous and
///   not read.
/// - older v8: `historical_data/ohlcvs_<exchange>/<SYMBOL>/*.npy`.
pub struct PassivbotCache {
    dirs: BTreeMap<String, Vec<PathBuf>>,
}

impl PassivbotCache {
    pub fn new(root: &Path, exchange: &str, symbols: impl IntoIterator<Item = String>) -> Self {
        let v9 = root.join("caches").join("ohlcv").join(exchange).join("1m");
        let v8 = root
            .join("historical_data")
            .join(format!("ohlcvs_{exchange}"));
        let usdt: std::collections::BTreeSet<String> = symbols
            .into_iter()
            .filter(|s| s.ends_with("USDT"))
            .collect();
        let mut per_coin: BTreeMap<String, usize> = BTreeMap::new();
        for s in &usdt {
            *per_coin.entry(passivbot_coin(s)).or_default() += 1;
        }
        let mut dirs = BTreeMap::new();
        for s in usdt {
            let base = &s[..s.len() - 4];
            let coin = passivbot_coin(&s);
            let mut d = vec![v9.join(format!("{base}_USDT_USDT"))];
            if per_coin[&coin] == 1 {
                d.push(v8.join(&coin));
            }
            d.push(v8.join(&s));
            d.retain(|p| p.is_dir());
            if !d.is_empty() {
                dirs.insert(s, d);
            }
        }
        Self { dirs }
    }

    fn shard_files(dir: &Path) -> Result<Vec<PathBuf>> {
        let mut f: Vec<PathBuf> = fs::read_dir(dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "npy"))
            .collect();
        f.sort();
        Ok(f)
    }

    fn load(path: &Path) -> Result<Vec<Minute>> {
        let t = npy::read(path)?;
        anyhow::ensure!(t.cols >= 6, "{}: {} columns", path.display(), t.cols);
        Ok(t.rows()
            .map(|r| Minute {
                ts: r[0] as Ms,
                open: r[1],
                high: r[2],
                low: r[3],
                close: r[4],
                volume: r[5],
            })
            .collect())
    }
}

impl MinuteSource for PassivbotCache {
    fn symbols(&self) -> Vec<String> {
        self.dirs.keys().cloned().collect()
    }

    fn minutes(&self, symbol: &str) -> Result<Vec<Minute>, PortError> {
        let mut all = Vec::new();
        for d in self.dirs.get(symbol).into_iter().flatten() {
            for f in Self::shard_files(d).map_err(port)? {
                all.extend(Self::load(&f).map_err(port)?);
            }
        }
        sort_unique_by_ts(&mut all, |m| m.ts);
        Ok(all)
    }

    /// Earliest minute, from each layout's first non-empty shard only.
    fn first_ts(&self, symbol: &str) -> Result<Option<Ms>, PortError> {
        let mut first: Option<Ms> = None;
        for d in self.dirs.get(symbol).into_iter().flatten() {
            for f in Self::shard_files(d).map_err(port)? {
                if let Some(t) = Self::load(&f).map_err(port)?.iter().map(|m| m.ts).min() {
                    first = Some(first.map_or(t, |x| x.min(t)));
                    break;
                }
            }
        }
        Ok(first)
    }
}
