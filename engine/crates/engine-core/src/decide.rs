//! The decision step: state in, orders out. Pure and deterministic.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::account::{Account, Position};
use crate::features::FeatureStore;
use crate::market::{DAY_MS, HOUR_MS, Instrument, Ms, OrderSide, Side};
use crate::strategy::{LegAnchor, Sizing, StrategyConfig};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OrderKind {
    Market,
    Limit {
        price: f64,
    },
    /// Market order once price trades through `trigger` against the position.
    Stop {
        trigger: f64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Entry,
    Add,
    TakeProfit,
    TrailingExit,
    StopLoss,
    TimeExit,
    RiskClose,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Order {
    pub symbol: String,
    /// The position side this order belongs to.
    pub side: Side,
    pub order_side: OrderSide,
    pub qty: f64,
    pub kind: OrderKind,
    pub reduce_only: bool,
    pub reason: Reason,
}

/// `market` orders execute now; `resting` is the complete set of working
/// orders the strategy wants, replacing whatever was resting before.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub market: Vec<Order>,
    pub resting: Vec<Order>,
}

pub struct DecisionInput<'a> {
    pub now: Ms,
    pub instruments: &'a [Instrument],
    /// Latest price per symbol.
    pub prices: &'a BTreeMap<String, f64>,
    pub features: &'a FeatureStore,
    pub account: &'a Account,
}

impl DecisionInput<'_> {
    fn price(&self, s: &str) -> Option<f64> {
        self.prices.get(s).copied()
    }
}

pub fn decide(cfg: &StrategyConfig, input: &DecisionInput) -> Plan {
    let mut plan = Plan::default();
    let acct = input.account;
    let equity = acct.equity(|s| input.price(s));
    if equity <= 0.0 {
        return plan;
    }
    let mut total_notional = acct.total_notional(|s| input.price(s));

    let mut kept = 0usize;
    for (symbol, pos) in &acct.positions {
        let Some(price) = input.price(symbol) else {
            // No price: keep whatever is resting; nothing new can be priced.
            kept += 1;
            continue;
        };
        if let Some(reason) = forced_exit(cfg, pos, price, equity, input.now) {
            plan.market
                .push(close_order(symbol, pos, OrderKind::Market, reason));
            total_notional -= pos.notional(price);
            continue;
        }
        kept += 1;
        if let Some(tp) = cfg.exit.take_profit {
            let px = pos.side.favourable(pos.avg_price, tp);
            plan.resting.push(close_order(
                symbol,
                pos,
                OrderKind::Limit { price: px },
                Reason::TakeProfit,
            ));
        }
        if let Some(sl) = cfg.exit.stop_loss {
            let trigger = pos.side.adverse(pos.avg_price, sl);
            plan.resting.push(close_order(
                symbol,
                pos,
                OrderKind::Stop { trigger },
                Reason::StopLoss,
            ));
        }
        if let Some(add) = next_add(cfg, symbol, pos, equity, total_notional, price) {
            plan.resting.push(add);
        }
    }

    plan_entries(cfg, input, equity, total_notional, kept, &mut plan);
    plan
}

fn close_order(symbol: &str, pos: &Position, kind: OrderKind, reason: Reason) -> Order {
    Order {
        symbol: symbol.to_string(),
        side: pos.side,
        order_side: pos.side.closing(),
        qty: pos.qty,
        kind,
        reduce_only: true,
        reason,
    }
}

fn forced_exit(
    cfg: &StrategyConfig,
    pos: &Position,
    price: f64,
    equity: f64,
    now: Ms,
) -> Option<Reason> {
    if let Some(h) = cfg.exit.max_hold_hours
        && (now - pos.opened_ms) as f64 >= h * HOUR_MS as f64
    {
        return Some(Reason::TimeExit);
    }
    if let Some(limit) = cfg.risk.max_symbol_loss
        && -pos.unrealized(price) > limit * equity
    {
        return Some(Reason::RiskClose);
    }
    if let Some(t) = &cfg.exit.trailing {
        let run = pos.side.sign() * (pos.best_price / pos.avg_price - 1.0);
        let pullback = -pos.side.sign() * (price / pos.best_price - 1.0);
        if run >= t.threshold && pullback >= t.retracement {
            return Some(Reason::TrailingExit);
        }
    }
    None
}

fn next_add(
    cfg: &StrategyConfig,
    symbol: &str,
    pos: &Position,
    equity: f64,
    total_notional: f64,
    price: f64,
) -> Option<Order> {
    if pos.legs >= cfg.ladder.max_legs {
        return None;
    }
    let leg = cfg.leg(pos.legs as usize - 1)?;
    let anchor = match leg.from {
        LegAnchor::AvgPrice => pos.avg_price,
        LegAnchor::LastFill => pos.last_fill_price,
    };
    let trigger = pos.side.adverse(anchor, leg.distance);
    let qty = pos.last_fill_qty * leg.qty_mult;
    let added = qty * trigger;
    if let Some(cap) = cfg.risk.max_symbol_exposure
        && pos.qty * trigger + added > cap * equity
    {
        return None;
    }
    if let Some(cap) = cfg.risk.max_total_exposure {
        // Other positions at today's price, this one at the trigger.
        if total_notional - pos.notional(price) + pos.qty * trigger + added > cap * equity {
            return None;
        }
    }
    Some(Order {
        symbol: symbol.to_string(),
        side: pos.side,
        order_side: pos.side.opening(),
        qty,
        kind: OrderKind::Limit { price: trigger },
        reduce_only: false,
        reason: Reason::Add,
    })
}

/// Scores every eligible symbol and opens the best ones that pass the entry
/// conditions, within the slot, daily and exposure limits.
fn plan_entries(
    cfg: &StrategyConfig,
    input: &DecisionInput,
    equity: f64,
    mut total_notional: f64,
    held: usize,
    plan: &mut Plan,
) {
    let entry = &cfg.entry;
    let hour = input.now.rem_euclid(DAY_MS) / HOUR_MS;
    if !entry.hours_utc.is_empty() && !entry.hours_utc.iter().any(|&h| h as i64 == hour) {
        return;
    }
    let mut slots = cfg.risk.max_positions.saturating_sub(held);
    if let Some(cap) = entry.max_per_day {
        let today = input
            .account
            .opened_per_day
            .get(&input.now.div_euclid(DAY_MS))
            .copied()
            .unwrap_or(0);
        slots = slots.min(cap.saturating_sub(today) as usize);
    }
    if slots == 0 {
        return;
    }
    let ranked = rank(cfg, input);
    for (symbol, price) in ranked.into_iter().take(entry.top_n) {
        if slots == 0 {
            break;
        }
        let ok = entry.conditions.iter().all(|c| {
            input
                .features
                .value(symbol, &c.feature, price)
                .is_some_and(|v| c.holds(v))
        });
        if !ok {
            continue;
        }
        let notional = match cfg.ladder.initial {
            Sizing::EquityFraction(f) => equity * f,
            Sizing::Quote(q) => q,
        };
        if let Some(cap) = cfg.risk.max_total_exposure
            && total_notional + notional > cap * equity
        {
            break;
        }
        if let Some(cap) = cfg.risk.max_symbol_exposure
            && notional > cap * equity
        {
            continue;
        }
        total_notional += notional;
        slots -= 1;
        plan.market.push(Order {
            symbol: symbol.to_string(),
            side: cfg.side,
            order_side: cfg.side.opening(),
            qty: notional / price,
            kind: OrderKind::Market,
            reduce_only: false,
            reason: Reason::Entry,
        });
    }
}

/// Eligible symbols with their price, best score first. The score of a symbol
/// is the weighted sum of its cross-sectional percentile on each term.
pub fn rank<'a>(cfg: &StrategyConfig, input: &'a DecisionInput) -> Vec<(&'a str, f64)> {
    let u = &cfg.universe;
    let min_age_ms = (u.min_age_days * DAY_MS as f64) as Ms;
    let mut rows: Vec<(&str, f64, Vec<f64>)> = Vec::new();
    for inst in input.instruments {
        let s = inst.symbol.as_str();
        if input.account.positions.contains_key(s)
            || input.now - inst.listed_ms < min_age_ms
            || u.exclude.iter().any(|x| x == s)
            || u.include
                .as_ref()
                .is_some_and(|inc| !inc.iter().any(|x| x == s))
        {
            continue;
        }
        if let Some(&t) = input.account.last_exit_ms.get(s)
            && ((input.now - t) as f64) < cfg.entry.reentry_cooldown_hours * HOUR_MS as f64
        {
            continue;
        }
        let Some(price) = input.price(s) else {
            continue;
        };
        let vals: Option<Vec<f64>> = cfg
            .score
            .terms
            .iter()
            .map(|t| input.features.value(s, &t.feature, price))
            .collect();
        if let Some(vals) = vals {
            rows.push((s, price, vals));
        }
    }
    let n = rows.len();
    let mut score = vec![0.0; n];
    for (k, term) in cfg.score.terms.iter().enumerate() {
        let pct = percentiles(&rows.iter().map(|r| r.2[k]).collect::<Vec<_>>());
        for i in 0..n {
            let p = if term.lower_is_better {
                1.0 - pct[i]
            } else {
                pct[i]
            };
            score[i] += term.weight * p;
        }
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| {
        score[b]
            .total_cmp(&score[a])
            .then_with(|| rows[a].0.cmp(rows[b].0))
    });
    order.into_iter().map(|i| (rows[i].0, rows[i].1)).collect()
}

/// Percentile of each value among all of them, 0 = lowest, 1 = highest; ties share their mean rank.
pub fn percentiles(values: &[f64]) -> Vec<f64> {
    let n = values.len();
    if n <= 1 {
        return vec![1.0; n];
    }
    let mut idx: Vec<usize> = (0..n).collect();
    idx.sort_by(|&a, &b| values[a].total_cmp(&values[b]));
    let mut out = vec![0.0; n];
    let mut i = 0;
    while i < n {
        let mut j = i;
        while j + 1 < n && values[idx[j + 1]] == values[idx[i]] {
            j += 1;
        }
        let mean_rank = (i + j) as f64 / 2.0;
        for &k in &idx[i..=j] {
            out[k] = mean_rank / (n - 1) as f64;
        }
        i = j + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::tests::x;
    use crate::market::Candle;

    fn cfg(entry: serde_json::Value, risk: serde_json::Value) -> StrategyConfig {
        let v = serde_json::json!({
            "version": 1, "name": "t", "side": "short",
            "features": { "ret": { "kind": "return", "hours": 1 } },
            "universe": {},
            "score": { "terms": [ { "feature": "ret", "weight": 1.0 } ] },
            "entry": entry,
            "ladder": { "initial": { "quote": 10.0 }, "max_legs": 1 },
            "exit": {},
            "risk": risk
        });
        StrategyConfig::from_json(&v.to_string()).unwrap()
    }

    /// Symbols S0..Sn priced 0%, 10%, 20%, ... above the close one hour back.
    fn world(
        n: usize,
        cfg: &StrategyConfig,
    ) -> (Vec<Instrument>, BTreeMap<String, f64>, FeatureStore) {
        let mut store = FeatureStore::new(&cfg.features);
        let mut prices = BTreeMap::new();
        let mut inst = Vec::new();
        for i in 0..n {
            let s = format!("S{i}");
            for (ts, close) in [(0, 100.0), (HOUR_MS, 105.0)] {
                store.on_bar(
                    &s,
                    &Candle {
                        ts,
                        open: close,
                        high: close,
                        low: close,
                        close,
                        turnover: 1.0,
                    },
                );
            }
            prices.insert(s.clone(), 100.0 * (1.0 + 0.1 * i as f64));
            inst.push(Instrument {
                symbol: s,
                listed_ms: 0,
            });
        }
        (inst, prices, store)
    }

    fn entries(plan: &Plan) -> Vec<&str> {
        plan.market
            .iter()
            .filter(|o| o.reason == Reason::Entry)
            .map(|o| o.symbol.as_str())
            .collect()
    }

    #[test]
    fn percentiles_share_tied_ranks() {
        assert_eq!(
            percentiles(&[3.0, 1.0, 3.0, 2.0]),
            vec![(2.5) / 3.0, 0.0, 2.5 / 3.0, 1.0 / 3.0]
        );
        assert_eq!(percentiles(&[7.0]), vec![1.0]);
    }

    #[test]
    fn enters_best_scored_within_slots() {
        let c = cfg(
            serde_json::json!({ "top_n": 3 }),
            serde_json::json!({ "max_positions": 2 }),
        );
        let (inst, prices, store) = world(4, &c);
        let acct = Account::new(1000.0);
        let plan = decide(
            &c,
            &DecisionInput {
                now: HOUR_MS,
                instruments: &inst,
                prices: &prices,
                features: &store,
                account: &acct,
            },
        );
        assert_eq!(entries(&plan), vec!["S3", "S2"]);
        assert!((plan.market[0].qty - 10.0 / 130.0).abs() < 1e-12);
    }

    #[test]
    fn conditions_filter_candidates_inside_top_n() {
        let c = cfg(
            serde_json::json!({ "top_n": 2, "conditions": [ { "feature": "ret", "max": 0.25 } ] }),
            serde_json::json!({ "max_positions": 5 }),
        );
        let (inst, prices, store) = world(4, &c);
        let acct = Account::new(1000.0);
        let plan = decide(
            &c,
            &DecisionInput {
                now: HOUR_MS,
                instruments: &inst,
                prices: &prices,
                features: &store,
                account: &acct,
            },
        );
        // Top 2 are S3 (30%) and S2 (20%); only S2 passes.
        assert_eq!(entries(&plan), vec!["S2"]);
    }

    #[test]
    fn schedule_and_daily_cap_gate_entries() {
        let c = cfg(
            serde_json::json!({ "top_n": 4, "hours_utc": [8], "max_per_day": 1 }),
            serde_json::json!({ "max_positions": 5 }),
        );
        let (inst, prices, store) = world(4, &c);
        let mut acct = Account::new(1000.0);
        let at = |h: i64| DecisionInput {
            now: h * HOUR_MS,
            instruments: &inst,
            prices: &prices,
            features: &store,
            account: &acct,
        };
        assert!(entries(&decide(&c, &at(7))).is_empty());
        assert_eq!(entries(&decide(&c, &at(8))), vec!["S3"]);
        acct.opened_per_day.insert(0, 1);
        let at8 = DecisionInput {
            now: 8 * HOUR_MS,
            instruments: &inst,
            prices: &prices,
            features: &store,
            account: &acct,
        };
        assert!(entries(&decide(&c, &at8)).is_empty());
    }

    #[test]
    fn exposure_cap_blocks_new_entries() {
        let c = cfg(
            serde_json::json!({ "top_n": 4 }),
            serde_json::json!({ "max_positions": 5, "max_total_exposure": 0.025 }),
        );
        let (inst, prices, store) = world(4, &c);
        let acct = Account::new(1000.0);
        let plan = decide(
            &c,
            &DecisionInput {
                now: HOUR_MS,
                instruments: &inst,
                prices: &prices,
                features: &store,
                account: &acct,
            },
        );
        assert_eq!(entries(&plan).len(), 2);
    }

    #[test]
    fn held_position_gets_add_and_risk_close() {
        let mut c = cfg(
            serde_json::json!({ "top_n": 1 }),
            serde_json::json!({ "max_positions": 1, "max_symbol_loss": 0.01 }),
        );
        c.ladder.max_legs = 3;
        c.ladder.legs = vec![crate::strategy::Leg {
            distance: 0.1,
            from: LegAnchor::AvgPrice,
            qty_mult: 2.0,
        }];
        let (inst, mut prices, store) = world(1, &c);
        let mut acct = Account::new(1000.0);
        acct.apply_fill("S0", &x(Side::Short, OrderSide::Sell, 1.0, 100.0, 0.0, 0));
        let plan = decide(
            &c,
            &DecisionInput {
                now: HOUR_MS,
                instruments: &inst,
                prices: &prices,
                features: &store,
                account: &acct,
            },
        );
        let add = plan
            .resting
            .iter()
            .find(|o| o.reason == Reason::Add)
            .unwrap();
        assert_eq!(
            add.kind,
            OrderKind::Limit {
                price: 110.00000000000001
            }
        );
        assert_eq!(add.qty, 2.0);
        // Loss of 11 on equity ~989 breaches 1%.
        prices.insert("S0".into(), 111.0);
        let plan = decide(
            &c,
            &DecisionInput {
                now: HOUR_MS,
                instruments: &inst,
                prices: &prices,
                features: &store,
                account: &acct,
            },
        );
        assert_eq!(plan.market[0].reason, Reason::RiskClose);
        assert!(plan.resting.is_empty());
    }

    #[test]
    fn passive_income_config_loads() {
        let s = include_str!("../../../configs/passive_income.json");
        let c = StrategyConfig::from_json(s).unwrap();
        assert_eq!(c.leg(0).unwrap().qty_mult, 1.0);
        assert_eq!(c.leg(7).unwrap().from, LegAnchor::LastFill);
    }
}
