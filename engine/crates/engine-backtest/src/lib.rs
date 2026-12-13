//! Hour-by-hour backtester over engine-core's `decide`.
//!
//! Each hour `t`: decide on bars closed by `t`; market orders fill at the
//! open of bar `t`; resting orders are matched against bar `t`'s range; the
//! bar then feeds the indicators. Within one bar the matcher assumes the
//! adverse path first (adds and stops before take-profits), and a symbol that
//! filled an adverse order in a bar does not also take profit in it.

use std::collections::BTreeMap;

use engine_core::account::{Account, Execution};
use engine_core::decide::{DecisionInput, Order, OrderKind, Plan, Reason, decide};
use engine_core::features::FeatureStore;
use engine_core::market::{Candle, HOUR_MS, Instrument, Ms, OrderSide, Side};
use engine_core::ports::Fill;
use engine_core::strategy::StrategyConfig;
use serde::{Deserialize, Serialize};

/// Hourly bars per symbol, sorted by `ts`, including history before `start_ms`
/// for indicator warm-up.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BacktestData {
    pub instruments: Vec<Instrument>,
    pub bars: BTreeMap<String, Vec<Candle>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimParams {
    pub start_ms: Ms,
    pub end_ms: Ms,
    pub starting_balance: f64,
    #[serde(default = "default_maker_fee")]
    pub maker_fee: f64,
    #[serde(default = "default_taker_fee")]
    pub taker_fee: f64,
    /// Adverse price impact on market and stop fills, as a fraction.
    #[serde(default)]
    pub slippage: f64,
    /// Opening orders below this notional are skipped.
    #[serde(default)]
    pub min_notional: f64,
    /// A held symbol with no bar for this long is closed at its last price.
    #[serde(default = "default_stale_hours")]
    pub stale_close_hours: f64,
}

fn default_maker_fee() -> f64 {
    0.0002
}

fn default_taker_fee() -> f64 {
    0.00055
}

fn default_stale_hours() -> f64 {
    24.0
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub strategy: String,
    pub final_equity: f64,
    pub multiple: f64,
    /// Largest peak-to-trough fall of hourly closing equity.
    pub max_drawdown: f64,
    /// Largest fall from the running peak with every position at its bar's adverse extreme.
    pub worst_intrabar_drawdown: f64,
    pub liquidated_at: Option<Ms>,
    pub positions_opened: u64,
    pub positions_closed: u64,
    pub winning_closes: u64,
    pub losing_closes: u64,
    /// Positions closed because their symbol stopped printing bars.
    pub stale_closes: u64,
    pub fees: f64,
    pub fills: Vec<Fill>,
    /// Hourly closing equity.
    pub equity: Vec<(Ms, f64)>,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum BacktestError {
    #[error("start_ms must be before end_ms")]
    EmptyRange,
    #[error("starting_balance must be > 0")]
    NoBalance,
    #[error("bars for {0} are not sorted by ts")]
    Unsorted(String),
}

struct Sim<'a> {
    p: &'a SimParams,
    acct: Account,
    report: Report,
    /// Realized PnL of the position currently open per symbol.
    open_pnl: BTreeMap<String, f64>,
}

pub fn run(
    cfg: &StrategyConfig,
    data: &BacktestData,
    p: &SimParams,
) -> Result<Report, BacktestError> {
    if p.start_ms >= p.end_ms {
        return Err(BacktestError::EmptyRange);
    }
    if p.starting_balance <= 0.0 {
        return Err(BacktestError::NoBalance);
    }
    for (s, bars) in &data.bars {
        if bars.windows(2).any(|w| w[0].ts >= w[1].ts) {
            return Err(BacktestError::Unsorted(s.clone()));
        }
    }
    let mut features = FeatureStore::new(&cfg.features);
    let mut cursor: BTreeMap<&str, usize> = BTreeMap::new();
    let mut prices: BTreeMap<String, f64> = BTreeMap::new();
    let mut last_bar_ts: BTreeMap<&str, Ms> = BTreeMap::new();
    let start = p.start_ms.div_euclid(HOUR_MS) * HOUR_MS;

    // Warm-up: every bar that closes by `start`.
    for (s, bars) in &data.bars {
        let n = bars.partition_point(|b| b.ts + HOUR_MS <= start);
        for b in &bars[..n] {
            features.on_bar(s, b);
        }
        if n > 0 {
            prices.insert(s.clone(), bars[n - 1].close);
            last_bar_ts.insert(s, bars[n - 1].ts);
        }
        cursor.insert(s, n);
    }

    let mut sim = Sim {
        p,
        acct: Account::new(p.starting_balance),
        report: Report {
            strategy: cfg.name.clone(),
            ..Report::default()
        },
        open_pnl: BTreeMap::new(),
    };
    let mut peak = p.starting_balance;
    let mut t = start;
    while t < p.end_ms {
        let bar_at = |s: &str| -> Option<Candle> {
            let i = *cursor.get(s)?;
            data.bars.get(s)?.get(i).filter(|b| b.ts == t).copied()
        };

        sim.close_stale(t, &prices, &last_bar_ts);
        // A symbol without the bar that closed at `t` (delisted or gapped)
        // cannot be entered this hour; held ones stay so they keep exits.
        let live: BTreeMap<String, f64> = prices
            .iter()
            .filter(|(s, _)| {
                last_bar_ts.get(s.as_str()) == Some(&(t - HOUR_MS))
                    || sim.acct.positions.contains_key(s.as_str())
            })
            .map(|(s, &px)| (s.clone(), px))
            .collect();
        let plan = decide(
            cfg,
            &DecisionInput {
                now: t,
                instruments: &data.instruments,
                prices: &live,
                features: &features,
                account: &sim.acct,
            },
        );
        let open_of = |s: &str| bar_at(s).map(|b| b.open).or_else(|| prices.get(s).copied());
        let has_bar = |s: &str| bar_at(s).is_some();
        sim.execute_market(&plan, t, &open_of, &has_bar);
        // A live runner re-plans as soon as market orders fill, so positions
        // opened this hour get their take-profit and next add for this bar.
        // Forced closes from the re-plan execute at the open; new entries wait
        // for the next hour.
        let plan = if plan.market.is_empty() {
            plan
        } else {
            let opens: BTreeMap<String, f64> = live
                .keys()
                .filter_map(|s| open_of(s).map(|o| (s.clone(), o)))
                .collect();
            let mut replan = decide(
                cfg,
                &DecisionInput {
                    now: t,
                    instruments: &data.instruments,
                    prices: &opens,
                    features: &features,
                    account: &sim.acct,
                },
            );
            replan.market.retain(|o| o.reduce_only);
            sim.execute_market(&replan, t, &open_of, &has_bar);
            replan
        };
        sim.match_resting(&plan, t, &bar_at);

        // Worst case inside the bar, then the bar closes.
        let mut worst = sim.acct.balance;
        for (s, pos) in &mut sim.acct.positions {
            let px = match bar_at(s) {
                Some(b) => {
                    pos.observe(b.high, b.low);
                    match pos.side {
                        Side::Long => b.low,
                        Side::Short => b.high,
                    }
                }
                None => prices.get(s).copied().unwrap_or(pos.avg_price),
            };
            worst += pos.unrealized(px);
        }
        peak = peak.max(sim.acct.equity(|s| prices.get(s).copied()));
        let dd = if peak > 0.0 { 1.0 - worst / peak } else { 1.0 };
        sim.report.worst_intrabar_drawdown = sim.report.worst_intrabar_drawdown.max(dd);
        if worst <= 0.0 {
            sim.report.liquidated_at = Some(t);
            sim.report.equity.push((t + HOUR_MS, 0.0));
            break;
        }

        for (s, bars) in &data.bars {
            let Some(i) = cursor.get_mut(s.as_str()) else {
                continue;
            };
            if let Some(b) = bars.get(*i).filter(|b| b.ts == t) {
                features.on_bar(s, b);
                prices.insert(s.clone(), b.close);
                last_bar_ts.insert(s, b.ts);
                *i += 1;
            }
        }
        let eq = sim.acct.equity(|s| prices.get(s).copied());
        peak = peak.max(eq);
        sim.report.equity.push((t + HOUR_MS, eq));
        t += HOUR_MS;
    }

    let mut r = sim.report;
    r.final_equity = r.equity.last().map_or(p.starting_balance, |e| e.1);
    r.multiple = r.final_equity / p.starting_balance;
    let mut hi = p.starting_balance;
    for &(_, e) in &r.equity {
        hi = hi.max(e);
        if hi > 0.0 {
            r.max_drawdown = r.max_drawdown.max(1.0 - e / hi);
        }
    }
    Ok(r)
}

impl Sim<'_> {
    fn fill(&mut self, o: &Order, qty: f64, price: f64, fee_rate: f64, ts: Ms) {
        let fee = qty * price * fee_rate;
        let effect = self.acct.apply_fill(
            &o.symbol,
            &Execution {
                side: o.side,
                order_side: o.order_side,
                qty,
                price,
                fee,
                ts,
            },
        );
        self.report.fees += fee;
        let pnl = self.open_pnl.entry(o.symbol.clone()).or_default();
        *pnl += effect.realized - fee;
        if effect.opened {
            self.report.positions_opened += 1;
        }
        if effect.closed {
            let total = self.open_pnl.remove(&o.symbol).unwrap_or(0.0);
            self.report.positions_closed += 1;
            if total >= 0.0 {
                self.report.winning_closes += 1;
            } else {
                self.report.losing_closes += 1;
            }
        }
        self.report.fills.push(Fill {
            ts,
            symbol: o.symbol.clone(),
            side: o.side,
            order_side: o.order_side,
            qty,
            price,
            fee,
            reason: o.reason,
        });
    }

    fn slipped(&self, order_side: OrderSide, price: f64) -> f64 {
        match order_side {
            OrderSide::Buy => price * (1.0 + self.p.slippage),
            OrderSide::Sell => price * (1.0 - self.p.slippage),
        }
    }

    fn opening_too_small(&self, o: &Order, price: f64) -> bool {
        !o.reduce_only && o.qty * price < self.p.min_notional
    }

    fn execute_market(
        &mut self,
        plan: &Plan,
        t: Ms,
        open_of: &dyn Fn(&str) -> Option<f64>,
        has_bar: &dyn Fn(&str) -> bool,
    ) {
        for o in &plan.market {
            let Some(open) = open_of(&o.symbol) else {
                continue;
            };
            if !o.reduce_only && !has_bar(&o.symbol) {
                continue;
            }
            if self.opening_too_small(o, open) {
                continue;
            }
            let qty = self.order_qty(o);
            if qty <= 0.0 {
                continue;
            }
            let px = self.slipped(o.order_side, open);
            self.fill(o, qty, px, self.p.taker_fee, t);
        }
    }

    /// Reduce-only orders never exceed the position they reduce.
    fn order_qty(&self, o: &Order) -> f64 {
        if o.reduce_only {
            self.acct
                .positions
                .get(&o.symbol)
                .map_or(0.0, |p| p.qty.min(o.qty))
        } else {
            o.qty
        }
    }

    fn match_resting(&mut self, plan: &Plan, t: Ms, bar_at: &dyn Fn(&str) -> Option<Candle>) {
        let mut by_symbol: BTreeMap<&str, Vec<&Order>> = BTreeMap::new();
        for o in &plan.resting {
            by_symbol.entry(o.symbol.as_str()).or_default().push(o);
        }
        for (symbol, orders) in by_symbol {
            let Some(bar) = bar_at(symbol) else { continue };
            let Some(side) = self.acct.positions.get(symbol).map(|p| p.side) else {
                continue;
            };
            // Adverse orders in the order price reaches them.
            let mut adverse: Vec<(&Order, f64)> = orders
                .iter()
                .filter_map(|o| match (o.kind, o.reason) {
                    (OrderKind::Limit { price }, Reason::Add) => Some((*o, price)),
                    (OrderKind::Stop { trigger }, _) => Some((*o, trigger)),
                    _ => None,
                })
                .collect();
            adverse.sort_by(|a, b| {
                let da = -side.sign() * (a.1 - bar.open);
                let db = -side.sign() * (b.1 - bar.open);
                da.total_cmp(&db)
            });
            let mut adverse_filled = false;
            for (o, level) in adverse {
                let reached = match side {
                    Side::Long => bar.low <= level,
                    Side::Short => bar.high >= level,
                };
                if !reached || !self.acct.positions.contains_key(symbol) {
                    continue;
                }
                // A gap through the level fills at the open.
                let gapped = match side {
                    Side::Long => bar.open < level,
                    Side::Short => bar.open > level,
                };
                let at = if gapped { bar.open } else { level };
                match o.kind {
                    OrderKind::Stop { .. } => {
                        let qty = self.acct.positions.get(symbol).map_or(0.0, |p| p.qty);
                        let px = self.slipped(o.order_side, at);
                        self.fill(o, qty, px, self.p.taker_fee, t);
                    }
                    _ => {
                        if self.opening_too_small(o, at) {
                            continue;
                        }
                        self.fill(o, o.qty, at, self.p.maker_fee, t);
                    }
                }
                adverse_filled = true;
            }
            if adverse_filled {
                continue;
            }
            for o in orders {
                let OrderKind::Limit { price } = o.kind else {
                    continue;
                };
                if o.reason != Reason::TakeProfit {
                    continue;
                }
                let reached = match side {
                    Side::Long => bar.high >= price,
                    Side::Short => bar.low <= price,
                };
                let qty = self.order_qty(o);
                if reached && qty > 0.0 {
                    let gapped = match side {
                        Side::Long => bar.open > price,
                        Side::Short => bar.open < price,
                    };
                    self.fill(
                        o,
                        qty,
                        if gapped { bar.open } else { price },
                        self.p.maker_fee,
                        t,
                    );
                }
            }
        }
    }

    fn close_stale(
        &mut self,
        t: Ms,
        prices: &BTreeMap<String, f64>,
        last_bar_ts: &BTreeMap<&str, Ms>,
    ) {
        let limit = (self.p.stale_close_hours * HOUR_MS as f64) as Ms;
        let stale: Vec<String> = self
            .acct
            .positions
            .keys()
            .filter(|s| {
                last_bar_ts
                    .get(s.as_str())
                    .is_none_or(|&ts| t - (ts + HOUR_MS) >= limit)
            })
            .cloned()
            .collect();
        for s in stale {
            let Some(pos) = self.acct.positions.get(&s).cloned() else {
                continue;
            };
            let px = prices.get(&s).copied().unwrap_or(pos.avg_price);
            let o = Order {
                symbol: s.clone(),
                side: pos.side,
                order_side: pos.side.closing(),
                qty: pos.qty,
                kind: OrderKind::Market,
                reduce_only: true,
                reason: Reason::RiskClose,
            };
            self.fill(&o, pos.qty, px, self.p.taker_fee, t);
            self.report.stale_closes += 1;
        }
    }
}

const ROW: usize = 6 * 8;

/// Decodes little-endian f64 rows of `[ts, open, high, low, close, turnover]`,
/// the layout of numpy `tobytes()` that the Python bindings pass in.
pub fn decode_bars(raw: &[u8]) -> Result<Vec<Candle>, String> {
    if !raw.len().is_multiple_of(ROW) {
        return Err(format!(
            "{} bytes is not a whole number of 6 x f64 rows",
            raw.len()
        ));
    }
    let f = |row: &[u8], i: usize| {
        let mut b = [0u8; 8];
        b.copy_from_slice(&row[i * 8..i * 8 + 8]);
        f64::from_le_bytes(b)
    };
    Ok(raw
        .as_chunks::<ROW>()
        .0
        .iter()
        .map(|r| Candle {
            ts: f(r, 0) as i64,
            open: f(r, 1),
            high: f(r, 2),
            low: f(r, 3),
            close: f(r, 4),
            turnover: f(r, 5),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_rows_and_rejects_partial_ones() {
        let vals = [3_600_000.0f64, 1.0, 2.0, 0.5, 1.5, 10.0];
        let raw: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        let c = decode_bars(&raw).unwrap();
        assert_eq!(
            c,
            vec![Candle {
                ts: 3_600_000,
                open: 1.0,
                high: 2.0,
                low: 0.5,
                close: 1.5,
                turnover: 10.0
            }]
        );
        assert!(decode_bars(&raw[..47]).is_err());
    }
}
