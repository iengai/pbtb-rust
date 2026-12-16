//! Historical market data for the engine: the engine's own 1h store, a
//! 1m store for intrabar matching, funding history and risk-limit tiers, a read-only view of passivbot's 1m caches, layering by priority, and a
//! downloader that fetches only what no source holds. The infrastructure
//! layer: it implements `engine_core::ports` and does the I/O; `engine-core`
//! never depends on it.

pub mod fetch;
pub mod funding;
pub mod load;
pub mod minutes;
pub mod npy;
pub mod passivbot;
pub mod source;

pub use fetch::{BybitKlines, Fetcher, fill_missing};
pub use funding::{FundingStore, fetch_risk_limits, fill_funding, load_risk_limits};
pub use load::{load_bars, now_ms, parse_time};
pub use minutes::{MinuteFill, MinuteStore, fill_minutes};
pub use passivbot::{PassivbotCache, passivbot_coin};
pub use source::{InstrumentMeta, Layered, MinuteToHourly, NpyDir, missing_hours, resample_hourly};

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use engine_core::ports::HourlySource;

/// The engine's store, with passivbot's caches layered under it when `passivbot_root` is set.
/// The store is shared with the layered view, so rows merged into it are
/// seen by the view at once.
pub fn open(
    store_dir: &Path,
    instruments: &Path,
    passivbot_root: Option<&Path>,
) -> Result<(Arc<NpyDir>, Layered)> {
    let meta = InstrumentMeta::load(instruments)?;
    let store = Arc::new(NpyDir::new(store_dir, meta.clone()));
    let mut sources: Vec<Box<dyn HourlySource>> = vec![Box::new(Arc::clone(&store))];
    if let Some(root) = passivbot_root {
        let mut known: Vec<String> = meta.symbols().map(str::to_string).collect();
        known.extend(store.stored()?);
        known.sort();
        known.dedup();
        sources.push(Box::new(MinuteToHourly::new(PassivbotCache::new(
            root, "bybit", known,
        ))));
    }
    Ok((store, Layered { sources }))
}
