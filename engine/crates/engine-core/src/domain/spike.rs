//! `entry.spike`: a whole-market watch that opens where a symbol's price
//! jumps a set fraction above its lowest price of a short window.
//!
//! The watch sees one snapshot of every symbol's last price per check, so
//! the window's low is the lowest snapshot in it, not the lowest trade.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::domain::market::Ms;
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

/// A symbol whose price jumped at `ts` over the window's `low`: it opens at
/// the first snapshot at or after `due`. `high` is the highest snapshot of
/// the symbol the watch has seen.
#[derive(Clone, Debug, PartialEq)]
pub struct Trigger {
    pub symbol: String,
    pub ts: Ms,
    pub due: Ms,
    pub low: f64,
    pub high: f64,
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
}

impl SpikeWatch {
    /// Takes one snapshot at `now` and returns the symbols that rose to the
    /// trigger level in it: a symbol counts again only after one snapshot
    /// below the level. Nothing triggers until the watch has seen a whole
    /// window, so its low is never read on a partial one.
    pub fn observe(
        &mut self,
        spec: &SpikeEntry,
        now: Ms,
        tickers: &BTreeMap<String, Ticker>,
    ) -> Vec<Trigger> {
        let span = Ms::from(spec.window_seconds) * 1000;
        let first = *self.first.get_or_insert(now);
        self.since = now - span;
        let full = now - first >= span;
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
            let low = q.iter().map(|&(_, p)| p).fold(f64::INFINITY, f64::min);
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
                    due: now + Ms::from(spec.delay_seconds) * 1000,
                    low,
                    high,
                });
            }
        }
        // A symbol gone from the snapshots leaves the window.
        let since = self.since;
        self.window
            .retain(|_, q| q.back().is_some_and(|&(ts, _)| ts > since));
        self.above.retain(|s| self.window.contains_key(s));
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

/// Why a jump on a symbol is not taken: the first rule of the spec it
/// fails, in the order the spec lists them.
pub fn refusal(
    spec: &SpikeEntry,
    t: &Ticker,
    seen_high: f64,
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
        assert_eq!(refusal(&s, &t(2.0, 0.0), 2.0, Some(&facts)), None);
        assert_eq!(
            refusal(&s, &t(2.0, -0.2), 2.0, Some(&facts)),
            Some("change_24h")
        );
        assert_eq!(
            refusal(&s, &t(3.0, 0.0), 3.0, Some(&facts)),
            Some("below_ath")
        );
        // A higher price seen live raises the all-time high.
        assert_eq!(refusal(&s, &t(2.5, 0.0), 20.0, Some(&facts)), None);
        assert_eq!(refusal(&s, &t(2.0, 0.0), 2.0, None), Some("below_ath"));
        s.circulating = CirculatingRatio::CircFd;
        assert_eq!(
            refusal(&s, &t(2.0, 0.0), 2.0, Some(&facts)),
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
            refusal(&s, &t(2.0, 0.0), 2.0, Some(&one_way)),
            Some("copy_trading")
        );
        let not_crypto = SymbolFacts {
            crypto: Some(false),
            ..facts
        };
        assert_eq!(
            refusal(&s, &t(2.0, 0.0), 2.0, Some(&not_crypto)),
            Some("crypto")
        );
    }
}
