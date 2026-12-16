//! Fills the engine's own stores only where no source has the candles.

use std::thread::sleep;
use std::time::Duration;

use anyhow::{Result, bail};
use engine_core::domain::market::{HOUR_MS, MINUTE_MS, Ms};
use engine_core::ports::HourlySource;
use serde_json::Value;

use crate::source::{NpyDir, STORE_COLS, missing_hours};

/// Candles of `interval_min` minutes as rows `[ts, o, h, l, c, volume,
/// turnover]` with `start <= ts < end`, oldest first.
pub trait Fetcher {
    fn klines(
        &self,
        symbol: &str,
        interval_min: i64,
        start: Ms,
        end: Ms,
    ) -> Result<Vec<[f64; STORE_COLS]>>;
}

/// Bybit v5 public klines (linear), 1000 per request.
pub struct BybitKlines {
    pub base_url: String,
    pub pause: Duration,
    pub retries: u32,
    agent: ureq::Agent,
}

impl Default for BybitKlines {
    fn default() -> Self {
        Self {
            base_url: "https://api.bybit.com".into(),
            pause: Duration::from_millis(100),
            retries: 5,
            agent: ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(20)))
                .build()
                .into(),
        }
    }
}

impl BybitKlines {
    fn page(&self, symbol: &str, interval_min: i64, lo: Ms, hi: Ms) -> Result<Value> {
        let url = format!(
            "{}/v5/market/kline?category=linear&symbol={symbol}&interval={interval_min}&start={lo}&end={hi}&limit=1000",
            self.base_url
        );
        get_v5(self, &url)
    }
}

/// One Bybit v5 public GET with `client`'s retries and back-off; a reply
/// counts only with `retCode` 0.
pub(crate) fn get_v5(client: &BybitKlines, url: &str) -> Result<Value> {
    let mut last = None;
    for attempt in 0..client.retries {
        let got = client
            .agent
            .get(url)
            .call()
            .map_err(anyhow::Error::from)
            .and_then(|mut r| {
                r.body_mut()
                    .read_json::<Value>()
                    .map_err(anyhow::Error::from)
            });
        match got {
            Ok(v) if v.get("retCode").and_then(Value::as_i64) == Some(0) => return Ok(v),
            Ok(v) => last = Some(anyhow::anyhow!("retCode {}: {}", v["retCode"], v["retMsg"])),
            Err(e) => last = Some(e),
        }
        if attempt + 1 < client.retries {
            sleep(client.pause * 4 * 2u32.pow(attempt));
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no attempt")))
}

impl Fetcher for BybitKlines {
    fn klines(
        &self,
        symbol: &str,
        interval_min: i64,
        start: Ms,
        end: Ms,
    ) -> Result<Vec<[f64; STORE_COLS]>> {
        let step = interval_min * MINUTE_MS;
        let mut rows = Vec::new();
        let mut lo = start;
        while lo < end {
            let hi = (lo + 1000 * step).min(end) - 1;
            let v = self.page(symbol, interval_min, lo, hi)?;
            let Some(list) = v["result"]["list"].as_array() else {
                bail!("{symbol}: no result.list");
            };
            for k in list {
                let f: Vec<f64> = k
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(STORE_COLS)
                    .map(|x| x.as_str().and_then(|t| t.parse().ok()))
                    .collect::<Option<_>>()
                    .ok_or_else(|| anyhow::anyhow!("{symbol}: malformed kline {k}"))?;
                let Ok(r) = <[f64; STORE_COLS]>::try_from(f) else {
                    bail!("{symbol}: short kline {k}");
                };
                if (start..end).contains(&(r[0] as Ms)) {
                    rows.push(r);
                }
            }
            lo = hi + 1;
            sleep(self.pause);
        }
        rows.sort_by(|a, b| a[0].total_cmp(&b[0]));
        Ok(rows)
    }
}

/// Fetches the hours of `[max(start, listed), end)` that `have` lacks into
/// `store`; returns the number of rows added. The hour still open at `now`
/// and later ones are never fetched, so a partial candle is never stored.
/// Hours the exchange has no candle for stay missing and are asked for again
/// on the next call.
pub fn fill_missing(
    store: &NpyDir,
    have: &dyn HourlySource,
    fetch: &dyn Fetcher,
    symbol: &str,
    (start, end): (Ms, Ms),
    listed: Ms,
    now: Ms,
) -> Result<usize> {
    let end = end.min(now.div_euclid(HOUR_MS) * HOUR_MS);
    let have_ts: Vec<Ms> = have.bars(symbol)?.iter().map(|c| c.ts).collect();
    let mut new = Vec::new();
    for (lo, hi) in missing_hours(&have_ts, start.max(listed), end) {
        new.extend(fetch.klines(symbol, 60, lo, hi)?);
    }
    if new.is_empty() {
        return Ok(0);
    }
    store.merge(symbol, &new)
}
