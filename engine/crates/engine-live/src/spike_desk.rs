//! `entry.spike`'s signals, for paper and real accounts alike: the
//! whole-market watch, the run-up lows, the jumps waiting for their delay,
//! the bot's symbol table, and the log of what it saw. Which jumps open, and
//! how, is the trader's.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::domain::market::{MINUTE_MS, Ms};
use engine_core::domain::spike::{
    OiSource, RunupLows, SpikeWatch, SqueezeMarks, SqueezeRead, SymbolFacts, Ticker, Trigger,
    TurnoverTable, oi_buildup_refusal, refusal, squeeze_flagged, turnover_refusal,
};
use engine_core::domain::strategy::{SpikeEntry, SqueezeIndex};

/// One line of a spike bot's log: a jump (`trigger`), with its prices, 24h
/// change, the symbol table's `ath`, `circ_ratio` and `circ_fd`, the coin's
/// turnover and the turnover table's day (also without `min_turnover_14d`),
/// the index discounts and open-interest rises (also without `squeeze_guard`), and why it was refused (the
/// first rule failed, `held`, `pending`, `squeeze` or `oi_buildup`), or a
/// jump whose delay ran out (`due`), with whether it opened. Under `squeeze_guard.release`,
/// also a flagged jump held back (`defer`), its release (`release`) or the
/// end of its wait (`expire`, with no quote). Bid and ask are the ticker's
/// best.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct SpikeEvent {
    pub ts: Ms,
    pub symbol: String,
    pub kind: &'static str,
    pub price: f64,
    pub bid: Option<f64>,
    pub ask: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub high: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_24h: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ath: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub circ_ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub circ_fd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opened: Option<bool>,
    /// `stop`: the resting stop's trigger the snapshot reached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<f64>,
    /// Under `max_runup`, at `trigger`, `due` and `release`: the symbol's low over its
    /// span before the trigger's minute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runup_low: Option<f64>,
    /// `trigger` and `release` under `max_runup`: whether that low took the
    /// symbol's hour bars (`false`: only the snapshots since the start; the
    /// hour bars are read before the trigger comes due, and `due` judges it
    /// again; a release without them is dropped as `runup_unknown`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runup_hours: Option<bool>,
    /// `trigger`: always there, with a null for what is unknown.
    #[serde(flatten)]
    pub turnover: Option<TurnoverRead>,
    /// `trigger` and `defer`: price over the index last seen before the trigger's
    /// minute, - 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_discount: Option<f64>,
    /// `trigger` and `release`: price over the snapshot's own index, - 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_discount_now: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oi_rise_30m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oi_rise_240m: Option<f64>,
    /// `trigger`, judged by no rule: the snapshot's open interest over that
    /// of one 285 to 315 seconds before it, - 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oi_rise_5m_now: Option<f64>,
    /// Where each open-interest boundary of the rises came from: the bot's
    /// snapshots or the exchange's history. Written under `squeeze_guard` or
    /// `max_oi_rise_240m`.
    #[serde(skip_serializing_if = "OiSource::is_empty")]
    pub oi_source: OiSource,
    /// Under `squeeze_guard`. `trigger`: whether the guard flags the jump
    /// (it is then refused as `squeeze` unless an earlier rule refused it).
    /// `due`, for a jump whose rises lacked a boundary at the trigger:
    /// whether the guard flags it on the boundaries read since from the
    /// history.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub squeeze_flagged: Option<bool>,
    /// On every line with `squeeze_flagged`: the guard's `index`, which says
    /// whether it judges the trigger's `index_discount` (`before_minute`) or
    /// `index_discount_now` (`snapshot`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub squeeze_index: Option<SqueezeIndex>,
    /// `defer`, `release` and `expire`: the deferred trigger's time and
    /// price; `release` and `expire`, the hours since it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferred_ts: Option<Ms>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferred_price: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_hours: Option<f64>,
    /// `release`: the settlement that released it, its rate, how long after
    /// it the bot saw it, the price over the deferred price - 1, and whether
    /// the settlement fell before this run's start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settlement_ts: Option<Ms>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub funding_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lag_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since_deferred: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub late: Option<bool>,
    /// `release`: the positions held before it opened.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub positions: Option<usize>,
}

/// What the turnover table loaded at a trigger says of its coin.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct TurnoverRead {
    pub turnover_14d: Option<f64>,
    /// The table's day.
    pub turnover_asof: Option<String>,
}

/// A jump `squeeze_guard` flagged that every other rule let through: its
/// symbol, trigger time and price, and the guard's read.
#[derive(Clone, Debug, PartialEq)]
pub struct Flagged {
    pub symbol: String,
    pub ts: Ms,
    pub price: f64,
    pub read: SqueezeRead,
}

/// A jump whose delay ran out at this snapshot, on a listed symbol:
/// `refused` by `max_runup` judged again (`runup`), by `min_turnover_14d` on
/// the table loaded at this snapshot (`turnover`), by `squeeze_guard`
/// on the open-interest boundaries the history filled in (`squeeze`), or by
/// `max_oi_rise_240m` on those boundaries (`oi_buildup`).
#[derive(Clone, Debug, PartialEq)]
pub struct Due {
    pub symbol: String,
    pub runup_low: Option<f64>,
    pub refused: Option<&'static str>,
    /// The trigger's read with the open-interest boundaries filled since,
    /// and under `squeeze_guard` whether the guard flags it; set only when
    /// the trigger's lacked a boundary.
    pub squeeze: Option<(SqueezeRead, Option<bool>)>,
    /// The guard's `index`, set with `squeeze` under `squeeze_guard`.
    pub squeeze_index: Option<SqueezeIndex>,
}

#[derive(Debug, Default)]
pub struct SpikeDesk {
    pub watch: SpikeWatch,
    /// `entry.spike.max_runup`'s lows.
    pub runup: RunupLows,
    pub pending: Vec<Trigger>,
    pub facts: BTreeMap<String, SymbolFacts>,
    /// The last turnover table loaded.
    pub turnover: Option<TurnoverTable>,
    /// The index before the minute and the open interest behind the
    /// discounts and rises, kept with or without `squeeze_guard` so the log
    /// has them.
    pub squeeze: SqueezeMarks,
    /// Under `squeeze_guard` or `max_oi_rise_240m`, the read of each pending
    /// jump whose rises lacked an open-interest boundary, and whether the
    /// history was asked for it.
    pub squeeze_missing: BTreeMap<String, (SqueezeRead, bool)>,
    /// Under `squeeze_guard.release`, the jumps the guard refused since the
    /// caller last took them.
    pub flagged: Vec<Flagged>,
    /// What the watch saw and did, for the caller to keep and clear.
    pub log: Vec<SpikeEvent>,
}

impl SpikeDesk {
    /// A coin's median daily turnover in the table loaded.
    pub fn t14(&self, symbol: &str) -> Option<f64> {
        self.turnover.as_ref()?.t14(symbol)
    }

    /// One whole-market snapshot of the `listed` symbols at `now`: logs each
    /// jump, refused (`held` for a symbol in `held`) or waiting for its
    /// delay, and returns the jumps due now.
    pub fn snapshot(
        &mut self,
        spec: &SpikeEntry,
        listed: &BTreeMap<String, Ticker>,
        held: &BTreeSet<String>,
        now: Ms,
        mark: Ms,
    ) -> Vec<Due> {
        let minute = now.div_euclid(MINUTE_MS) * MINUTE_MS;
        if let Some(r) = spec.max_runup {
            self.runup.roll(now, r.span());
            for (s, t) in listed {
                self.runup.add(s, minute, t.price);
            }
        }
        self.squeeze.observe(now, listed);
        let release = spec.squeeze_guard.is_some_and(|g| g.release.is_some());
        for t in self.watch.observe(spec, now, mark, listed) {
            let tk = listed[&t.symbol];
            let runup_low = spec
                .max_runup
                .and_then(|r| self.runup.low_before(&t.symbol, minute, r.span()));
            let sq: SqueezeRead = self.squeeze.read(&t.symbol, now, &tk);
            let flagged = spec.squeeze_guard.map(|g| squeeze_flagged(&g, &sq));
            let refused = if held.contains(&t.symbol) {
                Some("held")
            } else if self.pending.iter().any(|p| p.symbol == t.symbol) {
                Some("pending")
            } else {
                refusal(
                    spec,
                    &tk,
                    t.high,
                    runup_low,
                    self.facts.get(&t.symbol),
                    self.t14(&t.symbol),
                )
                .or(flagged.and_then(|f| f.then_some("squeeze")))
                .or_else(|| oi_buildup_refusal(spec, sq.oi_rise_240m))
            };
            let f = self.facts.get(&t.symbol);
            if refused == Some("squeeze") && release {
                self.flagged.push(Flagged {
                    symbol: t.symbol.clone(),
                    ts: now,
                    price: tk.price,
                    read: sq,
                });
            }
            self.log.push(SpikeEvent {
                ts: now,
                symbol: t.symbol.clone(),
                kind: "trigger",
                price: tk.price,
                bid: tk.bid,
                ask: tk.ask,
                low: Some(t.low),
                high: Some(t.high),
                change_24h: Some(tk.change_24h),
                ath: f.and_then(|f| f.ath),
                circ_ratio: f.and_then(|f| f.circ_ratio),
                circ_fd: f.and_then(|f| f.circ_fd),
                refused,
                runup_low,
                runup_hours: spec.max_runup.map(|_| self.runup.has_hours(&t.symbol)),
                turnover: Some(TurnoverRead {
                    turnover_14d: self.t14(&t.symbol),
                    turnover_asof: self.turnover.as_ref().map(|x| x.asof.clone()),
                }),
                index_discount: sq.discount,
                index_discount_now: sq.discount_now,
                oi_rise_30m: sq.oi_rise_30m,
                oi_rise_240m: sq.oi_rise_240m,
                oi_rise_5m_now: sq.oi_rise_5m_now,
                oi_source: if spec.judges_oi_rises() {
                    sq.oi_source
                } else {
                    OiSource::default()
                },
                squeeze_flagged: flagged,
                squeeze_index: spec.squeeze_guard.map(|g| g.index),
                ..SpikeEvent::default()
            });
            if refused.is_none() {
                if spec.judges_oi_rises() && !self.squeeze.missing_oi(&t.symbol, t.ts).is_empty() {
                    self.squeeze_missing.insert(t.symbol.clone(), (sq, false));
                }
                self.pending.push(Trigger { runup_low, ..t });
            }
        }
        let (due, wait): (Vec<Trigger>, Vec<Trigger>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|t| t.due <= mark);
        self.pending = wait;
        let pending_due = due.clone();
        let due: Vec<(Trigger, Option<_>)> = due
            .into_iter()
            .map(|t| {
                let missing = self.squeeze_missing.remove(&t.symbol).map(|(r, _)| r);
                let sq = missing.map(|mut r| {
                    (r.oi_rise_30m, r.oi_rise_240m, r.oi_source) =
                        self.squeeze.oi_rises_at(&t.symbol, t.ts);
                    (r, spec.squeeze_guard.map(|g| squeeze_flagged(&g, &r)))
                });
                (t, sq)
            })
            .collect();
        let due: Vec<Due> = due
            .into_iter()
            .filter(|(t, _)| listed.contains_key(&t.symbol))
            .map(|(t, squeeze)| {
                let squeeze_index = squeeze.and(spec.squeeze_guard).map(|g| g.index);
                // The table may have been reloaded since the trigger.
                let refused = turnover_refusal(spec, self.t14(&t.symbol))
                    .or(squeeze
                        .is_some_and(|s| s.1 == Some(true))
                        .then_some("squeeze"))
                    .or_else(|| squeeze.and_then(|s| oi_buildup_refusal(spec, s.0.oi_rise_240m)));
                // `max_runup` again, with what arrived since the trigger
                // (the hour bars of a symbol that had none); the trigger's
                // own low stands for minutes a roll since has folded into an
                // hour still partly after the trigger's minute.
                let Some(r) = spec.max_runup else {
                    return Due {
                        symbol: t.symbol,
                        runup_low: None,
                        refused,
                        squeeze,
                        squeeze_index,
                    };
                };
                let minute = t.ts.div_euclid(MINUTE_MS) * MINUTE_MS;
                let low = self
                    .runup
                    .low_before(&t.symbol, minute, r.span())
                    .into_iter()
                    .chain(t.runup_low)
                    .reduce(f64::min);
                Due {
                    refused: low
                        .is_some_and(|l| t.price / l - 1.0 >= r.limit)
                        .then_some("runup")
                        .or(refused),
                    symbol: t.symbol,
                    runup_low: low,
                    squeeze,
                    squeeze_index,
                }
            })
            .collect();
        if release {
            let at: BTreeMap<&str, &Trigger> =
                pending_due.iter().map(|t| (t.symbol.as_str(), t)).collect();
            for d in due.iter().filter(|d| d.refused == Some("squeeze")) {
                if let (Some(t), Some((read, _))) = (at.get(d.symbol.as_str()), d.squeeze) {
                    self.flagged.push(Flagged {
                        symbol: d.symbol.clone(),
                        ts: t.ts,
                        price: t.price,
                        read,
                    });
                }
            }
        }
        due
    }

    /// The pending jumps whose rises lack an open-interest boundary and
    /// have not had the history asked yet, with the boundaries missing;
    /// each is marked asked.
    pub fn ask_oi_history(&mut self) -> Vec<(String, Vec<Ms>)> {
        let mut out = Vec::new();
        for t in &self.pending {
            if let Some(e) = self.squeeze_missing.get_mut(&t.symbol).filter(|e| !e.1) {
                e.1 = true;
                let missing = self.squeeze.missing_oi(&t.symbol, t.ts);
                if !missing.is_empty() {
                    out.push((t.symbol.clone(), missing));
                }
            }
        }
        out
    }

    /// Marks `symbol`'s history read as not asked, for the next round.
    pub fn unask_oi_history(&mut self, symbol: &str) {
        if let Some(e) = self.squeeze_missing.get_mut(symbol) {
            e.1 = false;
        }
    }

    /// Logs the `due` jumps at `now`, each with whether it opened.
    pub fn log_due(
        &mut self,
        due: &[Due],
        listed: &BTreeMap<String, Ticker>,
        opened: &dyn Fn(&str) -> bool,
        now: Ms,
    ) {
        for d in due {
            let tk = listed[&d.symbol];
            let sq = d.squeeze.map(|s| s.0).unwrap_or_default();
            self.log.push(SpikeEvent {
                ts: now,
                symbol: d.symbol.clone(),
                kind: "due",
                price: tk.price,
                bid: tk.bid,
                ask: tk.ask,
                refused: d.refused,
                opened: Some(opened(&d.symbol)),
                runup_low: d.runup_low,
                oi_rise_30m: sq.oi_rise_30m,
                oi_rise_240m: sq.oi_rise_240m,
                oi_source: sq.oi_source,
                squeeze_flagged: d.squeeze.and_then(|s| s.1),
                squeeze_index: d.squeeze_index,
                ..SpikeEvent::default()
            });
        }
    }
}
