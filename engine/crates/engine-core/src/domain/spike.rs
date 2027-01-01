//! `entry.spike`: a whole-market watch that opens where a symbol's price
//! jumps a set fraction above its lowest price of a short window.
//!
//! The watch sees one snapshot of every symbol's last price per check, so
//! the window's low is the lowest snapshot in it, not the lowest trade,
//! unless it is also given one-minute bars (`add_bars`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::domain::market::{DAY_MS, HOUR_MS as HOUR, Ms};
use crate::domain::strategy::{CirculatingRatio, SpikeEntry, SqueezeGuard, SqueezeIndex};

/// One symbol's last price and its change over the last 24 hours (a
/// fraction), as the exchange's ticker states them, with the best bid and
/// ask, the index price and the open interest when it states them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Ticker {
    pub price: f64,
    pub change_24h: f64,
    pub bid: Option<f64>,
    pub ask: Option<f64>,
    pub index: Option<f64>,
    pub open_interest: Option<f64>,
}

/// What the strategy knows about a coin from outside the exchange, read
/// from the bot's symbol table. A missing value fails every rule that
/// needs it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SymbolFacts {
    /// Circulating supply over total supply.
    pub circ_ratio: Option<f64>,
    /// Circulating supply over the larger of total and maximum supply.
    pub circ_fd: Option<f64>,
    /// All-time high price, in the contract's quote (a `1000…` contract's
    /// already multiplied).
    pub ath: Option<f64>,
    /// The copy-trading directions the exchange allows on the contract;
    /// `both` for long and short.
    pub copy_trading: Option<String>,
    /// Whether the asset is a crypto asset.
    pub crypto: Option<bool>,
}

const TURNOVER_STALE_MS: Ms = 3 * DAY_MS;

/// Every coin's median daily turnover over the 14 UTC days ending with day
/// `asof`, computed outside the engine; fields it does not name are ignored.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct TurnoverTable {
    pub asof: String,
    /// The end of day `asof`.
    pub asof_ms: Ms,
    pub symbols: BTreeMap<String, Turnover>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
pub struct Turnover {
    /// USDT per day; `None` for a coin with too few days.
    #[serde(default)]
    pub t14: Option<f64>,
}

impl TurnoverTable {
    /// A coin's median daily turnover, by its exact exchange name.
    pub fn t14(&self, symbol: &str) -> Option<f64> {
        self.symbols.get(symbol)?.t14
    }

    pub fn is_stale(&self, now: Ms) -> bool {
        now - self.asof_ms > TURNOVER_STALE_MS
    }
}

/// A symbol whose price jumped at `ts` to `price` over the window's `low`:
/// it opens at the first snapshot at or after `due`. `high` is the highest
/// snapshot of the symbol the watch has seen; `runup_low` is set by the
/// caller under `max_runup`.
#[derive(Clone, Debug, PartialEq)]
pub struct Trigger {
    pub symbol: String,
    pub ts: Ms,
    pub due: Ms,
    pub price: f64,
    pub low: f64,
    pub high: f64,
    pub runup_low: Option<f64>,
}

/// The snapshots of the last window, per symbol, and which symbols stand
/// above the trigger level.
#[derive(Debug, Default)]
pub struct SpikeWatch {
    window: BTreeMap<String, VecDeque<(Ms, f64)>>,
    /// Snapshots older than this are dropped.
    since: Ms,
    first: Option<Ms>,
    above: BTreeSet<String>,
    high: BTreeMap<String, f64>,
    /// Completed one-minute bars `(open, low)` per symbol, oldest first.
    bars: BTreeMap<String, VecDeque<(Ms, f64)>>,
    /// Set by `seed`: the bars stand in for a whole window of snapshots.
    seeded: bool,
    observed: bool,
}

const MINUTE: Ms = 60_000;

impl SpikeWatch {
    /// Adds completed one-minute bars `(open, low)` of a symbol; only bars newer
    /// than the newest one held are kept.
    pub fn add_bars(&mut self, symbol: &str, bars: &[(Ms, f64)]) {
        let q = self.bars.entry(symbol.to_string()).or_default();
        for &(ts, low) in bars {
            if q.back().is_none_or(|&(last, _)| ts > last) && low.is_finite() && low > 0.0 {
                q.push_back((ts, low));
            }
        }
    }

    /// The highest snapshot of a symbol the watch has seen.
    pub fn high(&self, symbol: &str) -> Option<f64> {
        self.high.get(symbol).copied()
    }

    /// The open of the newest bar the watch holds for a symbol.
    pub fn bars_through(&self, symbol: &str) -> Option<Ms> {
        self.bars
            .get(symbol)
            .and_then(|q| q.back())
            .map(|&(ts, _)| ts)
    }

    /// Lets the watch trigger from its second snapshot on once it holds the
    /// last window of bars; the first only marks which symbols already
    /// stand above the level.
    pub fn seed(&mut self) {
        self.seeded = true;
    }

    pub fn is_seeded(&self) -> bool {
        self.seeded
    }

    /// The window's low of a symbol at `now`: its snapshots and the
    /// completed bars that opened inside the window.
    pub fn low(&self, symbol: &str, now: Ms, span: Ms) -> Option<f64> {
        let since = now - span;
        let snaps = self.window.get(symbol).into_iter().flatten();
        let snaps = snaps.filter(|&&(ts, _)| ts > since).map(|&(_, p)| p);
        let bars = self.bars.get(symbol).into_iter().flatten();
        let bars = bars
            .filter(|&&(ts, _)| ts >= since && ts + MINUTE <= now)
            .map(|&(_, l)| l);
        snaps.chain(bars).reduce(f64::min)
    }

    /// Takes one snapshot answered at `now` and returns the symbols that rose
    /// to the trigger level in it, each due `delay_seconds` after `mark`, the
    /// time the snapshot was taken for: a symbol counts again only after one snapshot
    /// below the level. Nothing triggers until the watch has seen a whole
    /// window of snapshots or is seeded (`seed`), and the first snapshot
    /// never triggers.
    pub fn observe(
        &mut self,
        spec: &SpikeEntry,
        now: Ms,
        mark: Ms,
        tickers: &BTreeMap<String, Ticker>,
    ) -> Vec<Trigger> {
        let span = Ms::from(spec.window_seconds) * 1000;
        let due = mark + Ms::from(spec.delay_seconds) * 1000;
        let first = *self.first.get_or_insert(now);
        self.since = now - span;
        let full = (now - first >= span || self.seeded) && self.observed;
        self.observed = true;
        let mut out = Vec::new();
        for (symbol, t) in tickers {
            if !(t.price.is_finite() && t.price > 0.0) {
                continue;
            }
            let q = self.window.entry(symbol.clone()).or_default();
            while q.front().is_some_and(|&(ts, _)| ts <= self.since) {
                q.pop_front();
            }
            q.push_back((now, t.price));
            if let Some(b) = self.bars.get_mut(symbol) {
                while b.front().is_some_and(|&(ts, _)| ts < now - span) {
                    b.pop_front();
                }
            }
            let low = self.low(symbol, now, span).unwrap_or(t.price);
            let high = self.high.entry(symbol.clone()).or_insert(t.price);
            *high = high.max(t.price);
            let high = *high;
            let hit = t.price >= low * (1.0 + spec.rise);
            if !hit {
                self.above.remove(symbol);
            } else if self.above.insert(symbol.clone()) && full {
                out.push(Trigger {
                    symbol: symbol.clone(),
                    ts: now,
                    due,
                    price: t.price,
                    low,
                    high,
                    runup_low: None,
                });
            }
        }
        // A symbol gone from the snapshots leaves the window.
        let since = self.since;
        self.window
            .retain(|_, q| q.back().is_some_and(|&(ts, _)| ts > since));
        self.above.retain(|s| self.window.contains_key(s));
        self.bars.retain(|s, _| self.window.contains_key(s));
        out
    }

    /// Symbols tracked in the window.
    pub fn len(&self) -> usize {
        self.window.len()
    }

    pub fn is_empty(&self) -> bool {
        self.window.is_empty()
    }
}

/// Each symbol's lows for `max_runup`: one per hour for the hours before
/// the current one, one per minute inside it.
#[derive(Debug, Default)]
pub struct RunupLows {
    hours: BTreeMap<String, VecDeque<(Ms, f64)>>,
    minutes: BTreeMap<String, BTreeMap<Ms, f64>>,
    rolled: Ms,
    read: bool,
    /// Symbols whose hour bars were read.
    with_hours: BTreeSet<String>,
}

impl RunupLows {
    /// Marks the start's read of hour bars as done.
    pub fn mark_read(&mut self) {
        self.read = true;
    }

    pub fn is_read(&self) -> bool {
        self.read
    }

    /// Marks a symbol's hour bars over the span as read.
    pub fn mark_hours(&mut self, symbol: &str) {
        self.with_hours.insert(symbol.to_string());
    }

    /// Whether a symbol's low reaches back over the span through hour bars,
    /// not only through the snapshots since the start.
    pub fn has_hours(&self, symbol: &str) -> bool {
        self.with_hours.contains(symbol)
    }

    /// A low seen in the minute opening at `open` (a snapshot's price, a
    /// minute bar's low), or the low so far of an hour bar still in
    /// progress, at its hour's open.
    pub fn add(&mut self, symbol: &str, open: Ms, low: f64) {
        if low.is_finite() && low > 0.0 {
            let m = self.minutes.entry(symbol.to_string()).or_default();
            let e = m.entry(open).or_insert(low);
            *e = e.min(low);
        }
    }

    /// The low of a completed hour bar.
    pub fn add_hour(&mut self, symbol: &str, open: Ms, low: f64) {
        if low.is_finite() && low > 0.0 {
            merge(self.hours.entry(symbol.to_string()).or_default(), open, low);
        }
    }

    /// Once per hour: folds the minutes of past hours into their hours and
    /// drops the hours more than `span` before `now`'s.
    pub fn roll(&mut self, now: Ms, span: Ms) {
        let hour = now.div_euclid(HOUR) * HOUR;
        if hour == self.rolled {
            return;
        }
        self.rolled = hour;
        for (s, m) in &mut self.minutes {
            let current = m.split_off(&hour);
            let q = self.hours.entry(s.clone()).or_default();
            for (open, low) in std::mem::replace(m, current) {
                merge(q, open.div_euclid(HOUR) * HOUR, low);
            }
        }
        for q in self.hours.values_mut() {
            while q
                .front()
                .is_some_and(|&(open, _)| open < hour - span - HOUR)
            {
                q.pop_front();
            }
        }
        self.hours.retain(|_, q| !q.is_empty());
        self.minutes.retain(|_, m| !m.is_empty());
        let (hours, minutes) = (&self.hours, &self.minutes);
        self.with_hours
            .retain(|s| hours.contains_key(s) || minutes.contains_key(s));
    }

    /// The lowest price of a symbol over the `span` before the minute
    /// opening at `minute`, from what is held of it.
    pub fn low_before(&self, symbol: &str, minute: Ms, span: Ms) -> Option<f64> {
        let since = minute - span;
        let hours = self.hours.get(symbol).into_iter().flatten();
        let hours = hours
            .filter(|&&(open, _)| open >= since && open + HOUR <= minute)
            .map(|&(_, l)| l);
        let minutes = self.minutes.get(symbol).into_iter().flatten();
        let minutes = minutes
            .filter(|&(&open, _)| open >= since && open < minute)
            .map(|(_, &l)| l);
        hours.chain(minutes).reduce(f64::min)
    }
}

fn merge(q: &mut VecDeque<(Ms, f64)>, open: Ms, low: f64) {
    match q.binary_search_by_key(&open, |&(t, _)| t) {
        Ok(i) => q[i].1 = q[i].1.min(low),
        Err(i) => q.insert(i, (open, low)),
    }
}

/// Why a jump on a symbol is not taken: the first rule of the spec it
/// fails, in the order the spec lists them. `runup_low` is the symbol's
/// low over `max_runup`'s span; without one the rule passes. `t14` is its
/// median daily turnover; without one `min_turnover_14d` fails.
pub fn refusal(
    spec: &SpikeEntry,
    t: &Ticker,
    seen_high: f64,
    runup_low: Option<f64>,
    facts: Option<&SymbolFacts>,
    t14: Option<f64>,
) -> Option<&'static str> {
    if spec.min_change_24h.is_some_and(|m| t.change_24h < m) {
        return Some("change_24h");
    }
    let f = facts.cloned().unwrap_or_default();
    if let Some(m) = spec.min_below_ath {
        let ath = f.ath.unwrap_or(0.0).max(seen_high);
        if !(ath > 0.0 && 1.0 - t.price / ath >= m) {
            return Some("below_ath");
        }
    }
    if let (Some(r), Some(low)) = (spec.max_runup, runup_low)
        && t.price / low - 1.0 >= r.limit
    {
        return Some("runup");
    }
    static_refusal(spec, Some(&f)).or_else(|| turnover_refusal(spec, t14))
}

/// The first of the spike's rules that read only the symbol table (the
/// circulating ratio, copy trading, crypto) that a symbol fails.
pub fn static_refusal(spec: &SpikeEntry, facts: Option<&SymbolFacts>) -> Option<&'static str> {
    let f = facts.cloned().unwrap_or_default();
    if let Some(m) = spec.min_circulating_ratio {
        let r = match spec.circulating {
            CirculatingRatio::CircRatio => f.circ_ratio,
            CirculatingRatio::CircFd => f.circ_fd,
        };
        if r.is_none_or(|r| r <= m) {
            return Some("circulating");
        }
    }
    if spec.copy_trading_only && f.copy_trading.as_deref() != Some("both") {
        return Some("copy_trading");
    }
    if spec.crypto_only && f.crypto != Some(true) {
        return Some("crypto");
    }
    None
}

/// `min_turnover_14d`: an unknown turnover fails it. Not one of
/// `static_refusal`'s rules, which choose the symbols a start reads: a coin's
/// turnover crosses the floor from day to day, and one that does must have
/// its bars.
pub fn turnover_refusal(spec: &SpikeEntry, t14: Option<f64>) -> Option<&'static str> {
    let floor = spec.min_turnover_14d?;
    (!t14.is_some_and(|t| t >= floor)).then_some("turnover")
}

const FIVE_MINUTES: Ms = 5 * 60_000;
/// The open interest compared with a trigger's own is that of a snapshot
/// this far from five minutes before it, at most.
const OI_5M_TOLERANCE: Ms = 15_000;
/// One snapshot of open interest is kept per clock slot this long, which
/// leaves at least one inside the tolerance as long as every slot gets a
/// snapshot.
const OI_5M_SLOT: Ms = 15_000;
/// Slots that the oldest snapshot kept can lie back, and the current one.
const OI_5M_KEPT: usize = ((FIVE_MINUTES + OI_5M_TOLERANCE) / OI_5M_SLOT + 1) as usize;

/// A jump `squeeze_guard.release` holds back: its trigger's time and price,
/// its open-interest rise over 30 minutes and its discount to the index last
/// seen before its minute (whatever the guard's `index`), and when the
/// funding history is read next.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Deferred {
    pub ts: Ms,
    pub price: f64,
    #[serde(default)]
    pub index_discount: Option<f64>,
    #[serde(default)]
    pub oi_rise_30m: Option<f64>,
    pub next_read: Ms,
}

impl Deferred {
    pub fn new(ts: Ms, price: f64, read: &SqueezeRead) -> Self {
        Self {
            ts,
            price,
            index_discount: read.discount,
            oi_rise_30m: read.oi_rise_30m,
            next_read: next_funding_read(ts),
        }
    }

    /// When the wait of `max_wait_hours` runs out.
    pub fn expires(&self, max_wait_hours: f64) -> Ms {
        self.ts + (max_wait_hours * HOUR as f64) as Ms
    }
}

/// The next time after `now` to look for a settlement: a minute after the
/// next whole hour, when settlements are published, and once more five
/// minutes after it for one published late.
pub fn next_funding_read(now: Ms) -> Ms {
    let hour = now.div_euclid(HOUR) * HOUR;
    if now < hour + MINUTE {
        hour + MINUTE
    } else if now < hour + 5 * MINUTE {
        hour + 5 * MINUTE
    } else {
        hour + HOUR + MINUTE
    }
}

/// The release of a jump deferred at `t0`: the first settlement `(ts, rate)`
/// after `t0` whose rate is at least `min_funding`.
pub fn release_settlement(rows: &[(Ms, f64)], t0: Ms, min_funding: f64) -> Option<(Ms, f64)> {
    rows.iter()
        .filter(|r| r.0 > t0 && r.1 >= min_funding)
        .min_by_key(|r| r.0)
        .copied()
}

/// Per symbol: from the snapshots, the index price last seen before the
/// latest minute boundary; the open interest at each 5-minute boundary
/// of the last 245 minutes, as last seen before it or filled from the
/// exchange's history; and the open interest of the first snapshot in each
/// 15-second clock slot of the last 5 minutes 15 seconds.
#[derive(Debug, Default)]
pub struct SqueezeMarks {
    /// (minute of the last snapshot, its index, the last index seen before
    /// that minute).
    index: BTreeMap<String, (Ms, f64, Option<f64>)>,
    /// (5-minute bucket of the last snapshot, its open interest).
    oi_last: BTreeMap<String, (Ms, f64)>,
    /// (boundary, the open interest last seen before it), oldest first.
    oi: BTreeMap<String, VecDeque<(Ms, f64)>>,
    /// Boundaries of `oi` taken from the exchange's open-interest history
    /// rather than seen by the bot.
    oi_history: BTreeMap<String, BTreeSet<Ms>>,
    /// (snapshot time, its open interest, 0 where it has none), oldest first.
    oi_recent: BTreeMap<String, VecDeque<(Ms, f64)>>,
}

/// The index discounts and open-interest rises at a trigger, logged with
/// every jump; `squeeze_guard` judges only `oi_rise_30m` and the discount its
/// `index` names: `discount` (`before_minute`) or `discount_now` (`snapshot`),
/// and `max_oi_rise_240m` judges `oi_rise_240m`.
/// `None` where the value is missing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SqueezeRead {
    /// Trigger price over the index last seen before the trigger's minute, - 1.
    pub discount: Option<f64>,
    /// Trigger price over the snapshot's own index, - 1.
    pub discount_now: Option<f64>,
    pub oi_rise_30m: Option<f64>,
    pub oi_rise_240m: Option<f64>,
    /// The trigger snapshot's open interest over that of the kept snapshot
    /// nearest to five minutes before it, - 1.
    pub oi_rise_5m_now: Option<f64>,
    /// Where the open interest at the trigger's boundary and 30 and 240
    /// minutes before it came from: the bot's snapshots or the exchange's
    /// history.
    pub oi_source: OiSource,
}

/// The source of each open-interest boundary a [`SqueezeRead`] used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct OiSource {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<OiFrom>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_30m: Option<OiFrom>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_240m: Option<OiFrom>,
}

impl OiSource {
    pub fn is_empty(&self) -> bool {
        *self == OiSource::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OiFrom {
    Snapshots,
    History,
}

impl SqueezeMarks {
    /// Takes one snapshot at `now`.
    pub fn observe(&mut self, now: Ms, listed: &BTreeMap<String, Ticker>) {
        let minute = now.div_euclid(MINUTE) * MINUTE;
        let bucket = now.div_euclid(FIVE_MINUTES) * FIVE_MINUTES;
        for (s, t) in listed {
            self.keep_recent_oi(s, now, t.open_interest.unwrap_or(0.0));
            if let Some(ix) = t.index.filter(|x| *x > 0.0) {
                let e = self.index.entry(s.clone()).or_insert((minute, ix, None));
                if minute > e.0 {
                    *e = (minute, ix, Some(e.1));
                } else {
                    e.1 = ix;
                }
            }
            if let Some(oi) = t.open_interest.filter(|x| *x > 0.0) {
                let q = self.oi.entry(s.clone()).or_default();
                match self.oi_last.get_mut(s) {
                    Some(last) if bucket > last.0 => {
                        let at = q.partition_point(|(b, _)| *b < bucket);
                        if q.get(at).is_some_and(|(b, _)| *b == bucket) {
                            q[at].1 = last.1;
                            if let Some(h) = self.oi_history.get_mut(s) {
                                h.remove(&bucket);
                            }
                        } else {
                            q.insert(at, (bucket, last.1));
                        }
                        *last = (bucket, oi);
                    }
                    Some(last) => last.1 = oi,
                    None => {
                        self.oi_last.insert(s.clone(), (bucket, oi));
                    }
                }
                while q.front().is_some_and(|(b, _)| *b < bucket - 245 * MINUTE) {
                    q.pop_front();
                }
                if let Some(h) = self.oi_history.get_mut(s) {
                    h.retain(|b| *b >= bucket - 245 * MINUTE);
                }
            }
        }
    }

    fn keep_recent_oi(&mut self, symbol: &str, now: Ms, oi: f64) {
        let slot = |ts: Ms| ts.div_euclid(OI_5M_SLOT);
        let q = match self.oi_recent.get_mut(symbol) {
            Some(q) => q,
            None => self
                .oi_recent
                .entry(symbol.to_string())
                .or_insert_with(|| VecDeque::with_capacity(OI_5M_KEPT)),
        };
        if q.back().is_some_and(|&(ts, _)| slot(ts) >= slot(now)) {
            return;
        }
        while q
            .front()
            .is_some_and(|&(ts, _)| ts < now - FIVE_MINUTES - OI_5M_TOLERANCE)
        {
            q.pop_front();
        }
        q.push_back((now, oi));
    }

    /// The rise from the kept snapshot nearest to five minutes before `now`
    /// to `oi`; `None` where either has no open interest.
    fn oi_rise_5m(&self, symbol: &str, now: Ms, oi: Option<f64>) -> Option<f64> {
        let known = |x: &f64| x.is_finite() && *x > 0.0;
        let off = |ts: Ms| (now - ts - FIVE_MINUTES).abs();
        let &(_, before) = self
            .oi_recent
            .get(symbol)?
            .iter()
            .filter(|&&(ts, _)| off(ts) <= OI_5M_TOLERANCE)
            .min_by_key(|&&(ts, _)| off(ts))?;
        Some(oi.filter(known)? / Some(before).filter(known)? - 1.0)
    }

    /// The discounts and rises for a trigger on `symbol`, with `t` the ticker
    /// of the snapshot observed at `now`.
    pub fn read(&self, symbol: &str, now: Ms, t: &Ticker) -> SqueezeRead {
        let minute = now.div_euclid(MINUTE) * MINUTE;
        let m = now.div_euclid(FIVE_MINUTES) * FIVE_MINUTES;
        let before = self
            .index
            .get(symbol)
            .filter(|e| e.0 == minute)
            .and_then(|e| e.2);
        let (oi_rise_30m, oi_rise_240m, oi_source) = self.oi_rises(symbol, m);
        SqueezeRead {
            discount: before.map(|ix| t.price / ix - 1.0),
            discount_now: t.index.filter(|x| *x > 0.0).map(|ix| t.price / ix - 1.0),
            oi_rise_30m,
            oi_rise_240m,
            oi_rise_5m_now: self.oi_rise_5m(symbol, now, t.open_interest),
            oi_source,
        }
    }

    /// The open interest at boundary `b` of `symbol`, and its source.
    fn oi_at(&self, symbol: &str, b: Ms) -> Option<(f64, OiFrom)> {
        let v = self
            .oi
            .get(symbol)?
            .iter()
            .find(|(x, _)| *x == b)
            .map(|(_, v)| *v)?;
        let from = if self.oi_history.get(symbol).is_some_and(|h| h.contains(&b)) {
            OiFrom::History
        } else {
            OiFrom::Snapshots
        };
        Some((v, from))
    }

    /// The rises over 30 and 240 minutes to boundary `m`, with the sources
    /// of the boundaries they read.
    fn oi_rises(&self, symbol: &str, m: Ms) -> (Option<f64>, Option<f64>, OiSource) {
        let at = self.oi_at(symbol, m);
        let b30 = self.oi_at(symbol, m - 30 * MINUTE);
        let b240 = self.oi_at(symbol, m - 240 * MINUTE);
        let rise = |b: Option<(f64, OiFrom)>| Some(at?.0 / b?.0 - 1.0);
        (
            rise(b30),
            rise(b240),
            OiSource {
                at: at.map(|x| x.1),
                before_30m: b30.map(|x| x.1),
                before_240m: b240.map(|x| x.1),
            },
        )
    }

    /// The rises to the 5-minute boundary of a trigger at `ts`, read again
    /// after [`SqueezeMarks::fill_oi`].
    pub fn oi_rises_at(&self, symbol: &str, ts: Ms) -> (Option<f64>, Option<f64>, OiSource) {
        self.oi_rises(symbol, ts.div_euclid(FIVE_MINUTES) * FIVE_MINUTES)
    }

    /// The boundaries a trigger at `ts` reads (its own, 30 and 240 minutes
    /// before) that `symbol`'s series lacks, oldest first.
    pub fn missing_oi(&self, symbol: &str, ts: Ms) -> Vec<Ms> {
        let m = ts.div_euclid(FIVE_MINUTES) * FIVE_MINUTES;
        [m - 240 * MINUTE, m - 30 * MINUTE, m]
            .into_iter()
            .filter(|b| self.oi_at(symbol, *b).is_none())
            .collect()
    }

    /// Fills boundaries of `symbol` that its series lacks with rows of the
    /// exchange's 5-minute open-interest history `(ts, open interest)`: a
    /// row counts only for the boundary with exactly its timestamp, and a
    /// value of 0 is missing. Boundaries the bot saw are kept.
    pub fn fill_oi(&mut self, symbol: &str, rows: &[(Ms, f64)]) {
        let q = self.oi.entry(symbol.to_string()).or_default();
        let hist = self.oi_history.entry(symbol.to_string()).or_default();
        for &(ts, v) in rows {
            if ts.rem_euclid(FIVE_MINUTES) != 0 || !(v.is_finite() && v > 0.0) {
                continue;
            }
            let at = q.partition_point(|(b, _)| *b < ts);
            if q.get(at).is_some_and(|(b, _)| *b == ts) {
                continue;
            }
            q.insert(at, (ts, v));
            hist.insert(ts);
        }
    }
}

/// Whether `squeeze_guard` flags a trigger: the discount its `index` names
/// at or past `max_index_discount` and, when set, an open-interest rise at or past
/// `min_oi_rise_30m`. A missing value does not flag.
pub fn squeeze_flagged(g: &SqueezeGuard, r: &SqueezeRead) -> bool {
    let discount = match g.index {
        SqueezeIndex::BeforeMinute => r.discount,
        SqueezeIndex::Snapshot => r.discount_now,
    };
    discount.is_some_and(|d| d <= -g.max_index_discount)
        && g.min_oi_rise_30m
            .is_none_or(|m| r.oi_rise_30m.is_some_and(|x| x >= m))
}

/// `max_oi_rise_240m`: a rise over 240 minutes at or above it fails; an
/// unknown rise passes.
pub fn oi_buildup_refusal(spec: &SpikeEntry, oi_rise_240m: Option<f64>) -> Option<&'static str> {
    let limit = spec.max_oi_rise_240m?;
    oi_rise_240m
        .is_some_and(|r| r >= limit)
        .then_some("oi_buildup")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::strategy::MaxRunup;

    fn spec() -> SpikeEntry {
        SpikeEntry {
            rise: 0.10,
            window_seconds: 600,
            check_seconds: 3,
            delay_seconds: 6,
            min_change_24h: Some(-0.10),
            min_below_ath: Some(0.78),
            min_circulating_ratio: Some(0.6),
            circulating: CirculatingRatio::CircRatio,
            copy_trading_only: false,
            crypto_only: false,
            loss_cooldown_hours: None,
            minute_lows_above: None,
            max_runup: None,
            squeeze_guard: None,
            min_turnover_14d: None,
            max_oi_rise_240m: None,
        }
    }

    fn snap(px: f64) -> BTreeMap<String, Ticker> {
        BTreeMap::from([(
            "A".to_string(),
            Ticker {
                price: px,
                ..Ticker::default()
            },
        )])
    }

    #[test]
    fn a_minute_bar_low_between_snapshots_lowers_the_window_low() {
        let s = spec();
        let mut w = SpikeWatch::default();
        let mut t = 0;
        while t <= 600_000 {
            assert!(w.observe(&s, t, t, &snap(1.0)).is_empty());
            t += 3_000;
        }
        // 1.08 is 8% over every snapshot, 10% over a wick of the last minute.
        assert!(w.observe(&s, t, t, &snap(1.08)).is_empty());
        w.add_bars("A", &[(540_000, 0.98)]);
        t += 3_000;
        let got = w.observe(&s, t, t, &snap(1.08));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].low, 0.98);
        // The bar leaves the window ten minutes after it opened.
        assert_eq!(w.low("A", 1_140_000, 600_000), Some(0.98));
        assert_eq!(w.low("A", 1_140_001, 600_000), Some(1.0));
    }

    #[test]
    fn a_seeded_watch_triggers_from_its_second_snapshot_and_not_on_a_standing_jump() {
        let s = spec();
        let mut w = SpikeWatch::default();
        let now = 10 * 60_000;
        let bars: Vec<(Ms, f64)> = (0..10).map(|m| (m * 60_000, 1.0)).collect();
        w.add_bars("A", &bars);
        w.add_bars("B", &bars);
        w.seed();
        let two = |a: f64, b: f64| {
            BTreeMap::from([
                (
                    "A".to_string(),
                    Ticker {
                        price: a,
                        ..Ticker::default()
                    },
                ),
                (
                    "B".to_string(),
                    Ticker {
                        price: b,
                        ..Ticker::default()
                    },
                ),
            ])
        };
        // B already stands 20% over its bars at the start: not a jump.
        assert!(w.observe(&s, now, now, &two(1.0, 1.2)).is_empty());
        let got = w.observe(&s, now + 3_000, now + 3_000, &two(1.1, 1.2));
        assert_eq!(
            got.iter().map(|t| t.symbol.as_str()).collect::<Vec<_>>(),
            vec!["A"]
        );
    }

    #[test]
    fn a_jump_over_the_window_low_triggers_once_until_it_falls_back() {
        let s = spec();
        let mut w = SpikeWatch::default();
        let mut t = 0;
        // A whole window of flat prices first.
        while t <= 600_000 {
            assert!(w.observe(&s, t, t, &snap(1.0)).is_empty());
            t += 3_000;
        }
        let got = w.observe(&s, t, t, &snap(1.1));
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].due, got[0].low, got[0].high), (t + 6_000, 1.0, 1.1));
        t += 3_000;
        assert!(w.observe(&s, t, t, &snap(1.12)).is_empty(), "still above");
        t += 3_000;
        assert!(w.observe(&s, t, t, &snap(1.05)).is_empty(), "fell back");
        t += 3_000;
        assert_eq!(w.observe(&s, t, t, &snap(1.11)).len(), 1, "a new trigger");
    }

    #[test]
    fn the_delay_counts_from_the_snapshot_mark() {
        let s = spec();
        let mut w = SpikeWatch::default();
        let mut t = 0;
        while t <= 600_000 {
            w.observe(&s, t, t, &snap(1.0));
            t += 3_000;
        }
        let got = w.observe(&s, t + 91, t, &snap(1.1));
        assert_eq!(got[0].due, t + 6_000, "two marks on, whenever it answered");
        assert_eq!(got[0].ts, t + 91);
    }

    #[test]
    fn nothing_triggers_before_a_whole_window_was_seen() {
        let s = spec();
        let mut w = SpikeWatch::default();
        assert!(w.observe(&s, 0, 0, &snap(1.0)).is_empty());
        assert!(w.observe(&s, 3_000, 3_000, &snap(1.2)).is_empty());
    }

    #[test]
    fn the_low_leaves_the_window_after_its_span() {
        let s = spec();
        let mut w = SpikeWatch::default();
        w.observe(&s, 0, 0, &snap(1.0));
        // Price steps up slowly; the 1.0 low is gone once 600 s have passed.
        w.observe(&s, 300_000, 300_000, &snap(1.05));
        assert!(w.observe(&s, 601_000, 601_000, &snap(1.09)).is_empty());
        assert!(
            w.observe(&s, 602_000, 602_000, &snap(1.1)).is_empty(),
            "1.1 over the 1.05 low is under 10%"
        );
    }

    #[test]
    fn the_table_rules_alone_ignore_price() {
        let s = SpikeEntry {
            copy_trading_only: true,
            crypto_only: true,
            ..spec()
        };
        let good = SymbolFacts {
            circ_ratio: Some(0.7),
            copy_trading: Some("both".into()),
            crypto: Some(true),
            ..SymbolFacts::default()
        };
        assert_eq!(static_refusal(&s, Some(&good)), None);
        let thin = SymbolFacts {
            circ_ratio: Some(0.5),
            ..good.clone()
        };
        assert_eq!(static_refusal(&s, Some(&thin)), Some("circulating"));
        assert_eq!(static_refusal(&s, None), Some("circulating"));
    }

    #[test]
    fn the_turnover_floor_refuses_below_it_and_an_unknown_turnover() {
        let facts = SymbolFacts {
            circ_ratio: Some(0.7),
            ath: Some(10.0),
            ..SymbolFacts::default()
        };
        let t = Ticker {
            price: 2.0,
            ..Ticker::default()
        };
        let mut s = spec();
        for t14 in [None, Some(1.0)] {
            assert_eq!(refusal(&s, &t, 2.0, None, Some(&facts), t14), None);
        }
        s.min_turnover_14d = Some(50.0);
        for (t14, want) in [
            (None, Some("turnover")),
            (Some(49.9), Some("turnover")),
            (Some(50.0), None),
            (Some(50.1), None),
        ] {
            assert_eq!(turnover_refusal(&s, t14), want);
            assert_eq!(refusal(&s, &t, 2.0, None, Some(&facts), t14), want);
        }
        // The symbol table's rules come first and do not read the floor.
        assert_eq!(static_refusal(&s, Some(&facts)), None);
        s.crypto_only = true;
        assert_eq!(
            refusal(&s, &t, 2.0, None, Some(&facts), None),
            Some("crypto")
        );
    }

    #[test]
    fn the_turnover_table_reads_its_fields_and_ignores_others() {
        let t: TurnoverTable = serde_json::from_str(
            r#"{"asof":"1970-01-01","asof_ms":86400000,"updated_ms":1,"window_days":14,
                "later":{"x":[1]},"symbols":{
                "AUSDT":{"t14":12.5,"days":14,"more":"y"},"BUSDT":{"t14":null,"days":3}}}"#,
        )
        .unwrap();
        assert_eq!((t.asof.as_str(), t.asof_ms), ("1970-01-01", DAY_MS));
        assert_eq!(t.symbols.len(), 2);
        assert_eq!(t.t14("AUSDT"), Some(12.5));
        assert_eq!(t.t14("BUSDT"), None);
        assert_eq!(t.t14("ausdt"), None);
        for bad in [
            "{",
            r#"{"asof":"d","asof_ms":1}"#,
            r#"{"asof_ms":1,"symbols":{}}"#,
        ] {
            assert!(serde_json::from_str::<TurnoverTable>(bad).is_err());
        }
    }

    #[test]
    fn a_turnover_table_is_stale_past_three_days() {
        let t = TurnoverTable {
            asof_ms: 1_000,
            ..TurnoverTable::default()
        };
        assert!(!t.is_stale(1_000 + 3 * DAY_MS));
        assert!(t.is_stale(1_001 + 3 * DAY_MS));
    }

    #[test]
    fn runup_lows_take_past_hours_and_minutes_before_the_trigger_minute() {
        let h = HOUR;
        let span = 14 * 24 * h;
        let mut r = RunupLows::default();
        let now = 20 * 24 * h + 30 * MINUTE;
        // An hour too old, one whole inside the span, the start's partial hour.
        r.add_hour("A", now - span - 2 * h, 0.1);
        r.add_hour("A", now - span + h, 0.8);
        r.add("A", 20 * 24 * h, 0.9);
        r.roll(now, span);
        r.add("A", now - MINUTE, 0.85);
        r.add("A", now, 0.5);
        let minute = now;
        assert_eq!(r.low_before("A", minute, span), Some(0.8));
        // The next hour folds the minutes into their hour and keeps them.
        let later = now + h;
        r.roll(later, span);
        assert_eq!(r.low_before("A", later, span), Some(0.5));
        assert_eq!(r.low_before("B", later, span), None);
        let mut s = spec();
        s.max_runup = Some(MaxRunup {
            days: 14.0,
            limit: 0.6,
        });
        let facts = SymbolFacts {
            circ_ratio: Some(0.7),
            ath: Some(100.0),
            ..SymbolFacts::default()
        };
        let t = Ticker {
            price: 1.6,
            ..Ticker::default()
        };
        assert_eq!(
            refusal(&s, &t, 1.6, Some(1.0), Some(&facts), None),
            Some("runup")
        );
        assert_eq!(refusal(&s, &t, 1.6, Some(1.01), Some(&facts), None), None);
        assert_eq!(refusal(&s, &t, 1.6, None, Some(&facts), None), None);
    }

    #[test]
    fn refusal_names_the_first_rule_that_fails() {
        let mut s = spec();
        let facts = SymbolFacts {
            circ_ratio: Some(0.7),
            circ_fd: Some(0.5),
            ath: Some(10.0),
            copy_trading: Some("both".into()),
            crypto: Some(true),
        };
        let t = |price, change_24h| Ticker {
            price,
            change_24h,
            ..Ticker::default()
        };
        assert_eq!(
            refusal(&s, &t(2.0, 0.0), 2.0, None, Some(&facts), None),
            None
        );
        assert_eq!(
            refusal(&s, &t(2.0, -0.2), 2.0, None, Some(&facts), None),
            Some("change_24h")
        );
        assert_eq!(
            refusal(&s, &t(3.0, 0.0), 3.0, None, Some(&facts), None),
            Some("below_ath")
        );
        // A higher price seen live raises the all-time high.
        assert_eq!(
            refusal(&s, &t(2.5, 0.0), 20.0, None, Some(&facts), None),
            None
        );
        assert_eq!(
            refusal(&s, &t(2.0, 0.0), 2.0, None, None, None),
            Some("below_ath")
        );
        s.circulating = CirculatingRatio::CircFd;
        assert_eq!(
            refusal(&s, &t(2.0, 0.0), 2.0, None, Some(&facts), None),
            Some("circulating")
        );
        s.circulating = CirculatingRatio::CircRatio;
        s.copy_trading_only = true;
        s.crypto_only = true;
        let one_way = SymbolFacts {
            copy_trading: Some("long".into()),
            ..facts.clone()
        };
        assert_eq!(
            refusal(&s, &t(2.0, 0.0), 2.0, None, Some(&one_way), None),
            Some("copy_trading")
        );
        let not_crypto = SymbolFacts {
            crypto: Some(false),
            ..facts
        };
        assert_eq!(
            refusal(&s, &t(2.0, 0.0), 2.0, None, Some(&not_crypto), None),
            Some("crypto")
        );
    }

    fn tk(price: f64, index: Option<f64>, oi: Option<f64>) -> BTreeMap<String, Ticker> {
        BTreeMap::from([(
            "A".to_string(),
            Ticker {
                price,
                index,
                open_interest: oi,
                ..Ticker::default()
            },
        )])
    }

    #[test]
    fn the_discount_reads_the_index_last_seen_before_the_trigger_minute() {
        let mut m = SqueezeMarks::default();
        m.observe(10_000, &tk(1.0, Some(1.00), None));
        m.observe(57_000, &tk(1.0, Some(1.05), None));
        // Inside the first minute nothing came before it.
        assert_eq!(
            m.read("A", 57_000, &tk(1.0, None, None)["A"]).discount,
            None
        );
        let now = 61_000;
        m.observe(now, &tk(0.95, Some(1.20), None));
        let r = m.read("A", now, &tk(0.95, Some(1.20), None)["A"]);
        assert!((r.discount.unwrap() - (0.95 / 1.05 - 1.0)).abs() < 1e-12);
        assert!((r.discount_now.unwrap() - (0.95 / 1.20 - 1.0)).abs() < 1e-12);
        // A later snapshot of the same minute keeps the same boundary value.
        m.observe(62_000, &tk(0.9, Some(1.3), None));
        let r = m.read("A", 62_000, &tk(0.9, Some(1.3), None)["A"]);
        assert!((r.discount.unwrap() - (0.9 / 1.05 - 1.0)).abs() < 1e-12);
        assert_eq!(
            m.read("B", now, &tk(1.0, None, None)["A"]),
            SqueezeRead::default()
        );
    }

    #[test]
    fn the_oi_rise_compares_five_minute_boundaries_30_minutes_apart() {
        let mut m = SqueezeMarks::default();
        let min = 60_000;
        // One snapshot every minute; OI = 100 + minutes elapsed.
        for k in 0..=41 {
            m.observe(k * min + 1_000, &tk(1.0, None, Some(100.0 + k as f64)));
        }
        // At 41m the boundary is 40m: last seen before it was minute 39 (139);
        // 30 minutes earlier, 10m: minute 9 (109).
        let r = m.read("A", 41 * min + 1_000, &tk(1.0, None, None)["A"]);
        assert!((r.oi_rise_30m.unwrap() - (139.0 / 109.0 - 1.0)).abs() < 1e-12);
        assert_eq!(r.oi_rise_240m, None);
        // A boundary the bot did not see (started late) reads nothing.
        let mut late = SqueezeMarks::default();
        late.observe(20 * min + 1_000, &tk(1.0, None, Some(1.0)));
        late.observe(41 * min, &tk(1.0, None, Some(2.0)));
        assert_eq!(
            late.read("A", 41 * min, &tk(1.0, None, None)["A"])
                .oi_rise_30m,
            None
        );
    }

    #[test]
    fn the_five_minute_oi_rise_takes_a_snapshot_285_to_315_seconds_old() {
        let read = |m: &SqueezeMarks, now: Ms, oi: Option<f64>| {
            m.read("A", now, &tk(1.0, None, oi)["A"]).oi_rise_5m_now
        };
        let mut one = SqueezeMarks::default();
        assert_eq!(read(&one, 300_000, Some(110.0)), None, "no history");
        one.observe(0, &tk(1.0, None, Some(100.0)));
        for (age, found) in [
            (284_000, false),
            (285_000, true),
            (300_000, true),
            (315_000, true),
            (316_000, false),
        ] {
            let rise = read(&one, age, Some(110.0));
            assert_eq!(rise.is_some(), found, "{age}");
            assert!(rise.is_none_or(|r| (r - 0.1).abs() < 1e-12));
        }
        for oi in [None, Some(0.0), Some(f64::NAN), Some(f64::INFINITY)] {
            assert_eq!(read(&one, 300_000, oi), None);
            let mut m = SqueezeMarks::default();
            m.observe(0, &tk(1.0, None, oi));
            assert_eq!(read(&m, 300_000, Some(110.0)), None);
        }
    }

    #[test]
    fn snapshots_every_three_seconds_always_leave_one_for_the_five_minute_rise() {
        let mut m = SqueezeMarks::default();
        for k in 0..600 {
            // Answered up to a second late.
            let now = k * 3_000 + (k * 379) % 1_000;
            m.observe(now, &tk(1.0, None, Some(now as f64 + 1.0)));
            let q = &m.oi_recent["A"];
            assert!(q.len() <= OI_5M_KEPT && q.capacity() == OI_5M_KEPT);
            if now >= 315_000 {
                let r = m.read("A", now, &tk(1.0, None, Some(1.0))["A"]);
                let before = 1.0 / (r.oi_rise_5m_now.unwrap() + 1.0) - 1.0;
                let off = (now as f64 - before - 300_000.0).abs();
                assert!(off <= 10_000.0, "{off}");
            }
        }
    }

    #[test]
    fn the_release_is_the_first_settlement_after_the_trigger_at_or_above_the_rate() {
        let rows = [
            (1_000, 0.01),
            (2_000, -0.02),
            (3_000, -0.0004),
            (4_000, 0.0003),
        ];
        // A settlement at exactly the trigger's time does not count.
        assert_eq!(
            release_settlement(&rows, 1_000, -0.0004),
            Some((3_000, -0.0004))
        );
        assert_eq!(release_settlement(&rows, 999, -0.0004), Some((1_000, 0.01)));
        assert_eq!(release_settlement(&rows, 3_000, 0.0), Some((4_000, 0.0003)));
        assert_eq!(release_settlement(&rows, 4_000, -1.0), None);
        assert_eq!(release_settlement(&[], 0, -1.0), None);
    }

    #[test]
    fn the_funding_history_is_read_a_minute_and_five_minutes_after_each_hour() {
        let h = HOUR;
        assert_eq!(next_funding_read(3 * h + 20 * MINUTE), 4 * h + MINUTE);
        assert_eq!(next_funding_read(4 * h + MINUTE), 4 * h + 5 * MINUTE);
        assert_eq!(next_funding_read(4 * h + 5 * MINUTE), 5 * h + MINUTE);
        assert_eq!(next_funding_read(4 * h), 4 * h + MINUTE);
        let d = Deferred::new(10 * MINUTE, 1.2, &SqueezeRead::default());
        assert_eq!(d.next_read, h + MINUTE);
        assert_eq!(d.expires(1.5), 10 * MINUTE + 90 * MINUTE);
    }

    #[test]
    fn the_history_fills_only_missing_boundaries_with_rows_stamped_exactly_there() {
        let min = 60_000;
        let mut m = SqueezeMarks::default();
        // Started 20 minutes in: boundaries 25m..40m are the bot's own.
        for k in 20..=41 {
            m.observe(k * min + 1_000, &tk(1.0, None, Some(100.0 + k as f64)));
        }
        let at = 41 * min + 1_000;
        assert_eq!(m.missing_oi("A", at), vec![-200 * min, 10 * min]);
        m.fill_oi(
            "A",
            &[
                (5 * min, 50.0),
                (10 * min, 0.0),
                (12 * min, 60.0),
                (25 * min, 1.0),
                (-200 * min, 80.0),
            ],
        );
        // The zero and the off-boundary row do not count; the bot's own
        // boundary at 25m is kept.
        assert_eq!(m.missing_oi("A", at), vec![10 * min]);
        let (r30, r240, src) = m.oi_rises_at("A", at);
        assert_eq!(r30, None);
        assert!((r240.unwrap() - (139.0 / 80.0 - 1.0)).abs() < 1e-12);
        assert_eq!(
            src,
            OiSource {
                at: Some(OiFrom::Snapshots),
                before_30m: None,
                before_240m: Some(OiFrom::History),
            }
        );
        m.fill_oi("A", &[(10 * min, 110.0)]);
        let r = m.read("A", at, &tk(1.0, None, None)["A"]);
        assert!((r.oi_rise_30m.unwrap() - (139.0 / 110.0 - 1.0)).abs() < 1e-12);
        assert_eq!(r.oi_source.before_30m, Some(OiFrom::History));
        // The series goes on after filled boundaries.
        m.fill_oi("A", &[(15 * min, 120.0)]);
        m.observe(46 * min, &tk(1.0, None, Some(200.0)));
        let (r30, _, _) = m.oi_rises_at("A", 46 * min);
        assert!((r30.unwrap() - (141.0 / 120.0 - 1.0)).abs() < 1e-12);
    }

    #[test]
    fn the_guard_flags_a_deep_discount_with_rising_oi_and_nothing_missing() {
        let g = SqueezeGuard {
            max_index_discount: 0.05,
            index: SqueezeIndex::BeforeMinute,
            min_oi_rise_30m: Some(0.1),
            release: None,
        };
        let r = |d: Option<f64>, oi: Option<f64>| SqueezeRead {
            discount: d,
            oi_rise_30m: oi,
            ..SqueezeRead::default()
        };
        assert!(squeeze_flagged(&g, &r(Some(-0.05), Some(0.1))));
        assert!(!squeeze_flagged(&g, &r(Some(-0.049), Some(0.5))));
        assert!(!squeeze_flagged(&g, &r(Some(-0.2), Some(0.09))));
        assert!(!squeeze_flagged(&g, &r(None, Some(0.5))));
        assert!(!squeeze_flagged(&g, &r(Some(-0.2), None)));
        let discount_only = SqueezeGuard {
            min_oi_rise_30m: None,
            ..g
        };
        assert!(squeeze_flagged(&discount_only, &r(Some(-0.06), None)));
    }

    #[test]
    fn the_guard_judges_only_the_discount_its_index_names() {
        let before = SqueezeGuard {
            max_index_discount: 0.05,
            index: SqueezeIndex::BeforeMinute,
            min_oi_rise_30m: Some(0.1),
            release: None,
        };
        let snapshot = SqueezeGuard {
            index: SqueezeIndex::Snapshot,
            ..before
        };
        let r = |discount: Option<f64>, discount_now: Option<f64>, oi: Option<f64>| SqueezeRead {
            discount,
            discount_now,
            oi_rise_30m: oi,
            ..SqueezeRead::default()
        };
        for now in [-0.05, -0.2] {
            let read = r(Some(-0.049), Some(now), Some(0.1));
            assert!(squeeze_flagged(&snapshot, &read));
            assert!(!squeeze_flagged(&before, &read));
        }
        let short = r(Some(-0.049), Some(-0.049), Some(0.1));
        assert!(!squeeze_flagged(&snapshot, &short));
        assert!(!squeeze_flagged(&before, &short));
        // The other index's discount never stands in for a missing one.
        assert!(!squeeze_flagged(&snapshot, &r(Some(-0.2), None, Some(0.1))));
        assert!(!squeeze_flagged(&before, &r(None, Some(-0.2), Some(0.1))));
        // The rise gates under `snapshot` too.
        for oi in [Some(0.09), None] {
            assert!(!squeeze_flagged(&snapshot, &r(None, Some(-0.2), oi)));
        }
    }

    #[test]
    fn the_open_interest_limit_refuses_a_rise_at_or_above_it_and_passes_an_unknown_one() {
        let mut s = spec();
        assert_eq!(oi_buildup_refusal(&s, Some(9.0)), None);
        s.max_oi_rise_240m = Some(0.2);
        for (rise, want) in [
            (Some(0.2), Some("oi_buildup")),
            (Some(2.0), Some("oi_buildup")),
            (Some(0.19), None),
            (Some(-0.3), None),
            (None, None),
        ] {
            assert_eq!(oi_buildup_refusal(&s, rise), want);
        }
    }

    #[test]
    fn a_snapshot_without_an_index_price_does_not_flag_under_snapshot() {
        let g = SqueezeGuard {
            max_index_discount: 0.05,
            index: SqueezeIndex::Snapshot,
            min_oi_rise_30m: None,
            release: None,
        };
        let mut m = SqueezeMarks::default();
        m.observe(57_000, &tk(1.0, Some(1.0), None));
        // An index price inside the minute is what makes `discount` known.
        m.observe(60_000, &tk(1.0, Some(1.0), None));
        for index in [None, Some(0.0)] {
            let t = tk(0.8, index, None);
            m.observe(61_000, &t);
            let r = m.read("A", 61_000, &t["A"]);
            assert!((r.discount.unwrap() - (0.8 - 1.0)).abs() < 1e-12);
            assert_eq!(r.discount_now, None);
            assert!(!squeeze_flagged(&g, &r));
        }
    }
}
