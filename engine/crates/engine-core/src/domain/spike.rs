//! `entry.spike`: a whole-market watch that opens where a symbol's price
//! jumps a set fraction above its lowest price of a short window.
//!
//! The watch sees one snapshot of every symbol's last price per check, so
//! the window's low is the lowest snapshot in it, not the lowest trade,
//! unless it is also given one-minute bars (`add_bars`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::domain::market::{HOUR_MS as HOUR, Ms};
use crate::domain::strategy::{CirculatingRatio, SpikeEntry};

/// One symbol's last price and its change over the last 24 hours (a
/// fraction), as the exchange's ticker states them, with the best bid and
/// ask when it states them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Ticker {
    pub price: f64,
    pub change_24h: f64,
    pub bid: Option<f64>,
    pub ask: Option<f64>,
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

    /// Takes one snapshot at `now` and returns the symbols that rose to the
    /// trigger level in it: a symbol counts again only after one snapshot
    /// below the level. Nothing triggers until the watch has seen a whole
    /// window of snapshots or is seeded (`seed`), and the first snapshot
    /// never triggers.
    pub fn observe(
        &mut self,
        spec: &SpikeEntry,
        now: Ms,
        tickers: &BTreeMap<String, Ticker>,
    ) -> Vec<Trigger> {
        let span = Ms::from(spec.window_seconds) * 1000;
        // The delay counts from the snapshot's mark, not from when its
        // answer came, so a snapshot that answered late is not pushed past
        // the mark the delay names.
        let every = Ms::from(spec.check_seconds.max(1)) * 1000;
        let due = now - now.rem_euclid(every) + Ms::from(spec.delay_seconds) * 1000;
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
/// low over `max_runup`'s span; without one the rule passes.
pub fn refusal(
    spec: &SpikeEntry,
    t: &Ticker,
    seen_high: f64,
    runup_low: Option<f64>,
    facts: Option<&SymbolFacts>,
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
    static_refusal(spec, Some(&f))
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
            assert!(w.observe(&s, t, &snap(1.0)).is_empty());
            t += 3_000;
        }
        // 1.08 is 8% over every snapshot, 10% over a wick of the last minute.
        assert!(w.observe(&s, t, &snap(1.08)).is_empty());
        w.add_bars("A", &[(540_000, 0.98)]);
        t += 3_000;
        let got = w.observe(&s, t, &snap(1.08));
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
        assert!(w.observe(&s, now, &two(1.0, 1.2)).is_empty());
        let got = w.observe(&s, now + 3_000, &two(1.1, 1.2));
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
            assert!(w.observe(&s, t, &snap(1.0)).is_empty());
            t += 3_000;
        }
        let got = w.observe(&s, t, &snap(1.1));
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].due, got[0].low, got[0].high), (t + 6_000, 1.0, 1.1));
        t += 3_000;
        assert!(w.observe(&s, t, &snap(1.12)).is_empty(), "still above");
        t += 3_000;
        assert!(w.observe(&s, t, &snap(1.05)).is_empty(), "fell back");
        t += 3_000;
        assert_eq!(w.observe(&s, t, &snap(1.11)).len(), 1, "a new trigger");
    }

    #[test]
    fn the_delay_counts_from_the_snapshot_mark() {
        let s = spec();
        let mut w = SpikeWatch::default();
        let mut t = 0;
        while t <= 600_000 {
            w.observe(&s, t, &snap(1.0));
            t += 3_000;
        }
        let got = w.observe(&s, t + 91, &snap(1.1));
        assert_eq!(got[0].due, t + 6_000, "two marks on, whenever it answered");
        assert_eq!(got[0].ts, t + 91);
    }

    #[test]
    fn nothing_triggers_before_a_whole_window_was_seen() {
        let s = spec();
        let mut w = SpikeWatch::default();
        assert!(w.observe(&s, 0, &snap(1.0)).is_empty());
        assert!(w.observe(&s, 3_000, &snap(1.2)).is_empty());
    }

    #[test]
    fn the_low_leaves_the_window_after_its_span() {
        let s = spec();
        let mut w = SpikeWatch::default();
        w.observe(&s, 0, &snap(1.0));
        // Price steps up slowly; the 1.0 low is gone once 600 s have passed.
        w.observe(&s, 300_000, &snap(1.05));
        assert!(w.observe(&s, 601_000, &snap(1.09)).is_empty());
        assert!(
            w.observe(&s, 602_000, &snap(1.1)).is_empty(),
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
        assert_eq!(refusal(&s, &t, 1.6, Some(1.0), Some(&facts)), Some("runup"));
        assert_eq!(refusal(&s, &t, 1.6, Some(1.01), Some(&facts)), None);
        assert_eq!(refusal(&s, &t, 1.6, None, Some(&facts)), None);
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
        assert_eq!(refusal(&s, &t(2.0, 0.0), 2.0, None, Some(&facts)), None);
        assert_eq!(
            refusal(&s, &t(2.0, -0.2), 2.0, None, Some(&facts)),
            Some("change_24h")
        );
        assert_eq!(
            refusal(&s, &t(3.0, 0.0), 3.0, None, Some(&facts)),
            Some("below_ath")
        );
        // A higher price seen live raises the all-time high.
        assert_eq!(refusal(&s, &t(2.5, 0.0), 20.0, None, Some(&facts)), None);
        assert_eq!(
            refusal(&s, &t(2.0, 0.0), 2.0, None, None),
            Some("below_ath")
        );
        s.circulating = CirculatingRatio::CircFd;
        assert_eq!(
            refusal(&s, &t(2.0, 0.0), 2.0, None, Some(&facts)),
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
            refusal(&s, &t(2.0, 0.0), 2.0, None, Some(&one_way)),
            Some("copy_trading")
        );
        let not_crypto = SymbolFacts {
            crypto: Some(false),
            ..facts
        };
        assert_eq!(
            refusal(&s, &t(2.0, 0.0), 2.0, None, Some(&not_crypto)),
            Some("crypto")
        );
    }
}
