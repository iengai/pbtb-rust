//! `entry.spike` from a trigger file (`docs/FIRST_PASSAGE.md` section 9):
//! the watch's jumps come as rows, and the backtest applies the shared
//! filter (`refusal`) and entry function (`spike_entries`) to them.

use std::collections::BTreeMap;

use engine_core::domain::account::Account;
use engine_core::domain::market::{Candle, HOUR_MS, MINUTE_MS, Ms};
use engine_core::domain::order::Order;
use engine_core::domain::spike::{SymbolFacts, Ticker, refusal};
use serde::{Deserialize, Serialize};

use crate::Sim;

/// One jump of the generator's watch, with the facts known at `ts` and
/// the price at its due time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TriggerRow {
    pub ts: Ms,
    pub symbol: String,
    pub price: f64,
    /// None: unknown, which fails `min_change_24h`.
    #[serde(default)]
    pub change_24h: Option<f64>,
    #[serde(default)]
    pub facts: SymbolFacts,
    pub due_ts: Ms,
    pub due_price: f64,
}

/// The entries `spike_entries` takes for the `due` symbols with the given
/// account, prices and time.
pub type SpikePlan<'a> = dyn Fn(&Account, &BTreeMap<String, f64>, Ms, &[String]) -> Vec<Order> + 'a;

impl Sim<'_> {
    /// Symbols with a trigger inside `[from, until)` or a pending entry
    /// due before `until`: walked so their minutes reach the run-up low and
    /// their entries take resting orders at the close.
    pub(crate) fn trigger_symbols(&self, from: Ms, until: Ms) -> Vec<String> {
        let mut out: Vec<String> = self.triggers[self.trigger_next..]
            .iter()
            .take_while(|r| r.ts < until)
            .filter(|r| r.ts >= from)
            .map(|r| r.symbol.clone())
            .chain(
                self.pending
                    .iter()
                    .filter(|r| r.due_ts < until)
                    .map(|r| r.symbol.clone()),
            )
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Judges the triggers before `until`, each at the start of its own
    /// minute with the account as it stands (in an hour without a minute
    /// walk, all of them with the account at the hour's start): skipped when its symbol is
    /// held or has an accepted trigger due at or after this one's `ts`, else
    /// kept pending unless `refusal` refuses it.
    /// `minutes_of` gives a symbol's 1m candles of the trigger's hour, for
    /// the run-up low; without them that hour is left out and counted.
    pub(crate) fn judge_triggers(
        &mut self,
        until: Ms,
        minutes_of: &dyn Fn(&str) -> Option<Vec<Candle>>,
    ) {
        let Some(spec) = self.cfg.entry.spike.as_ref() else {
            return;
        };
        while let Some(row) = self
            .triggers
            .get(self.trigger_next)
            .filter(|r| r.ts < until)
        {
            let row = row.clone();
            self.trigger_next += 1;
            // As on the live desk, free slots play no part.
            if self.acct.positions.contains_key(&row.symbol)
                || self
                    .pending
                    .iter()
                    .any(|p| p.symbol == row.symbol && p.due_ts >= row.ts)
            {
                continue;
            }
            if spec.min_change_24h.is_some() && row.change_24h.is_none() {
                continue;
            }
            let minute = row.ts.div_euclid(MINUTE_MS) * MINUTE_MS;
            let runup_low = spec.max_runup.and_then(|r| {
                let since = minute - r.span();
                let hour = minute.div_euclid(HOUR_MS) * HOUR_MS;
                let hours = self.bars.get(&row.symbol).map_or(&[][..], Vec::as_slice);
                let lo = hours.partition_point(|b| b.ts < since);
                let hi = hours.partition_point(|b| b.ts + HOUR_MS <= minute);
                let mut low = hours[lo..hi.max(lo)].iter().map(|b| b.low).reduce(f64::min);
                if minute > hour {
                    match minutes_of(&row.symbol) {
                        Some(ms) => {
                            for m in ms
                                .iter()
                                .filter(|m| m.ts >= hour.max(since) && m.ts < minute)
                            {
                                low = Some(low.map_or(m.low, |l: f64| l.min(m.low)));
                            }
                        }
                        None => self.report.runup_checks_without_minutes += 1,
                    }
                }
                low
            });
            let ticker = Ticker {
                price: row.price,
                change_24h: row.change_24h.unwrap_or(0.0),
                bid: None,
                ask: None,
            };
            if refusal(spec, &ticker, row.price, runup_low, Some(&row.facts)).is_none() {
                self.pending.push(row);
            }
        }
    }

    /// Opens the pending entries due before `until` whose symbol `here`
    /// accepts, in (`due_ts`, `ts`, symbol) order, at their due price as
    /// taker with slippage and the first-leg jitter keyed by the trigger's
    /// time; returns the symbols opened. The others stay pending. A trigger
    /// whose symbol has no 1h bar in its due hour, or no bars at all, is
    /// dropped and counted. `prices` are the latest prices, which
    /// value the account; each due symbol is priced and sized at its
    /// `due_price`.
    pub(crate) fn execute_due(
        &mut self,
        until: Ms,
        prices: &BTreeMap<String, f64>,
        spike: &SpikePlan,
        here: &dyn Fn(&str) -> bool,
    ) -> Vec<String> {
        let (mut due, wait): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|r| r.due_ts < until && here(&r.symbol));
        self.pending = wait;
        due.sort_by(|a, b| (a.due_ts, a.ts, &a.symbol).cmp(&(b.due_ts, b.ts, &b.symbol)));
        let mut opened = Vec::new();
        // One decision per due time, so slots and caps see earlier fills.
        let mut i = 0;
        while i < due.len() {
            let at = due[i].due_ts;
            let group: Vec<TriggerRow> = due[i..]
                .iter()
                .take_while(|r| r.due_ts == at)
                .cloned()
                .collect();
            i += group.len();
            let mut listed = Vec::new();
            for r in &group {
                let hour = r.due_ts.div_euclid(HOUR_MS) * HOUR_MS;
                match self.bars.get(&r.symbol) {
                    Some(b) if b.binary_search_by_key(&hour, |c| c.ts).is_ok() => listed.push(r),
                    _ => self.report.dropped_triggers += 1,
                }
            }
            if listed.is_empty() {
                continue;
            }
            let mut px = prices.clone();
            for r in &listed {
                px.insert(r.symbol.clone(), r.due_price);
            }
            let symbols: Vec<String> = listed.iter().map(|r| r.symbol.clone()).collect();
            for o in spike(&self.acct, &px, at, &symbols) {
                if !self.allowed(&o) {
                    continue;
                }
                let Some(r) = listed.iter().find(|r| r.symbol == o.symbol) else {
                    continue;
                };
                let fill_px = self.slipped(o.order_side, r.due_price);
                let fill_px = self.first_leg(&o, r.ts, fill_px);
                if self.opening_too_small(&o, fill_px)
                    || !self.margin_covers(&o.symbol, o.qty, fill_px)
                {
                    continue;
                }
                self.fill(&o, o.qty, fill_px, self.p.taker_fee, at);
                // Its exits are placed at `due_price` (9.7).
                self.last_px.insert(o.symbol.clone(), r.due_price);
                opened.push(o.symbol.clone());
            }
        }
        opened
    }
}
