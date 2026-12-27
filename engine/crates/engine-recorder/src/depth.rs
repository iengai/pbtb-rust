//! Order book depth: a small per-symbol summary for the whole market, and
//! which symbols are moving hard enough to have their book kept whole.

use std::collections::{HashMap, HashSet, VecDeque};

use anyhow::Context;
use serde::Deserialize;

use crate::sink::{MINUTE_MS, Ms};

/// Levels per side of every book but the `DEEP_LEVELS` ones. `summary` takes a side this long as
/// cut off, so it must be given books asked for at this size.
pub const LEVELS: usize = 200;
/// Levels per side of a hot symbol's first book of each minute, the most
/// Bybit serves: 200 levels can end a few percent from the price, short of
/// what a squeeze would run through.
pub const DEEP_LEVELS: usize = 1000;
/// Distances from the mid price the summary sums up to.
pub const BANDS: [f64; 8] = [0.001, 0.0025, 0.005, 0.01, 0.02, 0.03, 0.05, 0.10];

/// Absolute moves (fractions) and funding rate that make a symbol hot.
const MOVE_5M: f64 = 0.03;
const MOVE_1H: f64 = 0.06;
const MOVE_24H: f64 = 0.20;
const FUNDING: f64 = 0.003;
/// Ticker snapshots, one a minute, that the short move looks back over.
const LOOKBACK: usize = 5;
/// A symbol stays hot this long after it last qualified, so the book is
/// kept through the reversal too.
const HOLD: Ms = 60 * MINUTE_MS;
/// Most symbols hot at once; bounds the request rate and the stored bytes.
pub const MAX_HOT: usize = 20;

#[derive(Deserialize)]
struct Book<'a> {
    #[serde(borrow)]
    s: &'a str,
    ts: i64,
    #[serde(borrow)]
    b: Vec<[&'a str; 2]>,
    #[serde(borrow)]
    a: Vec<[&'a str; 2]>,
}

/// Quote value resting within each band of `mid`. `null` where the served
/// levels end inside the band, so a reader never takes a cut-off sum for a
/// thin book.
fn band_sums(levels: &[[&str; 2]], mid: f64) -> anyhow::Result<Vec<Option<i64>>> {
    let mut sums = [0.0; BANDS.len()];
    let mut furthest = 0.0f64;
    for [price, size] in levels {
        let (price, size): (f64, f64) = (price.parse()?, size.parse()?);
        let distance = (price / mid - 1.0).abs();
        furthest = furthest.max(distance);
        for (sum, band) in sums.iter_mut().zip(BANDS) {
            if distance <= band {
                *sum += price * size;
            }
        }
    }
    let cut = levels.len() >= LEVELS;
    Ok(sums
        .iter()
        .zip(BANDS)
        .map(|(sum, band)| (!cut || furthest >= band).then_some(sum.round() as i64))
        .collect())
}

/// `{"s","ts","bid","ask","b":[..],"a":[..]}` of a raw order book `result`,
/// or `None` when a side is empty.
pub fn summary(raw: &str) -> anyhow::Result<Option<String>> {
    let book: Book = serde_json::from_str(raw).context("orderbook")?;
    let (Some([bid, _]), Some([ask, _])) = (book.b.first(), book.a.first()) else {
        return Ok(None);
    };
    let (bid, ask): (f64, f64) = (bid.parse()?, ask.parse()?);
    let mid = (bid + ask) / 2.0;
    let line = serde_json::json!({
        "s": book.s,
        "ts": book.ts,
        "bid": bid,
        "ask": ask,
        "b": band_sums(&book.b, mid)?,
        "a": band_sums(&book.a, mid)?,
    });
    Ok(Some(line.to_string()))
}

/// Levels to ask for in the hot round that starts at `now`, rounds being
/// `every` apart. A deep book holds the shallow one, so it takes its place
/// and adds no request.
pub fn hot_levels(now: Ms, every: Ms) -> usize {
    if now.rem_euclid(MINUTE_MS) < every {
        DEEP_LEVELS
    } else {
        LEVELS
    }
}

#[derive(Deserialize)]
struct Tickers<'a> {
    #[serde(borrow)]
    list: Vec<Ticker<'a>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ticker<'a> {
    symbol: &'a str,
    last_price: &'a str,
    prev_price1h: &'a str,
    price24h_pcnt: &'a str,
    funding_rate: &'a str,
}

/// Picks the hot symbols from the minute ticker snapshots.
#[derive(Default)]
pub struct Hot {
    prices: HashMap<String, VecDeque<f64>>,
    /// Symbol to when it last qualified and how far past its limit it was.
    held: HashMap<String, (Ms, f64)>,
}

impl Hot {
    /// Takes one raw tickers `result` and returns the hot symbols among
    /// `perps`: those qualifying now, strongest first, then those still
    /// held, latest first, cut to `MAX_HOT`.
    pub fn update(&mut self, now: Ms, raw: &str, perps: &[String]) -> anyhow::Result<Vec<String>> {
        let tickers: Tickers = serde_json::from_str(raw).context("tickers")?;
        let perps: HashSet<&str> = perps.iter().map(String::as_str).collect();
        // Fields Bybit leaves empty parse to 0, which never qualifies.
        let num = |s: &str| s.parse::<f64>().unwrap_or(0.0);
        for t in tickers.list.iter().filter(|t| perps.contains(t.symbol)) {
            let last = num(t.last_price);
            if last <= 0.0 {
                continue;
            }
            let change = |from: f64| if from > 0.0 { last / from - 1.0 } else { 0.0 };
            let past = self.prices.entry(t.symbol.to_owned()).or_default();
            let score = [
                past.front().map_or(0.0, |&p| change(p)) / MOVE_5M,
                change(num(t.prev_price1h)) / MOVE_1H,
                num(t.price24h_pcnt) / MOVE_24H,
                num(t.funding_rate) / FUNDING,
            ]
            .into_iter()
            .map(f64::abs)
            .fold(0.0, f64::max);
            past.push_back(last);
            if past.len() > LOOKBACK {
                past.pop_front();
            }
            if score >= 1.0 {
                self.held.insert(t.symbol.to_owned(), (now, score));
            }
        }
        self.prices.retain(|s, _| perps.contains(s.as_str()));
        self.held
            .retain(|s, (at, _)| now - *at <= HOLD && perps.contains(s.as_str()));
        let mut hot: Vec<(&String, &(Ms, f64))> = self.held.iter().collect();
        hot.sort_by(|(sa, (ta, xa)), (sb, (tb, xb))| {
            tb.cmp(ta).then(xb.total_cmp(xa)).then(sa.cmp(sb))
        });
        Ok(hot
            .into_iter()
            .take(MAX_HOT)
            .map(|(s, _)| s.clone())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_book_sums_every_band() {
        let raw = r#"{"s":"XUSDT","b":[["99.95","10"],["99.2","1"]],"a":[["100.05","2"],["104","1"]],"ts":7,"u":1}"#;
        let v: serde_json::Value = serde_json::from_str(&summary(raw).unwrap().unwrap()).unwrap();
        assert_eq!(v["s"], "XUSDT");
        assert_eq!(v["ts"], 7);
        assert_eq!(v["bid"], 99.95);
        // 999.5 within 0.1 %, plus 99.2 from the 1 % band on.
        assert_eq!(
            v["b"],
            serde_json::json!([1000, 1000, 1000, 1099, 1099, 1099, 1099, 1099])
        );
        assert_eq!(
            v["a"],
            serde_json::json!([200, 200, 200, 200, 200, 200, 304, 304])
        );
    }

    #[test]
    fn bands_past_a_cut_off_book_are_null() {
        let bids: Vec<[String; 2]> = (0..LEVELS)
            .map(|i| [format!("{}", 100.0 - 0.01 * i as f64), "1".into()])
            .collect();
        let raw = serde_json::json!({"s":"X","b":bids,"a":[["100","1"]],"ts":1}).to_string();
        let v: serde_json::Value = serde_json::from_str(&summary(&raw).unwrap().unwrap()).unwrap();
        // 200 levels of 0.01 reach 1.99 % from the mid.
        assert!(v["b"][3].is_i64());
        assert!(v["b"][4].is_null());
        assert!(v["a"][7].is_i64(), "a short side is complete");
    }

    #[test]
    fn an_empty_side_has_no_summary() {
        let raw = r#"{"s":"X","b":[],"a":[["1","1"]],"ts":1}"#;
        assert!(summary(raw).unwrap().is_none());
    }

    #[test]
    fn the_first_hot_round_of_a_minute_is_deep() {
        let deep = (0..12)
            .filter(|i| hot_levels(i * 10_000 + 3, 10_000) == DEEP_LEVELS)
            .collect::<Vec<_>>();
        assert_eq!(deep, [0, 6]);
    }

    fn tickers(rows: &[(&str, f64, f64, f64, &str)]) -> String {
        let list: Vec<_> = rows
            .iter()
            .map(|(s, last, h1, d1, funding)| {
                serde_json::json!({"symbol":s,"lastPrice":last.to_string(),
                    "prevPrice1h":h1.to_string(),"price24hPcnt":d1.to_string(),
                    "fundingRate":funding})
            })
            .collect();
        serde_json::json!({ "list": list }).to_string()
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn each_trigger_makes_a_symbol_hot() {
        let perps = names(&["CALM", "HOUR", "DAY", "FUND", "NOFUND"]);
        let raw = tickers(&[
            ("CALM", 100.0, 101.0, 0.05, "0.0001"),
            ("HOUR", 93.0, 100.0, 0.0, "0.0001"),
            ("DAY", 100.0, 100.0, -0.3, "0.0001"),
            ("FUND", 100.0, 100.0, 0.0, "-0.006"),
            ("NOFUND", 100.0, 100.0, 0.0, ""),
            ("DATED-26MAR27", 100.0, 50.0, 0.9, ""),
        ]);
        let hot = Hot::default().update(0, &raw, &perps).unwrap();
        assert_eq!(hot, ["FUND", "DAY", "HOUR"], "strongest first");
    }

    #[test]
    fn a_five_minute_move_qualifies_and_is_held_for_an_hour() {
        let perps = names(&["A"]);
        let mut hot = Hot::default();
        let at = |p: f64| tickers(&[("A", p, p, 0.0, "0")]);
        for m in 0..5 {
            assert!(
                hot.update(m * MINUTE_MS, &at(100.0), &perps)
                    .unwrap()
                    .is_empty()
            );
        }
        let t = 5 * MINUTE_MS;
        assert_eq!(hot.update(t, &at(104.0), &perps).unwrap(), ["A"]);
        // The old price leaves the look-back after five more minutes.
        let mut last = t;
        for m in 1..=4 {
            last = t + m * MINUTE_MS;
            hot.update(last, &at(104.0), &perps).unwrap();
        }
        assert_eq!(hot.update(last + HOLD, &at(104.0), &perps).unwrap(), ["A"]);
        assert!(
            hot.update(last + HOLD + MINUTE_MS, &at(104.0), &perps)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn hot_symbols_are_capped() {
        let perps: Vec<String> = (0..30).map(|i| format!("S{i:02}")).collect();
        let rows: Vec<_> = perps
            .iter()
            .enumerate()
            .map(|(i, s)| (s.as_str(), 1.0, 1.0, 0.3 + i as f64 / 100.0, "0"))
            .collect();
        let hot = Hot::default().update(0, &tickers(&rows), &perps).unwrap();
        assert_eq!(hot.len(), MAX_HOT);
        assert_eq!(hot[0], "S29");
    }
}
