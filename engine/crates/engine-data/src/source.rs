//! Historical bar stores implementing `engine_core::ports::{HourlySource,
//! MinuteSource}`. Every hourly source yields the same shape, so a new
//! store (another exchange, S3, a database, passivbot's caches) is a new
//! implementation and nothing else changes. [`Layered`] stacks sources in
//! priority order, so data that exists somewhere is read from there and only
//! the rest is downloaded.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use engine_core::domain::market::{Candle, HOUR_MS, Instrument, MINUTE_MS, Ms};
use engine_core::ports::{HourlySource, Minute, MinuteSource, PortError};
use serde_json::Value;

use crate::npy;

/// Store and file errors cross the port as permanent: retrying the same read
/// does not help.
pub(crate) fn port(e: anyhow::Error) -> PortError {
    PortError::Permanent(format!("{e:#}"))
}

/// Keeps the first row of each `ts` after a stable sort, so earlier entries
/// (higher-priority sources) win.
pub fn sort_unique_by_ts<T: Copy>(v: &mut Vec<T>, ts: impl Fn(&T) -> Ms) {
    v.sort_by_key(|r| ts(r));
    v.dedup_by_key(|r| ts(r));
}

/// Bybit's instruments-info rows (a list, or the same rows keyed by symbol).
#[derive(Clone, Debug, Default)]
pub struct InstrumentMeta {
    rows: BTreeMap<String, Value>,
}

impl InstrumentMeta {
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let v: Value =
            serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        let list: Vec<Value> = match v {
            Value::Array(a) => a,
            Value::Object(o) => o.into_iter().map(|(_, v)| v).collect(),
            _ => anyhow::bail!("{}: expected a list or an object", path.display()),
        };
        let rows = list
            .into_iter()
            .filter_map(|r| Some((r.get("symbol")?.as_str()?.to_string(), r)))
            .collect();
        Ok(Self { rows })
    }

    pub fn symbols(&self) -> impl Iterator<Item = &str> {
        self.rows.keys().map(String::as_str)
    }

    fn num(&self, symbol: &str, key: &str) -> Ms {
        self.rows
            .get(symbol)
            .and_then(|r| r.get(key))
            .map_or(0, |v| match v {
                Value::String(s) => s.parse().unwrap_or(0),
                Value::Number(n) => n.as_i64().unwrap_or(0),
                _ => 0,
            })
    }

    fn text(&self, symbol: &str, key: &str) -> Option<&str> {
        self.rows.get(symbol)?.get(key)?.as_str()
    }

    pub fn launch_ms(&self, symbol: &str) -> Ms {
        self.num(symbol, "launchTime")
    }

    /// Delisting time of a closed perpetual; 0 for a live one.
    pub fn delivery_ms(&self, symbol: &str) -> Ms {
        self.num(symbol, "deliveryTime")
    }

    /// `lotSizeFilter.minOrderQty`; 0 when unknown.
    pub fn min_qty(&self, symbol: &str) -> f64 {
        self.lot_size(symbol, "minOrderQty")
    }

    /// `lotSizeFilter.qtyStep`; 0 (no rounding) when unknown.
    pub fn qty_step(&self, symbol: &str) -> f64 {
        self.lot_size(symbol, "qtyStep")
    }

    fn lot_size(&self, symbol: &str, key: &str) -> f64 {
        self.rows
            .get(symbol)
            .and_then(|r| r.get("lotSizeFilter")?.get(key))
            .and_then(|v| match v {
                Value::String(s) => s.parse().ok(),
                Value::Number(n) => n.as_f64(),
                _ => None,
            })
            .unwrap_or(0.0)
    }

    /// USDT-margined linear perpetuals, any status.
    pub fn usdt_perps(&self) -> Vec<String> {
        self.rows
            .keys()
            .filter(|s| {
                self.text(s, "contractType") == Some("LinearPerpetual")
                    && self.text(s, "quoteCoin") == Some("USDT")
            })
            .cloned()
            .collect()
    }
}

/// `<dir>/<SYMBOL>.npy` arrays `[ts, o, h, l, c, volume, turnover]` (the
/// engine's own 1h store). A symbol missing from `meta` is listed at its first
/// bar.
pub struct NpyDir {
    pub dir: PathBuf,
    pub meta: InstrumentMeta,
    cache: Mutex<BTreeMap<String, Vec<Candle>>>,
}

pub const STORE_COLS: usize = 7;

impl NpyDir {
    pub fn new(dir: impl Into<PathBuf>, meta: InstrumentMeta) -> Self {
        Self {
            dir: dir.into(),
            meta,
            cache: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn path(&self, symbol: &str) -> PathBuf {
        self.dir.join(format!("{symbol}.npy"))
    }

    pub fn stored(&self) -> Result<Vec<String>> {
        if !self.dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for e in fs::read_dir(&self.dir)? {
            let name = e?.file_name().to_string_lossy().into_owned();
            if let Some(s) = name.strip_suffix(".npy") {
                out.push(s.to_string());
            }
        }
        out.sort();
        Ok(out)
    }

    /// Raw store rows, sorted and unique by ts.
    pub fn rows(&self, symbol: &str) -> Result<Vec<[f64; STORE_COLS]>> {
        let p = self.path(symbol);
        if !p.exists() {
            return Ok(Vec::new());
        }
        let t = npy::read(&p)?;
        anyhow::ensure!(
            t.cols >= STORE_COLS,
            "{}: {} columns, need 7",
            p.display(),
            t.cols
        );
        let mut rows: Vec<[f64; STORE_COLS]> = t
            .rows()
            .map(|r| r[..STORE_COLS].try_into().expect("7 columns"))
            .collect();
        sort_unique_by_ts(&mut rows, |r| r[0] as Ms);
        Ok(rows)
    }

    /// Merges `new` rows into the store; stored hours are kept, not
    /// overwritten. Returns how many rows were added.
    pub fn merge(&self, symbol: &str, new: &[[f64; STORE_COLS]]) -> Result<usize> {
        let old = self.rows(symbol)?;
        let n_old = old.len();
        let mut all = old;
        all.extend_from_slice(new);
        sort_unique_by_ts(&mut all, |r| r[0] as Ms);
        let added = all.len() - n_old;
        if added > 0 {
            fs::create_dir_all(&self.dir)?;
            let flat: Vec<f64> = all.iter().flatten().copied().collect();
            npy::write(&self.path(symbol), STORE_COLS, &flat)?;
            self.cache.lock().expect("cache lock").remove(symbol);
        }
        Ok(added)
    }
}

impl HourlySource for NpyDir {
    fn bars(&self, symbol: &str) -> Result<Vec<Candle>, PortError> {
        if let Some(b) = self.cache.lock().expect("cache lock").get(symbol) {
            return Ok(b.clone());
        }
        let bars: Vec<Candle> = self
            .rows(symbol)
            .map_err(port)?
            .iter()
            .map(|r| Candle {
                ts: r[0] as Ms,
                open: r[1],
                high: r[2],
                low: r[3],
                close: r[4],
                turnover: r[6],
            })
            .collect();
        self.cache
            .lock()
            .expect("cache lock")
            .insert(symbol.to_string(), bars.clone());
        Ok(bars)
    }

    fn instruments(&self) -> Result<Vec<Instrument>, PortError> {
        let mut out = Vec::new();
        for s in self.stored().map_err(port)? {
            let mut listed = self.meta.launch_ms(&s);
            if listed <= 0 {
                match self.rows(&s).map_err(port)?.first() {
                    Some(r) => listed = r[0] as Ms,
                    None => continue,
                }
            }
            out.push(Instrument {
                symbol: s,
                listed_ms: listed,
                min_qty: 0.0,
                qty_step: 0.0,
                margin_tiers: Vec::new(),
            });
        }
        Ok(out)
    }
}

/// 1m -> 1h. Turnover is approximated as `sum(volume * close)` because
/// passivbot keeps base volume only. Only hours with all 60 minutes yield a
/// bar: a partial hour (data still being written, or a hole) stays missing so
/// a better source or a download fills it. `m` must be sorted with unique ts.
pub fn resample_hourly(m: &[Minute]) -> Vec<Candle> {
    let mut out = Vec::new();
    for group in m.chunk_by(|a, b| a.ts.div_euclid(HOUR_MS) == b.ts.div_euclid(HOUR_MS)) {
        if group.len() != (HOUR_MS / MINUTE_MS) as usize {
            continue;
        }
        out.push(Candle {
            ts: group[0].ts.div_euclid(HOUR_MS) * HOUR_MS,
            open: group[0].open,
            high: group.iter().map(|x| x.high).fold(f64::MIN, f64::max),
            low: group.iter().map(|x| x.low).fold(f64::MAX, f64::min),
            close: group[group.len() - 1].close,
            turnover: group.iter().map(|x| x.volume * x.close).sum(),
        });
    }
    out
}

/// An hourly view of a minute source; caches the hourly bars, not the
/// minutes. `listed_ms` is the first minute.
pub struct MinuteToHourly<M> {
    pub source: M,
    cache: Mutex<BTreeMap<String, Vec<Candle>>>,
}

impl<M: MinuteSource> MinuteToHourly<M> {
    pub fn new(source: M) -> Self {
        Self {
            source,
            cache: Mutex::new(BTreeMap::new()),
        }
    }
}

impl<M: MinuteSource> HourlySource for MinuteToHourly<M> {
    fn bars(&self, symbol: &str) -> Result<Vec<Candle>, PortError> {
        if let Some(b) = self.cache.lock().expect("cache lock").get(symbol) {
            return Ok(b.clone());
        }
        let b = resample_hourly(&self.source.minutes(symbol)?);
        self.cache
            .lock()
            .expect("cache lock")
            .insert(symbol.to_string(), b.clone());
        Ok(b)
    }

    fn instruments(&self) -> Result<Vec<Instrument>, PortError> {
        let mut out = Vec::new();
        for s in self.source.symbols() {
            if let Some(t) = self.source.first_ts(&s)? {
                out.push(Instrument {
                    symbol: s,
                    listed_ms: t,
                    min_qty: 0.0,
                    qty_step: 0.0,
                    margin_tiers: Vec::new(),
                });
            }
        }
        Ok(out)
    }
}

/// Sources in priority order: for each hour the first source holding it
/// wins. `listed_ms` is the earliest any source reports, so a source that
/// knows the real launch time is not overridden by one whose data merely
/// starts later.
pub struct Layered {
    pub sources: Vec<Box<dyn HourlySource>>,
}

impl HourlySource for Layered {
    fn bars(&self, symbol: &str) -> Result<Vec<Candle>, PortError> {
        let mut all = Vec::new();
        for s in &self.sources {
            all.extend(s.bars(symbol)?);
        }
        sort_unique_by_ts(&mut all, |c| c.ts);
        Ok(all)
    }

    fn instruments(&self) -> Result<Vec<Instrument>, PortError> {
        let mut listed: BTreeMap<String, Ms> = BTreeMap::new();
        for src in &self.sources {
            for i in src.instruments()? {
                let e = listed.entry(i.symbol).or_insert(i.listed_ms);
                *e = (*e).min(i.listed_ms);
            }
        }
        Ok(listed
            .into_iter()
            .map(|(symbol, listed_ms)| Instrument {
                symbol,
                listed_ms,
                min_qty: 0.0,
                qty_step: 0.0,
                margin_tiers: Vec::new(),
            })
            .collect())
    }
}

/// Half-open `[lo, hi)` ranges of hour starts in `[start, end)` that `have`
/// lacks. `have` must be sorted.
pub fn missing_hours(have: &[Ms], start: Ms, end: Ms) -> Vec<(Ms, Ms)> {
    let have: BTreeSet<Ms> = have.iter().copied().collect();
    let mut out: Vec<(Ms, Ms)> = Vec::new();
    let mut h = start.div_euclid(HOUR_MS) * HOUR_MS;
    if h < start {
        h += HOUR_MS;
    }
    while h < end {
        if !have.contains(&h) {
            match out.last_mut() {
                Some(last) if last.1 == h => last.1 = h + HOUR_MS,
                _ => out.push((h, h + HOUR_MS)),
            }
        }
        h += HOUR_MS;
    }
    out
}
