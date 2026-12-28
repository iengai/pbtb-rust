//! Bybit v5 public market data for USDT linear perpetuals: instruments,
//! klines and last prices. No key, no account.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

use engine_core::domain::market::{Candle, Instrument, Ms};
use engine_core::domain::spike::Ticker;
use engine_core::ports::PortError;
use serde::Deserialize;
use serde_json::Value;

pub const BASE_URL: &str = "https://api.bybit.com";
/// The most klines one request returns.
const KLINE_LIMIT: usize = 1000;
/// The gap between two requests: 10 a second, a twelfth of Bybit's 600 per
/// 5 s per IP. The IP is the NAT every live bot trades through, and the live
/// bots fetch at the top of the hour too: 20 a second met the limit then.
/// The cost is time: the hourly round over ~840 symbols takes about 85 s,
/// so each hour's plan rests from about two minutes past.
pub const REQUEST_GAP: Duration = Duration::from_millis(100);
/// How long every request waits after Bybit answers one with its rate limit.
const RATE_LIMIT_PAUSE: Duration = Duration::from_secs(2);

pub struct BybitPublic {
    http: reqwest::Client,
    base: String,
    pace: Pace,
}

/// Spaces requests at least `gap` apart across every concurrent caller.
struct Pace {
    gap: Duration,
    next: Mutex<Instant>,
}

impl Pace {
    fn new(gap: Duration) -> Self {
        Self {
            gap,
            next: Mutex::new(Instant::now()),
        }
    }

    /// Waits for this request's slot.
    async fn wait(&self) {
        let slot = {
            let mut next = self.next.lock().unwrap_or_else(|p| p.into_inner());
            let slot = (*next).max(Instant::now());
            *next = slot + self.gap;
            slot
        };
        tokio::time::sleep_until(slot).await;
    }

    /// Holds every later slot back by `pause` from now.
    fn back_off(&self, pause: Duration) {
        let mut next = self.next.lock().unwrap_or_else(|p| p.into_inner());
        *next = (*next).max(Instant::now() + pause);
    }
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(rename = "retCode")]
    ret_code: i64,
    #[serde(rename = "retMsg", default)]
    ret_msg: String,
    #[serde(default)]
    result: Value,
}

/// Kline interval as Bybit spells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interval {
    Minute,
    Hour,
}

impl Interval {
    fn code(self) -> &'static str {
        match self {
            Interval::Minute => "1",
            Interval::Hour => "60",
        }
    }

    pub fn ms(self) -> Ms {
        match self {
            Interval::Minute => engine_core::domain::market::MINUTE_MS,
            Interval::Hour => engine_core::domain::market::HOUR_MS,
        }
    }
}

impl BybitPublic {
    pub fn new(base: &str) -> Result<Self, PortError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| PortError::Permanent(format!("http client: {e}")))?;
        Ok(Self {
            http,
            base: base.trim_end_matches('/').to_string(),
            pace: Pace::new(REQUEST_GAP),
        })
    }

    async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value, PortError> {
        self.pace.wait().await;
        let resp = self
            .http
            .get(format!("{}{path}", self.base))
            .query(query)
            .send()
            .await
            .map_err(|e| PortError::Transient(format!("{path}: {e}")))?;
        let status = resp.status();
        if status.as_u16() == 429 || status.as_u16() == 403 {
            self.pace.back_off(RATE_LIMIT_PAUSE);
            return Err(PortError::Transient(format!("{path}: http {status}")));
        }
        if status.is_server_error() {
            return Err(PortError::Transient(format!("{path}: http {status}")));
        }
        if !status.is_success() {
            return Err(PortError::Permanent(format!("{path}: http {status}")));
        }
        let env: Envelope = resp
            .json()
            .await
            .map_err(|e| PortError::Transient(format!("{path}: body: {e}")))?;
        match env.ret_code {
            0 => Ok(env.result),
            10006 => {
                self.pace.back_off(RATE_LIMIT_PAUSE);
                Err(PortError::Transient(format!("{path}: {}", env.ret_msg)))
            }
            // Service busy.
            10016 => Err(PortError::Transient(format!("{path}: {}", env.ret_msg))),
            code => Err(PortError::Permanent(format!(
                "{path}: {code} {}",
                env.ret_msg
            ))),
        }
    }

    /// Every trading USDT-settled linear perpetual.
    pub async fn instruments(&self) -> Result<Vec<Instrument>, PortError> {
        Ok(self.listing().await?.instruments)
    }

    /// Every trading USDT-settled linear perpetual, and the delisting time
    /// of those the exchange has scheduled to close.
    pub async fn listing(&self) -> Result<Listing, PortError> {
        let mut out = Listing::default();
        let mut cursor = String::new();
        loop {
            let mut q = vec![
                ("category", "linear".to_string()),
                ("status", "Trading".to_string()),
                ("limit", "1000".to_string()),
            ];
            if !cursor.is_empty() {
                q.push(("cursor", cursor.clone()));
            }
            let result = self.get("/v5/market/instruments-info", &q).await?;
            out.instruments.extend(parse_instruments(&result));
            out.delisting.extend(parse_delisting(&result));
            cursor = result["nextPageCursor"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if cursor.is_empty() {
                return Ok(out);
            }
        }
    }

    /// Completed bars with `from <= ts < to`, oldest first. A bar is complete
    /// when it opened at least one interval before `to`; `to` is never later
    /// than the caller's clock, so the still-forming bar is left out.
    pub async fn klines(
        &self,
        symbol: &str,
        interval: Interval,
        from: Ms,
        to: Ms,
    ) -> Result<Vec<Candle>, PortError> {
        let step = interval.ms();
        let last_open = to - step;
        let mut out: Vec<Candle> = Vec::new();
        let mut start = from;
        while start <= last_open {
            let end = (start + step * (KLINE_LIMIT as Ms - 1)).min(last_open);
            let q = [
                ("category", "linear".to_string()),
                ("symbol", symbol.to_string()),
                ("interval", interval.code().to_string()),
                ("start", start.to_string()),
                ("end", end.to_string()),
                ("limit", KLINE_LIMIT.to_string()),
            ];
            let result = self.get("/v5/market/kline", &q).await?;
            let mut page = parse_klines(&result);
            page.retain(|c| c.ts >= start && c.ts <= end);
            out.extend(page);
            start = end + step;
        }
        out.sort_by_key(|c| c.ts);
        out.dedup_by_key(|c| c.ts);
        Ok(out)
    }

    /// Funding settlements `(ts, rate)` with `from < ts <= to`, oldest
    /// first (the endpoint returns up to 200, newest first).
    pub async fn funding(
        &self,
        symbol: &str,
        from: Ms,
        to: Ms,
    ) -> Result<Vec<(Ms, f64)>, PortError> {
        let mut out = Vec::new();
        let mut end = to;
        while end > from {
            let q = [
                ("category", "linear".to_string()),
                ("symbol", symbol.to_string()),
                ("startTime", (from + 1).to_string()),
                ("endTime", end.to_string()),
                ("limit", "200".to_string()),
            ];
            let page = parse_funding(&self.get("/v5/market/funding/history", &q).await?);
            let Some(oldest) = page.iter().map(|r| r.0).min() else {
                break;
            };
            out.extend(page.into_iter().filter(|r| r.0 > from && r.0 <= to));
            end = oldest - 1;
        }
        out.sort_by_key(|r| r.0);
        out.dedup_by_key(|r| r.0);
        Ok(out)
    }

    /// The 5-minute open-interest history `(ts, open interest)` with
    /// `from <= ts <= to`, oldest first; one page of up to 200 rows.
    pub async fn open_interest(
        &self,
        symbol: &str,
        from: Ms,
        to: Ms,
    ) -> Result<Vec<(Ms, f64)>, PortError> {
        let q = [
            ("category", "linear".to_string()),
            ("symbol", symbol.to_string()),
            ("intervalTime", "5min".to_string()),
            ("startTime", from.to_string()),
            ("endTime", to.to_string()),
            ("limit", "200".to_string()),
        ];
        let mut rows = parse_open_interest(&self.get("/v5/market/open-interest", &q).await?);
        rows.retain(|r| r.0 >= from && r.0 <= to);
        rows.sort_by_key(|r| r.0);
        rows.dedup_by_key(|r| r.0);
        Ok(rows)
    }

    /// Last traded price of every linear contract.
    pub async fn prices(&self) -> Result<BTreeMap<String, f64>, PortError> {
        let result = self
            .get("/v5/market/tickers", &[("category", "linear".to_string())])
            .await?;
        Ok(parse_tickers(&result))
    }

    /// Last traded price, 24h change, best quotes, index price and open
    /// interest of every linear contract.
    pub async fn tickers(&self) -> Result<BTreeMap<String, Ticker>, PortError> {
        let result = self
            .get("/v5/market/tickers", &[("category", "linear".to_string())])
            .await?;
        Ok(parse_full_tickers(&result))
    }
}

fn num(v: &Value) -> Option<f64> {
    v.as_str()?.parse::<f64>().ok().filter(|x| x.is_finite())
}

/// What one read of the instrument list gives.
#[derive(Debug, Default)]
pub struct Listing {
    pub instruments: Vec<Instrument>,
    /// Symbol -> scheduled delisting time, for the perpetuals whose
    /// `deliveryTime` is set.
    pub delisting: BTreeMap<String, Ms>,
}

fn is_usdt_perpetual(i: &Value) -> bool {
    i["contractType"] == "LinearPerpetual" && i["settleCoin"] == "USDT" && i["status"] == "Trading"
}

/// A perpetual's `deliveryTime` is 0 until the exchange schedules its
/// delisting, then the delisting time.
fn parse_delisting(result: &Value) -> BTreeMap<String, Ms> {
    result["list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| is_usdt_perpetual(i))
        .filter_map(|i| {
            let at: Ms = i["deliveryTime"].as_str()?.parse().ok()?;
            (at > 0).then(|| Some((i["symbol"].as_str()?.to_string(), at)))?
        })
        .collect()
}

fn parse_instruments(result: &Value) -> Vec<Instrument> {
    result["list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| is_usdt_perpetual(i))
        .filter_map(|i| {
            Some(Instrument {
                symbol: i["symbol"].as_str()?.to_string(),
                listed_ms: i["launchTime"].as_str()?.parse().ok()?,
                min_qty: num(&i["lotSizeFilter"]["minOrderQty"]).unwrap_or(0.0),
                qty_step: num(&i["lotSizeFilter"]["qtyStep"]).unwrap_or(0.0),
                margin_tiers: Vec::new(),
            })
        })
        .collect()
}

fn parse_funding(result: &Value) -> Vec<(Ms, f64)> {
    result["list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let ts = r["fundingRateTimestamp"].as_str()?.parse().ok()?;
            Some((ts, num(&r["fundingRate"])?))
        })
        .collect()
}

fn parse_open_interest(result: &Value) -> Vec<(Ms, f64)> {
    result["list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let ts = r["timestamp"].as_str()?.parse().ok()?;
            Some((ts, num(&r["openInterest"])?))
        })
        .collect()
}

/// Bybit returns `[start, open, high, low, close, volume, turnover]` as
/// strings, newest first.
fn parse_klines(result: &Value) -> Vec<Candle> {
    let mut bars: Vec<Candle> = result["list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let r = row.as_array()?;
            Some(Candle {
                ts: r.first()?.as_str()?.parse().ok()?,
                open: num(r.get(1)?)?,
                high: num(r.get(2)?)?,
                low: num(r.get(3)?)?,
                close: num(r.get(4)?)?,
                turnover: num(r.get(6)?)?,
            })
        })
        .collect();
    bars.sort_by_key(|c| c.ts);
    bars
}

fn parse_tickers(result: &Value) -> BTreeMap<String, f64> {
    result["list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| Some((t["symbol"].as_str()?.to_string(), num(&t["lastPrice"])?)))
        .filter(|(_, p)| *p > 0.0)
        .collect()
}

fn parse_full_tickers(result: &Value) -> BTreeMap<String, Ticker> {
    result["list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let ticker = Ticker {
                price: num(&t["lastPrice"]).filter(|p| *p > 0.0)?,
                change_24h: num(&t["price24hPcnt"])?,
                bid: num(&t["bid1Price"]).filter(|p| *p > 0.0),
                ask: num(&t["ask1Price"]).filter(|p| *p > 0.0),
                index: num(&t["indexPrice"]).filter(|p| *p > 0.0),
                open_interest: num(&t["openInterest"]).filter(|p| *p > 0.0),
            };
            Some((t["symbol"].as_str()?.to_string(), ticker))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test(start_paused = true)]
    async fn requests_are_spaced_by_the_gap_across_callers() {
        let pace = Pace::new(Duration::from_millis(50));
        let start = Instant::now();
        futures::future::join_all((0..5).map(|_| pace.wait())).await;
        assert_eq!(start.elapsed(), Duration::from_millis(200));
    }

    #[tokio::test(start_paused = true)]
    async fn a_rate_limit_holds_every_later_request_back() {
        let pace = Pace::new(Duration::from_millis(50));
        let start = Instant::now();
        pace.wait().await;
        pace.back_off(Duration::from_secs(2));
        pace.wait().await;
        assert_eq!(start.elapsed(), Duration::from_secs(2));
    }

    #[test]
    fn a_set_delivery_time_marks_a_perpetual_as_delisting() {
        let r = json!({"list": [
            {"symbol": "AUSDT", "contractType": "LinearPerpetual", "settleCoin": "USDT",
             "status": "Trading", "launchTime": "1", "deliveryTime": "1798106400000"},
            {"symbol": "BUSDT", "contractType": "LinearPerpetual", "settleCoin": "USDT",
             "status": "Trading", "launchTime": "1", "deliveryTime": "0"},
            {"symbol": "CUSDT", "contractType": "LinearPerpetual", "settleCoin": "USDT",
             "status": "Trading", "launchTime": "1"},
            {"symbol": "DUSDT-26DEC26", "contractType": "LinearFutures", "settleCoin": "USDT",
             "status": "Trading", "launchTime": "1", "deliveryTime": "1798272000000"}
        ]});
        assert_eq!(
            parse_delisting(&r),
            BTreeMap::from([("AUSDT".to_string(), 1_798_106_400_000)])
        );
        assert_eq!(
            parse_instruments(&r).len(),
            3,
            "a delisting perpetual still trades"
        );
    }

    #[test]
    fn an_instrument_carries_its_min_order_qty() {
        let r = json!({"list": [
            {"symbol": "BTCUSDT", "contractType": "LinearPerpetual", "settleCoin": "USDT",
             "status": "Trading", "launchTime": "1", "lotSizeFilter": {"minOrderQty": "0.001"}},
            {"symbol": "ETHUSDT", "contractType": "LinearPerpetual", "settleCoin": "USDT",
             "status": "Trading", "launchTime": "1"}
        ]});
        let got = parse_instruments(&r);
        assert_eq!(got[0].min_qty, 0.001);
        assert_eq!(got[1].min_qty, 0.0, "no filter reads as no minimum");
    }

    #[test]
    fn instruments_keep_usdt_perpetuals_only() {
        let r = json!({"list": [
            {"symbol": "BTCUSDT", "contractType": "LinearPerpetual", "settleCoin": "USDT",
             "status": "Trading", "launchTime": "1585526400000"},
            {"symbol": "BTCPERP", "contractType": "LinearPerpetual", "settleCoin": "USDC",
             "status": "Trading", "launchTime": "1"},
            {"symbol": "BTC-26DEC25", "contractType": "LinearFutures", "settleCoin": "USDT",
             "status": "Trading", "launchTime": "1"}
        ]});
        let got = parse_instruments(&r);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].symbol, "BTCUSDT");
        assert_eq!(got[0].listed_ms, 1_585_526_400_000);
    }

    #[test]
    fn klines_are_sorted_oldest_first() {
        let r = json!({"list": [
            ["7200000", "2", "3", "1", "2.5", "10", "25"],
            ["3600000", "1", "2", "0.5", "2", "10", "20"],
            ["bad"]
        ]});
        let got = parse_klines(&r);
        assert_eq!(
            got.iter().map(|c| c.ts).collect::<Vec<_>>(),
            [3_600_000, 7_200_000]
        );
        assert_eq!(got[1].turnover, 25.0);
        assert_eq!(got[1].close, 2.5);
    }

    #[test]
    fn open_interest_rows_parse_and_skip_malformed() {
        let v = serde_json::json!({"list": [
            {"openInterest": "1234.5", "timestamp": "1700000100000"},
            {"openInterest": "x", "timestamp": "1700000400000"},
            {"timestamp": "1700000700000"}
        ]});
        assert_eq!(parse_open_interest(&v), vec![(1_700_000_100_000, 1234.5)]);
    }

    #[test]
    fn funding_rows_parse_and_skip_malformed() {
        let v = serde_json::json!({"list": [
            {"fundingRate": "0.0001", "fundingRateTimestamp": "1700000000000"},
            {"fundingRate": "x", "fundingRateTimestamp": "1699971200000"}
        ]});
        assert_eq!(parse_funding(&v), vec![(1_700_000_000_000, 0.0001)]);
    }

    #[test]
    fn tickers_drop_unpriced() {
        let r = json!({"list": [
            {"symbol": "A", "lastPrice": "1.5"},
            {"symbol": "B", "lastPrice": ""},
            {"symbol": "C", "lastPrice": "0"}
        ]});
        let got = parse_tickers(&r);
        assert_eq!(got.len(), 1);
        assert_eq!(got["A"], 1.5);
    }

    #[test]
    fn full_tickers_carry_the_24h_change_and_drop_the_incomplete() {
        let r = json!({"list": [
            {"symbol": "A", "lastPrice": "1.5", "price24hPcnt": "-0.052", "bid1Price": "1.49", "ask1Price": "",
             "indexPrice": "1.6", "openInterest": "12345"},
            {"symbol": "B", "lastPrice": "2"},
            {"symbol": "C", "lastPrice": "0", "price24hPcnt": "0.1"}
        ]});
        let got = parse_full_tickers(&r);
        assert_eq!(got.len(), 1);
        assert_eq!(got["A"].price, 1.5);
        assert_eq!(got["A"].change_24h, -0.052);
        assert_eq!((got["A"].bid, got["A"].ask), (Some(1.49), None));
        assert_eq!(
            (got["A"].index, got["A"].open_interest),
            (Some(1.6), Some(12345.0))
        );
    }
}
