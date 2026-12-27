use std::collections::BTreeMap;

use engine_backtest::{
    BacktestData, BacktestError, Replay, ReplayBlocks, ReplayFill, SimParams, ended_symbols, run,
    run_with,
};
use engine_core::domain::market::{
    Candle, HOUR_MS, Instrument, MINUTE_MS, MarginTier, Ms, OrderSide, Side,
};
use engine_core::domain::order::Reason;
use engine_core::domain::strategy::StrategyConfig;
use engine_core::ports::{IntrabarSource, PortError};
use serde_json::json;

fn cfg(ladder: serde_json::Value, exit: serde_json::Value) -> StrategyConfig {
    let v = json!({
        "version": 1, "name": "t", "side": "short",
        "features": { "rise": { "kind": "rise_from_low", "hours": 2 } },
        "universe": {},
        "score": { "terms": [ { "feature": "rise", "weight": 1.0 } ] },
        "entry": { "top_n": 1 },
        "ladder": ladder,
        "exit": exit,
        "risk": { "max_positions": 1 }
    });
    StrategyConfig::from_json(&v.to_string()).unwrap()
}

fn bar(h: i64, o: f64, hi: f64, lo: f64, c: f64) -> Candle {
    Candle {
        ts: h * HOUR_MS,
        open: o,
        high: hi,
        low: lo,
        close: c,
        turnover: 1.0,
    }
}

fn data(path: &[(f64, f64, f64, f64)]) -> BacktestData {
    let mut bars: Vec<Candle> = (0..3).map(|h| bar(h, 100.0, 100.0, 100.0, 100.0)).collect();
    for (i, &(o, hi, lo, c)) in path.iter().enumerate() {
        bars.push(bar(3 + i as i64, o, hi, lo, c));
    }
    BacktestData {
        triggers: Vec::new(),
        instruments: vec![Instrument {
            symbol: "A".into(),
            listed_ms: 0,
            min_qty: 0.0,
            qty_step: 0.0,
            margin_tiers: Vec::new(),
        }],
        bars: BTreeMap::from([("A".to_string(), bars)]),
        funding: BTreeMap::new(),
    }
}

fn params(hours: i64, balance: f64) -> SimParams {
    SimParams {
        start_ms: 3 * HOUR_MS,
        end_ms: (3 + hours) * HOUR_MS,
        starting_balance: balance,
        maker_fee: 0.0,
        taker_fee: 0.0,
        slippage: 0.0,
        min_notional: 0.0,
        maintenance_margin_rate: 0.0,
        max_leverage: None,
        stale_close_hours: 24.0,
        replay: None,
        warmup_ms: None,
        jitter_seed: 0,
    }
}

fn reasons(r: &engine_backtest::Report) -> Vec<(Reason, f64)> {
    r.fills
        .iter()
        .map(|f| (f.reason, (f.price * 1e6).round() / 1e6))
        .collect()
}

#[test]
fn short_entry_add_then_take_profit_at_new_average() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "legs": [ { "distance": 0.10, "from": "avg_price", "qty_mult": 1.0 } ], "max_legs": 2 }),
        json!({ "take_profit": 0.05 }),
    );
    // Bar 3 rises to 112 (add at 110) and dips to 95: the take-profit at 95
    // is not taken in the bar that added. Bar 4 reaches avg 105 * 0.95.
    let d = data(&[(100.0, 112.0, 95.0, 108.0), (108.0, 108.0, 99.0, 100.0)]);
    let r = run(&c, &d, &params(2, 1000.0)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![
            (Reason::Entry, 100.0),
            (Reason::Add, 110.0),
            (Reason::TakeProfit, 99.75)
        ]
    );
    assert_eq!(r.fills[0].order_side, OrderSide::Sell);
    assert_eq!(r.positions_closed, 1);
    assert_eq!(r.winning_closes, 1);
    // 2 units, avg 105, out at 99.75.
    assert!((r.final_equity - 1010.5).abs() < 1e-9, "{}", r.final_equity);
}

#[test]
fn gap_through_a_resting_add_fills_at_its_price() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "legs": [ { "distance": 0.10, "from": "avg_price", "qty_mult": 1.0 } ], "max_legs": 2 }),
        json!({}),
    );
    let d = data(&[(100.0, 101.0, 99.0, 100.0), (120.0, 121.0, 119.0, 120.0)]);
    let r = run(&c, &d, &params(2, 1000.0)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![(Reason::Entry, 100.0), (Reason::Add, 110.0)]
    );
}

#[test]
fn scan_adds_wait_for_the_next_scan_and_fill_at_its_open() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "add_mode": "scan", "legs": [ { "distance": 0.10, "from": "avg_price", "qty_mult": 1.0 } ], "max_legs": 2 }),
        json!({}),
    );
    // The bar after the entry trades through the 110 trigger, but adds happen
    // only at a scan: the next one sees the 112 close and adds at the
    // following bar's open (113).
    let d = data(&[(100.0, 115.0, 100.0, 112.0), (113.0, 113.0, 113.0, 113.0)]);
    let r = run(&c, &d, &params(2, 1000.0)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![(Reason::Entry, 100.0), (Reason::Add, 113.0)]
    );
}

#[test]
fn stop_loss_fills_at_trigger_with_slippage() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "max_legs": 1 }),
        json!({ "stop_loss": 0.2 }),
    );
    let d = data(&[(100.0, 101.0, 99.0, 100.0), (110.0, 125.0, 109.0, 118.0)]);
    let mut p = params(2, 1000.0);
    p.slippage = 0.01;
    let r = run(&c, &d, &p).unwrap();
    let got = reasons(&r);
    assert_eq!(got[1].0, Reason::StopLoss);
    // Entry sold at 100 * 0.99; stop triggers at 99 * 1.2 and buys 1% higher.
    assert!((got[0].1 - 99.0).abs() < 1e-9);
    assert!((got[1].1 - 99.0 * 1.2 * 1.01).abs() < 1e-9);
    assert_eq!(r.losing_closes, 1);
}

#[test]
fn liquidation_comes_at_the_maintenance_margin() {
    let c = cfg(
        json!({ "initial": { "equity_fraction": 5.0 }, "max_legs": 1 }),
        json!({}),
    );
    // Short 5 at 100 on 100 of equity; at the 119 high 5 of equity remain,
    // below 1% of the 595 notional but above 0.1%.
    let path = [
        (100.0, 101.0, 99.0, 100.0),
        (100.0, 119.0, 99.0, 100.0),
        (100.0, 100.0, 100.0, 100.0),
    ];
    let mut p = params(3, 100.0);
    assert_eq!(run(&c, &data(&path), &p).unwrap().liquidated_at, None);
    p.maintenance_margin_rate = 0.01;
    assert_eq!(
        run(&c, &data(&path), &p).unwrap().liquidated_at,
        Some(4 * HOUR_MS)
    );
    // The instrument's own tiers replace the fallback rate.
    let mut d = data(&path);
    d.instruments[0].margin_tiers = vec![MarginTier {
        risk_limit: 1e6,
        mmr: 0.001,
        mm_deduction: 0.0,
    }];
    assert_eq!(run(&c, &d, &p).unwrap().liquidated_at, None);
}

#[test]
fn funding_settles_on_the_positions_held_at_its_time() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "max_legs": 1 }),
        json!({}),
    );
    let mut d = data(&[
        (100.0, 100.0, 100.0, 100.0),
        (100.0, 100.0, 100.0, 110.0),
        (110.0, 110.0, 110.0, 110.0),
        (110.0, 110.0, 110.0, 110.0),
    ]);
    // Before the run, at its start (nothing held yet), then twice while
    // short 1: at 110 a positive rate pays the short, a negative one charges it.
    d.funding.insert(
        "A".into(),
        vec![
            (HOUR_MS, 0.5),
            (3 * HOUR_MS, 0.5),
            (5 * HOUR_MS, 0.001),
            (6 * HOUR_MS, -0.002),
        ],
    );
    let r = run(&c, &d, &params(4, 1000.0)).unwrap();
    assert!((r.funding - (-0.11 + 0.22)).abs() < 1e-9, "{}", r.funding);
    let eq = r.final_equity;
    assert!((eq - (1000.0 - 10.0 - 0.11)).abs() < 1e-9, "{eq}");
}

#[test]
fn liquidation_stops_the_run() {
    let c = cfg(
        json!({ "initial": { "equity_fraction": 5.0 }, "max_legs": 1 }),
        json!({}),
    );
    let d = data(&[
        (100.0, 101.0, 99.0, 100.0),
        (100.0, 125.0, 99.0, 100.0),
        (100.0, 100.0, 100.0, 100.0),
    ]);
    let r = run(&c, &d, &params(3, 100.0)).unwrap();
    assert_eq!(r.liquidated_at, Some(4 * HOUR_MS));
    assert_eq!(r.final_equity, 0.0);
    assert_eq!(r.balance.last(), Some(&(5 * HOUR_MS, 0.0)));
    assert!(r.worst_intrabar_drawdown >= 1.0);
    // Short 5 from 100, 125 at the extreme.
    let k = r.killer.unwrap();
    assert_eq!((k.symbol.as_str(), k.entry_ms), ("A", 3 * HOUR_MS));
    assert!((k.loss - 125.0).abs() < 1e-9, "{}", k.loss);
}

#[test]
fn balance_moves_when_pnl_is_realized() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "max_legs": 1 }),
        json!({ "stop_loss": 0.12 }),
    );
    // Short from 100: under water at the first close, stopped at 112 after.
    let d = data(&[(100.0, 105.0, 100.0, 105.0), (105.0, 113.0, 105.0, 110.0)]);
    let r = run(&c, &d, &params(2, 1000.0)).unwrap();
    assert_eq!(r.balance.len(), r.equity.len());
    assert!((r.balance[0].1 - 1000.0).abs() < 1e-9);
    assert!((r.equity[0].1 - 995.0).abs() < 1e-9);
    assert!((r.balance[1].1 - 988.0).abs() < 1e-9);
    assert_eq!(r.balance[1], r.equity[1]);
    // The first hour's high marks the short at 105.
    assert_eq!(r.low.len(), r.equity.len());
    assert!((r.low[0].1 - 995.0).abs() < 1e-9);
}

#[test]
fn stale_symbol_is_closed_at_last_price() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "max_legs": 1 }),
        json!({}),
    );
    let d = data(&[(100.0, 101.0, 99.0, 90.0)]);
    let mut p = params(4, 1000.0);
    p.stale_close_hours = 2.0;
    let r = run(&c, &d, &p).unwrap();
    assert_eq!(r.stale_closes, 1);
    assert!((r.final_equity - 1010.0).abs() < 1e-9);
}

#[test]
fn a_symbol_whose_bars_end_before_the_data_is_closed_at_the_next_hour() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "max_legs": 1 }),
        json!({}),
    );
    // A stops after hour 3; B trades on for more than the stale limit
    // after it, so A has stopped, not the data.
    let with_b = |hours: i64| {
        let mut d = data(&[(100.0, 101.0, 99.0, 90.0)]);
        let b: Vec<Candle> = (0..hours).map(|h| bar(h, 50.0, 50.0, 50.0, 50.0)).collect();
        d.bars.insert("B".into(), b);
        let mut other = d.instruments[0].clone();
        other.symbol = "B".into();
        d.instruments.push(other);
        d
    };
    let mut p = params(6, 1000.0);
    p.taker_fee = 0.001;
    p.slippage = 0.01;
    let d = with_b(40);
    assert_eq!(
        ended_symbols(&d, p.stale_close_hours),
        vec![("A", 3 * HOUR_MS)]
    );
    let r = run(&c, &d, &p).unwrap();
    let close = r
        .fills
        .iter()
        .find(|f| f.symbol == "A" && f.reason == Reason::StaleClose)
        .expect("A is closed");
    assert_eq!(close.ts, 4 * HOUR_MS);
    // The short buys back at the last close, slipped, with the taker fee.
    assert!((close.price - 90.0 * 1.01).abs() < 1e-9);
    assert!((close.fee - close.qty * close.price * 0.001).abs() < 1e-9);
    assert_eq!(r.stale_closes, 1);
    assert_eq!(r.gap_hours, 0);

    // Data that runs on for less than the stale limit after A's last bar
    // may only lag: A is not treated as stopped, and each held hour after
    // its last bar is a gap.
    let d = with_b(20);
    assert!(ended_symbols(&d, p.stale_close_hours).is_empty());
    let r = run(&c, &d, &p).unwrap();
    assert_eq!(r.stale_closes, 0);
    assert_eq!(r.gap_hours, 5);

    // A last bar that ends exactly the limit before the data end is not
    // treated as stopped; one hour more and it is.
    let limit = p.stale_close_hours as i64;
    assert!(ended_symbols(&with_b(limit + 4), p.stale_close_hours).is_empty());
    assert_eq!(
        ended_symbols(&with_b(limit + 5), p.stale_close_hours),
        vec![("A", 3 * HOUR_MS)]
    );
}

#[test]
fn stop_after_add_in_same_bar_closes_whole_position() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "legs": [ { "distance": 0.10, "from": "avg_price", "qty_mult": 1.0 } ], "max_legs": 2 }),
        json!({ "stop_loss": 0.12 }),
    );
    // Bar 3 runs to 115: the add at 110 fills first, then the stop at 112.
    let d = data(&[(100.0, 115.0, 100.0, 114.0)]);
    let r = run(&c, &d, &params(1, 1000.0)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![
            (Reason::Entry, 100.0),
            (Reason::Add, 110.0),
            (Reason::StopLoss, 112.0)
        ]
    );
    let opened: f64 = r.fills[..2].iter().map(|f| f.qty).sum();
    assert!((r.fills[2].qty - opened).abs() < 1e-12);
    assert_eq!(r.positions_closed, 1);
    assert_eq!((r.adds, r.stops, r.time_exits), (1, 1, 0));
}

#[test]
fn symbol_without_bars_is_not_re_entered() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "max_legs": 1 }),
        json!({}),
    );
    // The only bar after warm-up is hour 3; the symbol prints nothing after it.
    let d = data(&[(100.0, 100.0, 100.0, 100.0)]);
    let r = run(&c, &d, &params(72, 1000.0)).unwrap();
    assert_eq!(r.positions_opened, 1);
    assert_eq!(r.stale_closes, 1);
}

/// 1m candles for symbol "A" in hour 3 only.
struct Minutes(Vec<(f64, f64, f64, f64)>);

impl IntrabarSource for Minutes {
    fn minutes(&self, symbol: &str, hour: Ms) -> Result<Option<Vec<Candle>>, PortError> {
        if symbol != "A" || hour != 3 * HOUR_MS {
            return Ok(None);
        }
        Ok(Some(
            self.0
                .iter()
                .enumerate()
                .map(|(i, &(o, hi, lo, c))| Candle {
                    ts: hour + i as Ms * MINUTE_MS,
                    open: o,
                    high: hi,
                    low: lo,
                    close: c,
                    turnover: 1.0,
                })
                .collect(),
        ))
    }
}

fn ladder_cfg() -> StrategyConfig {
    cfg(
        json!({ "initial": { "quote": 100.0 }, "legs": [ { "distance": 0.10, "from": "avg_price", "qty_mult": 1.0 } ], "max_legs": 2 }),
        json!({ "take_profit": 0.05 }),
    )
}

#[test]
fn minutes_take_profit_before_the_add_when_the_dip_comes_first() {
    // The 1h bar alone says "add, no take-profit"; the minutes dip first.
    let d = data(&[(100.0, 112.0, 95.0, 108.0)]);
    let m = Minutes(vec![(100.0, 100.0, 95.0, 96.0), (96.0, 112.0, 96.0, 108.0)]);
    let r = run_with(&ladder_cfg(), &d, &params(1, 1000.0), Some(&m)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![(Reason::Entry, 100.0), (Reason::TakeProfit, 95.0)]
    );
    assert_eq!(r.fills[1].ts, 3 * HOUR_MS);
    assert_eq!(r.minute_hours, 1);
    assert!(r.missing_minutes.is_empty());
}

#[test]
fn minutes_re_plan_the_take_profit_after_an_add() {
    let d = data(&[(100.0, 112.0, 95.0, 108.0)]);
    let m = Minutes(vec![
        (100.0, 112.0, 100.0, 108.0),
        (108.0, 108.0, 95.0, 96.0),
    ]);
    let r = run_with(&ladder_cfg(), &d, &params(1, 1000.0), Some(&m)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![
            (Reason::Entry, 100.0),
            (Reason::Add, 110.0),
            (Reason::TakeProfit, 99.75)
        ]
    );
    assert_eq!(r.fills[2].ts, 3 * HOUR_MS + MINUTE_MS);
    assert!((r.final_equity - 1010.5).abs() < 1e-9, "{}", r.final_equity);
}

#[test]
fn hours_without_minutes_fall_back_to_the_bar_and_are_listed() {
    let d = data(&[(100.0, 112.0, 95.0, 108.0), (108.0, 108.0, 99.0, 100.0)]);
    let none = Minutes(Vec::new());
    let r = run_with(&ladder_cfg(), &d, &params(2, 1000.0), Some(&none)).unwrap();
    let hourly = run(&ladder_cfg(), &d, &params(2, 1000.0)).unwrap();
    assert_eq!(reasons(&r), reasons(&hourly));
    assert_eq!(
        r.missing_minutes,
        vec![
            ("A".to_string(), 3 * HOUR_MS),
            ("A".to_string(), 4 * HOUR_MS)
        ]
    );
}

#[test]
fn opening_orders_below_min_qty_are_skipped() {
    let mut d = data(&[(100.0, 101.0, 99.0, 100.0)]);
    d.instruments[0].min_qty = 2.0; // the 100 USDT entry is 1 unit
    let r = run(&ladder_cfg(), &d, &params(1, 1000.0)).unwrap();
    assert!(r.fills.is_empty());
    assert_eq!(r.skipped_min_qty, 1);
}

#[test]
fn resting_adds_below_min_qty_are_counted_when_reached() {
    let c = cfg(
        json!({ "initial": { "quote": 200.0 }, "legs": [ { "distance": 0.10, "from": "avg_price", "qty_mult": 0.5 } ], "max_legs": 2 }),
        json!({ "take_profit": 0.05 }),
    );
    // The add of 1 at 110 is below the minimum: the bar reaches it, so it is
    // counted, and with no adverse fill the take-profit at 95 is taken.
    let mut d = data(&[(100.0, 112.0, 95.0, 108.0)]);
    d.instruments[0].min_qty = 1.5;
    let r = run(&c, &d, &params(1, 1000.0)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![(Reason::Entry, 100.0), (Reason::TakeProfit, 95.0)]
    );
    assert_eq!(r.skipped_min_qty, 1);
}

/// 1m candles for symbol "A" in hour 3; "B" has none and falls back to its bar.
struct OnlyA(Vec<(f64, f64, f64, f64)>);

impl IntrabarSource for OnlyA {
    fn minutes(&self, symbol: &str, hour: Ms) -> Result<Option<Vec<Candle>>, PortError> {
        Minutes(if symbol == "A" {
            self.0.clone()
        } else {
            Vec::new()
        })
        .minutes("A", hour)
        .map(|m| m.filter(|m| !m.is_empty()))
    }
}

#[test]
fn minute_re_plans_do_not_see_whole_hour_fills_of_other_symbols() {
    let v = json!({
        "version": 1, "name": "t", "side": "short",
        "features": { "rise": { "kind": "rise_from_low", "hours": 2 } },
        "universe": {},
        "score": { "terms": [ { "feature": "rise", "weight": 1.0 } ] },
        "entry": { "top_n": 2 },
        "ladder": { "initial": { "quote": 100.0 }, "legs": [ { "distance": 0.05, "from": "avg_price", "qty_mult": 1.0 } ], "max_legs": 2 },
        "exit": { "take_profit": 0.5 },
        "risk": { "max_positions": 2, "max_symbol_loss": 0.0049 }
    });
    let c = StrategyConfig::from_json(&v.to_string()).unwrap();
    let mut d = data(&[(100.0, 105.0, 100.0, 105.0)]);
    let b: Vec<Candle> = (0..3)
        .map(|h| bar(h, 100.0, 100.0, 100.0, 100.0))
        .chain([bar(3, 100.0, 100.0, 40.0, 60.0)])
        .collect();
    d.bars.insert("B".into(), b);
    d.instruments.push(Instrument {
        symbol: "B".into(),
        listed_ms: 0,
        min_qty: 0.0,
        qty_step: 0.0,
        margin_tiers: Vec::new(),
    });
    // A adds at 105 in minute 0 and closes there: a loss of 5. Against
    // equity 995 (B still at its open) that breaches 0.49%; against B's
    // whole-hour take-profit at 50 (+50) it would not.
    let m = OnlyA(vec![
        (100.0, 105.0, 100.0, 105.0),
        (105.0, 105.0, 105.0, 105.0),
    ]);
    let r = run_with(&c, &d, &params(1, 1000.0), Some(&m)).unwrap();
    let a: Vec<(Reason, f64, i64)> = r
        .fills
        .iter()
        .filter(|f| f.symbol == "A")
        .map(|f| (f.reason, f.price, f.ts))
        .collect();
    assert_eq!(
        a,
        vec![
            (Reason::Entry, 100.0, 3 * HOUR_MS),
            (Reason::Add, 105.0, 3 * HOUR_MS),
            (Reason::RiskClose, 105.0, 3 * HOUR_MS + MINUTE_MS)
        ]
    );
    assert!(
        r.fills
            .iter()
            .any(|f| f.symbol == "B" && f.reason == Reason::TakeProfit)
    );
    assert_eq!(r.missing_minutes, vec![("B".to_string(), 3 * HOUR_MS)]);
}

#[test]
fn risk_closes_are_checked_every_minute_without_a_fill() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "legs": [], "max_legs": 1 }),
        json!({ "take_profit": 0.5 }),
    );
    let mut v = serde_json::to_value(&c).unwrap();
    v["risk"]["max_symbol_loss"] = json!(0.03);
    let c = StrategyConfig::from_json(&v.to_string()).unwrap();
    // The hour closes at 110 (a 10 loss, inside 3%), but minute 1 closes at
    // 135: a 35 loss on equity 965 breaches it there.
    let d = data(&[(100.0, 135.0, 100.0, 110.0)]);
    let m = Minutes(vec![
        (100.0, 100.0, 100.0, 100.0),
        (100.0, 135.0, 100.0, 135.0),
        (135.0, 135.0, 110.0, 110.0),
    ]);
    let r = run_with(&c, &d, &params(1, 1000.0), Some(&m)).unwrap();
    let got: Vec<(Reason, f64, i64)> = r.fills.iter().map(|f| (f.reason, f.price, f.ts)).collect();
    assert_eq!(
        got,
        vec![
            (Reason::Entry, 100.0, 3 * HOUR_MS),
            (Reason::RiskClose, 135.0, 3 * HOUR_MS + 2 * MINUTE_MS)
        ]
    );
    let hourly = run(&c, &d, &params(1, 1000.0)).unwrap();
    assert_eq!(hourly.fills.len(), 1);
}

fn his(ts: Ms, price: f64, qty: f64, reason: Reason) -> ReplayFill {
    ReplayFill {
        ts,
        symbol: "A".into(),
        side: Side::Short,
        price,
        qty,
        reason,
    }
}

fn replay(fills: Vec<ReplayFill>, blocks: ReplayBlocks) -> SimParams {
    let mut p = params(1, 1000.0);
    p.replay = Some(Replay { fills, blocks });
    p
}

#[test]
fn replayed_entry_is_followed_by_our_add_and_take_profit() {
    let d = data(&[(100.0, 112.0, 95.0, 96.0)]);
    let m = Minutes(vec![
        (100.0, 100.0, 100.0, 100.0),
        (100.0, 112.0, 100.0, 108.0),
        (108.0, 108.0, 95.0, 96.0),
    ]);
    let entry_ts = 3 * HOUR_MS + 30_000;
    let p = replay(
        vec![his(entry_ts, 100.0, 1.0, Reason::Entry)],
        ReplayBlocks::Entries,
    );
    let r = run_with(&ladder_cfg(), &d, &p, Some(&m)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![
            (Reason::Entry, 100.0),
            (Reason::Add, 110.0),
            (Reason::TakeProfit, 99.75)
        ]
    );
    assert_eq!(r.fills[0].ts, entry_ts);
    assert_eq!(r.fills[2].ts, 3 * HOUR_MS + 2 * MINUTE_MS);
    assert_eq!(r.replay_applied, 1);
}

#[test]
fn replay_blocks_the_strategy_entries() {
    let d = data(&[(100.0, 101.0, 99.0, 100.0)]);
    let r = run(
        &ladder_cfg(),
        &d,
        &replay(Vec::new(), ReplayBlocks::Entries),
    )
    .unwrap();
    assert!(r.fills.is_empty());
}

#[test]
fn replayed_adds_replace_ours_and_move_the_take_profit() {
    let d = data(&[(100.0, 112.0, 95.0, 96.0)]);
    let m = Minutes(vec![
        (100.0, 100.0, 100.0, 100.0),
        (100.0, 112.0, 100.0, 108.0),
        (108.0, 108.0, 95.0, 96.0),
    ]);
    let p = replay(
        vec![
            his(3 * HOUR_MS, 100.0, 1.0, Reason::Entry),
            his(3 * HOUR_MS + MINUTE_MS + 10_000, 111.0, 1.0, Reason::Add),
        ],
        ReplayBlocks::EntriesAndAdds,
    );
    let r = run_with(&ladder_cfg(), &d, &p, Some(&m)).unwrap();
    // Our add at 110 is blocked; the take-profit follows avg 105.5.
    assert_eq!(
        reasons(&r),
        vec![
            (Reason::Entry, 100.0),
            (Reason::Add, 111.0),
            (Reason::TakeProfit, 100.225)
        ]
    );
}

#[test]
fn replayed_add_after_our_exit_is_skipped() {
    let d = data(&[(100.0, 112.0, 94.0, 110.0)]);
    let m = Minutes(vec![
        (100.0, 100.0, 100.0, 100.0),
        (100.0, 100.0, 94.0, 96.0),
        (96.0, 112.0, 96.0, 110.0),
    ]);
    let p = replay(
        vec![
            his(3 * HOUR_MS + 10_000, 100.0, 1.0, Reason::Entry),
            his(
                3 * HOUR_MS + 2 * MINUTE_MS + 30_000,
                111.0,
                1.0,
                Reason::Add,
            ),
        ],
        ReplayBlocks::EntriesAndAdds,
    );
    let r = run_with(&ladder_cfg(), &d, &p, Some(&m)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![(Reason::Entry, 100.0), (Reason::TakeProfit, 95.0)]
    );
    assert_eq!((r.replay_applied, r.replay_skipped), (1, 1));
}

#[test]
fn replayed_entry_on_the_hourly_fallback_fills_at_its_own_price() {
    let d = data(&[(100.0, 101.0, 99.0, 100.0)]);
    let p = replay(
        vec![his(3 * HOUR_MS + 5 * MINUTE_MS, 100.5, 2.0, Reason::Entry)],
        ReplayBlocks::Entries,
    );
    let r = run(&ladder_cfg(), &d, &p).unwrap();
    assert_eq!(reasons(&r), vec![(Reason::Entry, 100.5)]);
    assert_eq!(r.fills[0].qty, 2.0);
}

#[test]
fn replay_fills_outside_the_run_are_rejected() {
    let d = data(&[(100.0, 101.0, 99.0, 100.0)]);
    let p = replay(
        vec![his(HOUR_MS, 100.0, 1.0, Reason::Entry)],
        ReplayBlocks::Entries,
    );
    assert!(matches!(
        run(&ladder_cfg(), &d, &p),
        Err(BacktestError::Replay(0, _))
    ));
    let p = replay(
        vec![his(3 * HOUR_MS, 100.0, 1.0, Reason::TakeProfit)],
        ReplayBlocks::Entries,
    );
    assert!(matches!(
        run(&ladder_cfg(), &d, &p),
        Err(BacktestError::Replay(0, _))
    ));
}

#[test]
fn replay_fills_that_do_not_fit_the_position_are_skipped() {
    let d = data(&[(100.0, 101.0, 99.0, 100.0)]);
    let mut long = his(3 * HOUR_MS + 20 * MINUTE_MS, 100.0, 1.0, Reason::Add);
    long.side = Side::Long;
    let p = replay(
        vec![
            his(3 * HOUR_MS, 100.0, 1.0, Reason::Entry),
            his(3 * HOUR_MS + 10 * MINUTE_MS, 100.0, 1.0, Reason::Entry),
            long,
        ],
        ReplayBlocks::EntriesAndAdds,
    );
    let r = run(&ladder_cfg(), &d, &p).unwrap();
    assert_eq!(reasons(&r), vec![(Reason::Entry, 100.0)]);
    assert_eq!((r.replay_applied, r.replay_skipped), (1, 2));
}

#[test]
fn replay_rejects_symbols_without_bars_and_adds_it_does_not_block() {
    let d = data(&[(100.0, 101.0, 99.0, 100.0)]);
    let mut other = his(3 * HOUR_MS, 100.0, 1.0, Reason::Entry);
    other.symbol = "B".into();
    let p = replay(vec![other], ReplayBlocks::Entries);
    assert!(matches!(
        run(&ladder_cfg(), &d, &p),
        Err(BacktestError::Replay(0, _))
    ));
    // A has bars for hours 0-3 only.
    let mut p = replay(
        vec![his(4 * HOUR_MS, 100.0, 1.0, Reason::Entry)],
        ReplayBlocks::Entries,
    );
    p.end_ms = 5 * HOUR_MS;
    assert!(matches!(
        run(&ladder_cfg(), &d, &p),
        Err(BacktestError::Replay(0, _))
    ));
    let p = replay(
        vec![his(3 * HOUR_MS, 100.0, 1.0, Reason::Add)],
        ReplayBlocks::Entries,
    );
    assert!(matches!(
        run(&ladder_cfg(), &d, &p),
        Err(BacktestError::Replay(0, _))
    ));
}

#[test]
fn hourly_replay_add_comes_after_the_take_profit() {
    // Entered at hour 3; at hour 4 the take-profit at 95 fills on the bar
    // before the trader's add, which then has no position to add to.
    let d = data(&[(100.0, 100.0, 100.0, 100.0), (100.0, 101.0, 94.0, 96.0)]);
    let mut p = replay(
        vec![
            his(3 * HOUR_MS, 100.0, 1.0, Reason::Entry),
            his(4 * HOUR_MS + 50 * MINUTE_MS, 101.0, 1.0, Reason::Add),
        ],
        ReplayBlocks::EntriesAndAdds,
    );
    p.end_ms = 5 * HOUR_MS;
    let r = run(&ladder_cfg(), &d, &p).unwrap();
    assert_eq!(
        reasons(&r),
        vec![(Reason::Entry, 100.0), (Reason::TakeProfit, 95.0)]
    );
    assert_eq!(r.replay_skipped, 1);
}

#[test]
fn minutes_before_a_replayed_entry_do_not_move_its_best_price() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "max_legs": 1 }),
        json!({ "trailing": { "threshold": 0.05, "retracement": 0.03 } }),
    );
    // Hour 3 dips to 90 at minute 5; the trader shorts at 100 at minute 50.
    let d = data(&[(100.0, 100.0, 90.0, 100.0), (100.0, 100.0, 99.0, 100.0)]);
    let m = Minutes(
        (0..60)
            .map(|i| {
                if i == 5 {
                    (100.0, 100.0, 90.0, 100.0)
                } else {
                    (100.0, 100.0, 100.0, 100.0)
                }
            })
            .collect(),
    );
    let mut p = replay(
        vec![his(3 * HOUR_MS + 50 * MINUTE_MS, 100.0, 1.0, Reason::Entry)],
        ReplayBlocks::Entries,
    );
    p.end_ms = 5 * HOUR_MS;
    let r = run_with(&c, &d, &p, Some(&m)).unwrap();
    assert_eq!(reasons(&r), vec![(Reason::Entry, 100.0)]);
}

fn minute_grid_cfg(pullback: Option<f64>) -> StrategyConfig {
    let mut v = json!({
        "version": 1, "name": "t", "side": "long",
        "features": { "ret": { "kind": "return", "hours": 1 } },
        "universe": { "include": ["A"] },
        "score": { "terms": [ { "feature": "ret", "weight": 1.0 } ] },
        "entry": { "top_n": 1, "every_minute": true },
        "ladder": {
            "initial": { "quote": 100.0 },
            "repeat": { "distance": 0.01, "from": "first_fill", "qty_mult": 2.0 },
            "max_legs": 10
        },
        "exit": { "take_profit": 0.01 },
        "risk": { "max_positions": 1 }
    });
    if let Some(p) = pullback {
        v["entry"]["pullback"] = json!(p);
    }
    StrategyConfig::from_json(&v.to_string()).unwrap()
}

#[test]
fn every_minute_entries_reopen_at_the_close_of_the_take_profit_minute() {
    let d = data(&[(100.0, 101.0, 97.9, 101.0)]);
    let m = Minutes(vec![
        (100.0, 100.0, 98.9, 99.0),
        (99.0, 99.0, 97.9, 98.0),
        (98.0, 101.0, 98.0, 101.0),
    ]);
    let r = run_with(&minute_grid_cfg(None), &d, &params(1, 1000.0), Some(&m)).unwrap();
    // Adds at 1 and 2 steps below the first fill, at 2x and 4x its quantity.
    let avg: f64 = (100.0 + 2.0 * 99.0 + 4.0 * 98.0) / 7.0;
    let tp = (avg * 1.01 * 1e6).round() / 1e6;
    assert_eq!(
        reasons(&r),
        vec![
            (Reason::Entry, 100.0),
            (Reason::Add, 99.0),
            (Reason::Add, 98.0),
            (Reason::TakeProfit, tp),
            (Reason::Entry, 101.0),
        ]
    );
    let qty: Vec<f64> = r.fills.iter().map(|f| f.qty).collect();
    assert_eq!(qty[..3], [1.0, 2.0, 4.0]);
    assert_eq!(r.fills[4].ts, 3 * HOUR_MS + 3 * MINUTE_MS);
}

#[test]
fn pullback_entries_wait_for_the_pullback_inside_the_hour() {
    let d = data(&[(100.0, 103.0, 100.0, 100.5)]);
    let m = Minutes(vec![
        (100.0, 103.0, 100.0, 102.0),
        (102.0, 102.0, 100.0, 100.5),
    ]);
    let r = run_with(
        &minute_grid_cfg(Some(0.02)),
        &d,
        &params(1, 1000.0),
        Some(&m),
    )
    .unwrap();
    // The second minute's low reaches 103 x 0.98 and enters at that level;
    // the hour's open had no observed high yet.
    assert_eq!(reasons(&r), vec![(Reason::Entry, 103.0 * 0.98)]);
    assert_eq!(r.fills[0].ts, 3 * HOUR_MS + 2 * MINUTE_MS);
}

#[test]
fn one_candle_fills_several_grid_legs() {
    let d = data(&[(100.0, 100.0, 97.5, 98.0)]);
    let m = Minutes(vec![(100.0, 100.0, 97.5, 98.0)]);
    let r = run_with(&minute_grid_cfg(None), &d, &params(1, 1000.0), Some(&m)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![
            (Reason::Entry, 100.0),
            (Reason::Add, 99.0),
            (Reason::Add, 98.0)
        ]
    );
    assert!(r.fills[1..].iter().all(|f| f.ts == 3 * HOUR_MS));
}

#[test]
fn a_signal_entry_and_exit_fill_at_the_close_of_their_minutes() {
    let mut v = serde_json::to_value(minute_grid_cfg(None)).unwrap();
    v["intraday"] = json!({ "bar_minutes": 1 });
    v["entry"]["signals"] = json!([
        { "signal": { "kind": "from_high", "bars": 3 }, "max": -0.02 }
    ]);
    v["exit"] = json!({ "signal": {
        "signals": [{ "signal": { "kind": "return", "bars": 1 }, "min": 0.001 }],
        "min_profit": 0.005
    } });
    let c = StrategyConfig::from_json(&v.to_string()).unwrap();
    let d = data(&[(100.0, 101.0, 98.5, 99.6)]);
    let m = Minutes(vec![
        (100.0, 101.0, 100.0, 100.0),
        (100.0, 100.0, 98.5, 98.5), // under the high, but two bars only
        (98.5, 98.9, 98.5, 98.9),
        (98.9, 99.2, 98.9, 99.2), // up, short of the minimum profit
        (99.2, 99.6, 99.2, 99.6),
        (99.6, 99.6, 99.6, 99.6),
    ]);
    let r = run_with(&c, &d, &params(1, 1000.0), Some(&m)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![(Reason::Entry, 98.9), (Reason::SignalExit, 99.6)]
    );
    assert_eq!(r.fills[0].ts, 3 * HOUR_MS + 3 * MINUTE_MS);
    assert_eq!(r.fills[1].ts, 3 * HOUR_MS + 5 * MINUTE_MS);
}

#[test]
fn a_band_entry_fills_at_its_level_and_the_exit_moves_to_the_average_at_a_mark() {
    let mut v = serde_json::to_value(minute_grid_cfg(None)).unwrap();
    v["intraday"] = json!({ "bar_minutes": 5 });
    v["entry"]["band"] = json!({ "length": 1, "offset": -0.02 });
    v["exit"] = json!({
        "take_profit": 0.05,
        "timed_step_minutes": 5,
        "timed": [{ "after_minutes": 3, "target": { "ma": { "length": 1, "offset": 0.0 } } }]
    });
    let c = StrategyConfig::from_json(&v.to_string()).unwrap();
    let d = data(&[(100.0, 100.0, 97.5, 99.0)]);
    let mut m = vec![(100.0, 100.0, 100.0, 100.0); 5];
    // The bar closing at :05 puts the band at 98, reached in the next minute.
    m.push((99.0, 99.0, 97.5, 98.5));
    m.extend([(98.5, 98.5, 98.5, 98.5); 4]);
    // At :10 the exit rests at that bar's close, 98.5, where the next minute opens.
    m.push((98.5, 99.0, 98.5, 99.0));
    let r = run_with(&c, &d, &params(1, 1000.0), Some(&Minutes(m))).unwrap();
    assert_eq!(
        reasons(&r),
        vec![(Reason::Entry, 98.0), (Reason::TakeProfit, 98.5)]
    );
    assert_eq!(r.fills[0].ts, 3 * HOUR_MS + 6 * MINUTE_MS);
    assert_eq!(r.fills[1].ts, 3 * HOUR_MS + 10 * MINUTE_MS);
}

/// A ladder walked through a crash inside one hour: 4% down in the second
/// minute, back over the take-profit in the third.
fn crash_minutes() -> Minutes {
    let mut m = vec![
        (100.0, 100.0, 100.0, 100.0),
        (100.0, 100.0, 96.0, 96.0),
        (96.0, 120.0, 96.0, 100.0),
    ];
    m.resize(60, (100.0, 100.0, 100.0, 100.0));
    Minutes(m)
}

#[test]
fn a_position_built_and_closed_inside_the_hour_can_liquidate() {
    let d = data(&[(100.0, 120.0, 96.0, 100.0)]);
    let c = minute_grid_cfg(None);
    // One at 100, then 2, 4, 8 and 16 at 99 to 96: 26 under water at 96.
    let rich = run_with(&c, &d, &params(1, 1000.0), Some(&crash_minutes())).unwrap();
    assert_eq!(rich.liquidated_at, None);
    assert!(rich.final_equity > 1000.0);
    assert!(rich.low[0].1 < 1000.0, "the hour's low is the crash's");

    let poor = run_with(&c, &d, &params(1, 20.0), Some(&crash_minutes())).unwrap();
    assert_eq!(poor.liquidated_at, Some(3 * HOUR_MS + MINUTE_MS));
    assert_eq!(poor.final_equity, 0.0);
    assert_eq!(poor.equity.last(), Some(&(4 * HOUR_MS, 0.0)));
}

#[test]
fn max_leverage_rejects_the_adds_the_margin_does_not_cover() {
    let d = data(&[(100.0, 120.0, 96.0, 100.0)]);
    let c = minute_grid_cfg(None);
    let mut p = params(1, 100.0);
    p.max_leverage = Some(10.0);
    let r = run_with(&c, &d, &p, Some(&crash_minutes())).unwrap();
    // 100 + 200 + 400 fits in ten times the equity, the add of 800 does not.
    let adds = r.fills.iter().filter(|f| f.reason == Reason::Add).count();
    assert_eq!(adds, 2);
    // Both adds left are tried again in the third minute, which also dips to 96.
    assert_eq!(r.margin_rejects, 4);
    // The take-profit closes what was filled and never reverses.
    let bought: f64 = r.fills[..3].iter().map(|f| f.qty).sum();
    assert_eq!(r.fills[3].reason, Reason::TakeProfit);
    assert!((r.fills[3].qty - bought).abs() < 1e-9);
}

fn tp_cfg() -> StrategyConfig {
    cfg(
        json!({ "initial": { "equity_fraction": 5.0 }, "max_legs": 1 }),
        json!({ "take_profit": 0.05 }),
    )
}

#[test]
fn a_take_profit_never_rescues_a_minute_that_liquidates() {
    // Short 5 at 100 on 100: the bar reaches the 95 take-profit and the 119
    // high, where 5 of equity is below 1% of the 595 notional.
    let d = data(&[(100.0, 119.0, 95.0, 100.0)]);
    let mut p = params(1, 100.0);
    p.maintenance_margin_rate = 0.01;
    let hourly = run(&tp_cfg(), &d, &p).unwrap();
    assert_eq!(hourly.liquidated_at, Some(3 * HOUR_MS));
    assert_eq!(reasons(&hourly), vec![(Reason::Entry, 100.0)]);
    let mut m = vec![(100.0, 119.0, 95.0, 100.0)];
    m.resize(60, (100.0, 100.0, 100.0, 100.0));
    let minutes = run_with(&tp_cfg(), &d, &p, Some(&Minutes(m))).unwrap();
    assert_eq!(minutes.liquidated_at, Some(3 * HOUR_MS));
    assert_eq!(minutes.killer.unwrap().symbol, "A");
    // Without the liquidation the take-profit is taken in the same bar.
    p.maintenance_margin_rate = 0.0;
    let r = run(&tp_cfg(), &d, &p).unwrap();
    assert_eq!(
        reasons(&r),
        vec![(Reason::Entry, 100.0), (Reason::TakeProfit, 95.0)]
    );
}

#[test]
fn multiples_and_ruin_are_stamped_at_close_equity() {
    let c = cfg(
        json!({ "initial": { "equity_fraction": 5.0 }, "max_legs": 1 }),
        json!({}),
    );
    // Short 5 at 100 on 100: closes 104, 90, 80 give equity 80, 150, 200;
    // the hourly path stamps each with its hour's last minute. Intrabar
    // highs and lows do not count.
    let d = data(&[
        (100.0, 105.0, 79.0, 104.0),
        (104.0, 104.0, 90.0, 90.0),
        (90.0, 90.0, 80.0, 80.0),
    ]);
    let r = run(&c, &d, &params(3, 100.0)).unwrap();
    let last = |h: i64| Some(h * HOUR_MS + HOUR_MS - MINUTE_MS);
    assert_eq!((r.t_150, r.t_200, r.t_300), (last(4), last(5), None));
    assert_eq!(r.t_ruin, None);
    assert_eq!(r.min_eq_pre200, Some(80.0));

    // On minutes, the first minute that closes at 116 leaves 20.
    let d = data(&[(100.0, 116.0, 100.0, 116.0)]);
    let mut m = vec![(100.0, 101.0, 100.0, 101.0), (101.0, 116.0, 101.0, 116.0)];
    m.resize(60, (116.0, 116.0, 116.0, 116.0));
    let r = run_with(&c, &d, &params(1, 100.0), Some(&Minutes(m))).unwrap();
    assert_eq!(r.t_ruin, Some(3 * HOUR_MS + MINUTE_MS));
    assert_eq!(r.min_eq_pre200, Some(20.0));
    assert_eq!(r.liquidated_at, None);
}

#[test]
fn held_hours_count_hourly_and_gap_hours() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "max_legs": 1 }),
        json!({}),
    );
    // Held from hour 3: hour 3 on its bar, hour 4 has no bar, hour 5 is the
    // symbol's last bar and is not counted as hourly.
    let mut d = data(&[
        (100.0, 100.0, 100.0, 100.0),
        (100.0, 100.0, 100.0, 100.0),
        (100.0, 100.0, 100.0, 100.0),
    ]);
    d.bars.get_mut("A").unwrap().remove(4);
    let r = run(&c, &d, &params(3, 1000.0)).unwrap();
    assert_eq!((r.held_hours, r.hourly_hours, r.gap_hours), (3, 1, 1));
}

#[test]
fn positions_without_funding_for_eight_hours_are_counted_once() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "max_legs": 1 }),
        json!({}),
    );
    let d = data(&[(100.0, 100.0, 100.0, 100.0); 12]);
    let r = run(&c, &d, &params(12, 1000.0)).unwrap();
    assert_eq!(r.no_funding_positions, 1);
    let mut d = d;
    d.funding.insert(
        "A".into(),
        (0..4).map(|k| ((3 + 4 * k) * HOUR_MS, 0.0)).collect(),
    );
    let r = run(&c, &d, &params(12, 1000.0)).unwrap();
    assert_eq!(r.no_funding_positions, 0);
}

#[test]
fn hour_bar_adds_stay_out_of_the_minute_walk() {
    let v = json!({
        "version": 1, "name": "t", "side": "short",
        "features": { "rise": { "kind": "rise_from_low", "hours": 2 } },
        "universe": {},
        "score": { "terms": [ { "feature": "rise", "weight": 1.0 } ] },
        "entry": { "top_n": 2 },
        "ladder": { "initial": { "quote": 100.0 }, "legs": [ { "distance": 0.05, "from": "avg_price", "qty_mult": 1.0 } ], "max_legs": 2 },
        "exit": { "take_profit": 0.5 },
        "risk": { "max_positions": 2 }
    });
    let c = StrategyConfig::from_json(&v.to_string()).unwrap();
    let mut d = data(&[(100.0, 100.0, 100.0, 100.0)]);
    let b: Vec<Candle> = (0..3)
        .map(|h| bar(h, 100.0, 100.0, 100.0, 100.0))
        .chain([bar(3, 100.0, 106.0, 100.0, 100.0)])
        .collect();
    d.bars.insert("B".into(), b);
    d.instruments.push(Instrument {
        symbol: "B".into(),
        listed_ms: 0,
        min_qty: 0.0,
        qty_step: 0.0,
        margin_tiers: Vec::new(),
    });
    // B adds at 105 on its hour bar: 2 short at 102.5, worth +5 at the
    // hour's close of 100. The minutes before it hold B at its open with
    // the position it started with, so they close at 1000.
    let m = OnlyA(vec![(100.0, 100.0, 100.0, 100.0); 60]);
    let r = run_with(&c, &d, &params(1, 1000.0), Some(&m)).unwrap();
    assert!(
        r.fills
            .iter()
            .any(|f| f.symbol == "B" && f.reason == Reason::Add && f.ts == 3 * HOUR_MS)
    );
    assert_eq!(r.min_eq_pre200, Some(1000.0));
    assert!((r.final_equity - 1005.0).abs() < 1e-9, "{}", r.final_equity);
}

#[test]
fn a_band_entry_does_not_reach_back_before_the_exit_of_its_minute() {
    let mut v = serde_json::to_value(minute_grid_cfg(None)).unwrap();
    v["intraday"] = json!({ "bar_minutes": 5 });
    v["entry"]["band"] = json!({ "length": 1, "offset": -0.02 });
    v["ladder"]["max_legs"] = json!(1);
    v["exit"] = json!({ "take_profit": 0.01 });
    let c = StrategyConfig::from_json(&v.to_string()).unwrap();
    let d = data(&[(100.0, 100.0, 96.0, 99.0)]);
    let mut m = vec![(100.0, 100.0, 100.0, 100.0); 5];
    // Band 98 from :05: entered in minute 5; minute 6 dips to 96, then
    // takes profit at 98.98. The dip came before the exit, so no band
    // entry at 98 in minute 6.
    m.push((99.0, 99.0, 97.5, 98.5));
    m.push((98.5, 99.5, 96.0, 99.0));
    m.resize(60, (99.0, 99.0, 99.0, 99.0));
    let r = run_with(&c, &d, &params(1, 1000.0), Some(&Minutes(m))).unwrap();
    assert_eq!(
        reasons(&r)[..2],
        [(Reason::Entry, 98.0), (Reason::TakeProfit, 98.98)]
    );
    assert_eq!(r.fills[1].ts, 3 * HOUR_MS + 6 * MINUTE_MS);
    assert!(
        r.fills[2..]
            .iter()
            .all(|f| f.ts > 3 * HOUR_MS + 7 * MINUTE_MS),
        "{:?}",
        reasons(&r)
    );
}

fn days_data(days: i64, path: impl Fn(i64) -> f64) -> BacktestData {
    let mut d = data(&[]);
    let bars = d.bars.get_mut("A").unwrap();
    for h in 3..3 + days * 24 {
        let (o, c) = (path(h), path(h + 1));
        bars.push(bar(h, o, o.max(c), o.min(c), c));
    }
    d
}

#[test]
fn a_record_holds_event_times_snapshots_and_the_end() {
    use engine_backtest::first_passage::{RunLabels, header, run_record};
    use engine_core::domain::market::DAY_MS;
    let c = cfg(
        json!({ "initial": { "equity_fraction": 5.0 }, "max_legs": 1 }),
        json!({}),
    );
    // Short 5 from 100, falling 1 every 4 hours: 2x at 80 (hour 3 + 80).
    let d = days_data(40, |h| 100.0 - ((h - 3) / 4) as f64);
    let mut base = params(1, 100.0);
    base.max_leverage = Some(10.0);
    let labels = RunLabels {
        variant: "v".into(),
        config_id: "c1".into(),
        coins: "A".into(),
        sample: "s".into(),
        horizon_max_days: 180,
        data_end_ms: 3 * HOUR_MS + 40 * DAY_MS,
    };
    let row = run_record(&c, &d, &base, &labels, 3 * HOUR_MS, 0, None)
        .unwrap()
        .cells;
    let h = header(180);
    let cell = |name: &str| row[h.iter().position(|c| *c == name).unwrap()].clone();
    assert_eq!(row.len(), h.len());
    assert_eq!(cell("end_reason"), "data_end");
    assert_eq!(
        cell("end_ms"),
        (3 * HOUR_MS + 40 * DAY_MS - MINUTE_MS).to_string()
    );
    // Close 80 is first reached at the close of hour 3 + 79.
    assert_eq!(
        cell("t_200_ms"),
        (3 * HOUR_MS + 79 * HOUR_MS + 59 * MINUTE_MS).to_string()
    );
    assert_eq!(cell("t_liq_ms"), "");
    assert!(!cell("eq_d30").is_empty());
    assert_eq!(cell("eq_d60"), "");
    assert_eq!(
        (cell("entries").as_str(), cell("provisional").as_str()),
        ("1", "1")
    );
    assert_eq!(cell("leverage"), "10");

    let mut no_lev = base.clone();
    no_lev.max_leverage = None;
    assert!(run_record(&c, &d, &no_lev, &labels, 3 * HOUR_MS, 0, None).is_err());
}

#[test]
fn jitter_moves_only_the_first_leg_and_seed_zero_none() {
    let d = data(&[(100.0, 112.0, 100.0, 108.0)]);
    let mut p = params(1, 1000.0);
    let plain = run(&ladder_cfg(), &d, &p).unwrap();
    p.jitter_seed = 3;
    let j = run(&ladder_cfg(), &d, &p).unwrap();
    let e = engine_backtest::jitter(3, "A", 3 * HOUR_MS);
    assert!((j.fills[0].price - 100.0 * (1.0 + e)).abs() < 1e-9);
    assert!(e != 0.0 && e.abs() <= 5e-4);
    assert_eq!(plain.fills[0].price, 100.0);
    // The add rests at its distance from the jittered average.
    assert!((j.fills[1].price - j.fills[0].price * 1.1).abs() < 1e-9);
}

#[test]
fn a_fixed_warm_up_ignores_older_bars() {
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "max_legs": 1 }),
        json!({}),
    );
    // The rise feature needs 2 hours of bars: a 1-hour warm-up sees only
    // hour 2, so hour 1's bar changes nothing and no entry is scored.
    let mut low = data(&[(100.0, 100.0, 100.0, 100.0)]);
    low.bars.get_mut("A").unwrap()[1] = bar(1, 50.0, 50.0, 50.0, 50.0);
    let flat = data(&[(100.0, 100.0, 100.0, 100.0)]);
    let mut p = params(1, 1000.0);
    p.warmup_ms = Some(HOUR_MS);
    let a = run(&c, &low, &p).unwrap();
    let b = run(&c, &flat, &p).unwrap();
    assert_eq!(reasons(&a), reasons(&b));
    p.warmup_ms = None;
    let older = run(&c, &low, &p).unwrap();
    assert_ne!(reasons(&older), reasons(&b));
}

fn spike_cfg(spike: serde_json::Value, exit: serde_json::Value) -> StrategyConfig {
    let mut s =
        json!({ "rise": 0.12, "window_seconds": 540, "check_seconds": 2, "delay_seconds": 4 });
    s.as_object_mut()
        .unwrap()
        .extend(spike.as_object().unwrap().clone());
    let v = json!({
        "version": 1, "name": "t", "side": "short",
        "features": { "rise": { "kind": "rise_from_low", "hours": 2 } },
        "universe": {},
        "score": { "terms": [ { "feature": "rise", "weight": 1.0 } ] },
        "entry": { "top_n": 1, "spike": s },
        "ladder": { "initial": { "quote": 110.0 }, "max_legs": 1 },
        "exit": exit,
        "risk": { "max_positions": 1 }
    });
    StrategyConfig::from_json(&v.to_string()).unwrap()
}

fn trig(minute: i64, price: f64, due_price: f64) -> engine_backtest::TriggerRow {
    let ts = 3 * HOUR_MS + minute * MINUTE_MS + 20_000;
    engine_backtest::TriggerRow {
        ts,
        symbol: "A".into(),
        price,
        change_24h: Some(0.3),
        facts: Default::default(),
        due_ts: ts + 6_000,
        due_price,
    }
}

/// Hour 3 in minutes: flat at 100 to minute 4, 110 in minute 5 (low 100),
/// then falling to 104 in minute 6.
fn spike_minutes() -> Minutes {
    let mut m = vec![(100.0, 100.0, 100.0, 100.0); 5];
    m.push((100.0, 111.0, 100.0, 110.0));
    m.push((110.0, 110.0, 104.0, 104.0));
    m.resize(60, (104.0, 104.0, 104.0, 104.0));
    Minutes(m)
}

#[test]
fn a_trigger_enters_at_its_due_price_and_exits_from_the_next_minute() {
    let c = spike_cfg(json!({}), json!({ "take_profit": 0.05 }));
    let mut d = data(&[(100.0, 111.0, 100.0, 104.0)]);
    // A second trigger on the same symbol while the first is pending is skipped.
    d.triggers = vec![trig(5, 110.0, 110.0), trig(5, 110.0, 110.0)];
    d.triggers[1].ts += 1_000;
    let r = run_with(&c, &d, &params(1, 1000.0), Some(&spike_minutes())).unwrap();
    // Short 1 at 110; minute 5's low of 100 came before the entry, so the
    // take-profit at 104.5 waits for minute 6.
    assert_eq!(
        reasons(&r),
        vec![(Reason::Entry, 110.0), (Reason::TakeProfit, 104.5)]
    );
    assert_eq!(r.fills[0].ts, d.triggers[0].due_ts);
    assert_eq!(r.fills[1].ts, 3 * HOUR_MS + 6 * MINUTE_MS);
    assert_eq!(r.positions_opened, 1);

    // Seed 2 moves the entry by the jitter keyed by the trigger's time.
    let mut p = params(1, 1000.0);
    p.jitter_seed = 2;
    let j = run_with(&c, &d, &p, Some(&spike_minutes())).unwrap();
    let e = engine_backtest::jitter(2, "A", d.triggers[0].ts);
    assert!((j.fills[0].price - 110.0 * (1.0 + e)).abs() < 1e-9);
}

#[test]
fn the_shared_filter_refuses_triggers() {
    let d0 = data(&[(100.0, 111.0, 100.0, 104.0)]);
    let run_one = |c: &StrategyConfig, t: engine_backtest::TriggerRow| {
        let mut d = d0.clone();
        d.triggers = vec![t];
        run_with(c, &d, &params(1, 1000.0), Some(&spike_minutes())).unwrap()
    };
    let c = spike_cfg(json!({ "min_change_24h": 0.5 }), json!({}));
    assert!(run_one(&c, trig(5, 110.0, 110.0)).fills.is_empty());
    let mut unknown = trig(5, 110.0, 110.0);
    unknown.change_24h = None;
    let c = spike_cfg(json!({ "min_change_24h": 0.1 }), json!({}));
    assert!(run_one(&c, unknown).fills.is_empty());
    assert_eq!(run_one(&c, trig(5, 110.0, 110.0)).fills.len(), 1);
    // Up 10% from the lowest bar of the last day: refused at a 5% limit.
    let c = spike_cfg(
        json!({ "max_runup": { "days": 1, "limit": 0.05 } }),
        json!({}),
    );
    let r = run_one(&c, trig(5, 110.0, 110.0));
    assert!(r.fills.is_empty());
    assert_eq!(r.runup_checks_without_minutes, 0);
    let c = spike_cfg(
        json!({ "max_runup": { "days": 1, "limit": 0.2 } }),
        json!({}),
    );
    assert_eq!(run_one(&c, trig(5, 110.0, 110.0)).fills.len(), 1);
}

#[test]
fn triggers_without_minutes_or_bars_are_counted() {
    let c = spike_cfg(
        json!({ "max_runup": { "days": 1, "limit": 0.2 } }),
        json!({}),
    );
    let mut d = data(&[(100.0, 111.0, 100.0, 104.0)]);
    d.triggers = vec![trig(5, 110.0, 110.0)];
    // On the hour bar: the run-up check leaves the trigger's hour out, and
    // the entry fills at its due price after the hour.
    let r = run(&c, &d, &params(1, 1000.0)).unwrap();
    assert_eq!(reasons(&r), vec![(Reason::Entry, 110.0)]);
    assert_eq!(r.runup_checks_without_minutes, 1);
    // A due hour without a bar drops the trigger.
    d.triggers[0].due_ts = 5 * HOUR_MS;
    let r = run(&c, &d, &params(3, 1000.0)).unwrap();
    assert!(r.fills.is_empty());
    assert_eq!(r.dropped_triggers, 1);
    // So does a symbol without any bars.
    d.triggers[0].due_ts = trig(5, 110.0, 110.0).due_ts;
    d.triggers[0].symbol = "Z".into();
    let r = run(&c, &d, &params(1, 1000.0)).unwrap();
    assert!(r.fills.is_empty());
    assert_eq!(r.dropped_triggers, 1);

    let plain = cfg(
        json!({ "initial": { "quote": 100.0 }, "max_legs": 1 }),
        json!({}),
    );
    assert!(run(&plain, &d, &params(1, 1000.0)).is_err());
}

#[test]
fn a_trigger_on_a_symbol_not_walked_opens_after_the_hour() {
    let c = spike_cfg(
        json!({ "min_change_24h": 0.1 }),
        json!({ "take_profit": 0.5 }),
    );
    let c = StrategyConfig::from_json(
        &serde_json::to_string(&c)
            .unwrap()
            .replace("\"quote\":110.0", "\"quote\":1100.0"),
    )
    .unwrap();
    let mut d = data(&[(100.0, 111.0, 100.0, 104.0)]);
    let mut b = d.instruments[0].clone();
    b.symbol = "B".into();
    d.instruments.push(b);
    let mut bars = d.bars["A"].clone();
    bars[3] = bar(3, 100.0, 111.0, 100.0, 110.0);
    d.bars.insert("B".into(), bars);
    // A's trigger is refused (no 24h change) but walks A this hour; B has
    // no minutes, so its entry waits for the hour's end instead of being
    // valued at the previous close for the rest of the walk.
    let mut a = trig(50, 104.0, 104.0);
    a.change_24h = None;
    let mut bt = trig(5, 110.0, 110.0);
    bt.symbol = "B".into();
    d.triggers = vec![bt, a];
    let r = run_with(&c, &d, &params(1, 100.0), Some(&spike_minutes())).unwrap();
    assert_eq!(reasons(&r), vec![(Reason::Entry, 110.0)]);
    assert_eq!(r.fills[0].symbol, "B");
    assert_eq!(r.t_200, None);
}

/// Per-symbol 1m candles of hour 3.
struct MinutesOf(BTreeMap<&'static str, Vec<(f64, f64, f64, f64)>>);

impl IntrabarSource for MinutesOf {
    fn minutes(&self, symbol: &str, hour: Ms) -> Result<Option<Vec<Candle>>, PortError> {
        if hour != 3 * HOUR_MS {
            return Ok(None);
        }
        Ok(self.0.get(symbol).map(|m| {
            m.iter()
                .enumerate()
                .map(|(i, &(o, hi, lo, c))| Candle {
                    ts: hour + i as Ms * MINUTE_MS,
                    open: o,
                    high: hi,
                    low: lo,
                    close: c,
                    turnover: 1.0,
                })
                .collect()
        }))
    }
}

#[test]
fn a_trigger_after_an_earlier_one_fell_due_is_not_pending() {
    let c = spike_cfg(json!({}), json!({ "take_profit": 0.05 }));
    let mut d = data(&[(100.0, 100.0, 95.0, 100.0)]);
    let mut b = d.instruments[0].clone();
    b.symbol = "B".into();
    d.instruments.push(b);
    let bars = d.bars["A"].clone();
    d.bars.insert("B".into(), bars);
    // B holds the only slot from minute 1; its take-profit at 95 fills in
    // minute 6. A's first trigger falls due in minute 5 and finds no slot;
    // the second fired after it fell due, so it is not pending, and opens
    // in minute 6 once B's slot is free.
    let mut tb = trig(1, 110.0, 100.0);
    tb.symbol = "B".into();
    let a1 = trig(5, 110.0, 100.0);
    let mut a2 = trig(5, 110.0, 100.0);
    a2.ts = 3 * HOUR_MS + 5 * MINUTE_MS + 57_000;
    a2.due_ts = a2.ts + 6_000;
    d.triggers = vec![tb, a1, a2.clone()];
    let mut b_min = vec![(100.0, 100.0, 100.0, 100.0); 60];
    b_min[6] = (100.0, 100.0, 95.0, 100.0);
    let m = MinutesOf(BTreeMap::from([
        ("A", vec![(100.0, 100.0, 100.0, 100.0); 60]),
        ("B", b_min),
    ]));
    let r = run_with(&c, &d, &params(1, 1000.0), Some(&m)).unwrap();
    let got: Vec<(&str, Reason, Ms)> = r
        .fills
        .iter()
        .map(|f| (f.symbol.as_str(), f.reason, f.ts))
        .collect();
    assert_eq!(
        got,
        vec![
            ("B", Reason::Entry, d.triggers[0].due_ts),
            ("B", Reason::TakeProfit, 3 * HOUR_MS + 6 * MINUTE_MS),
            ("A", Reason::Entry, a2.due_ts),
        ]
    );
}

#[test]
fn a_trigger_at_or_before_an_earlier_ones_due_time_is_pending() {
    let c = spike_cfg(json!({}), json!({ "take_profit": 0.05 }));
    let mut d = data(&[(100.0, 100.0, 95.0, 100.0)]);
    let mut b = d.instruments[0].clone();
    b.symbol = "B".into();
    d.instruments.push(b);
    let bars = d.bars["A"].clone();
    d.bars.insert("B".into(), bars);
    // As above, but A's second trigger fires at the first one's due time
    // (pending, skipped) or a millisecond after it (judged), and falls due
    // in minute 6, after B's take-profit frees the slot.
    let mut tb = trig(1, 110.0, 100.0);
    tb.symbol = "B".into();
    let a1 = trig(5, 110.0, 100.0);
    let mut b_min = vec![(100.0, 100.0, 100.0, 100.0); 60];
    b_min[6] = (100.0, 100.0, 95.0, 100.0);
    let m = MinutesOf(BTreeMap::from([
        ("A", vec![(100.0, 100.0, 100.0, 100.0); 60]),
        ("B", b_min),
    ]));
    let a_entries = |after: Ms| {
        let mut d = d.clone();
        let mut a2 = a1.clone();
        a2.ts = a1.due_ts + after;
        a2.due_ts = 3 * HOUR_MS + 6 * MINUTE_MS + 3_000;
        d.triggers = vec![tb.clone(), a1.clone(), a2];
        let r = run_with(&c, &d, &params(1, 1000.0), Some(&m)).unwrap();
        r.fills
            .iter()
            .filter(|f| f.symbol == "A" && f.reason == Reason::Entry)
            .count()
    };
    assert_eq!(a_entries(0), 0, "due_ts == ts is still pending");
    assert_eq!(a_entries(1), 1);
}

#[test]
fn an_add_the_margin_refuses_leaves_the_take_profit_of_its_bar() {
    // The bar reaches the add at 110 first, then the take-profit at 95.
    let d = data(&[(100.0, 112.0, 95.0, 108.0)]);
    let mut p = params(1, 100.0);
    let filled = run(&ladder_cfg(), &d, &p).unwrap();
    assert_eq!(
        reasons(&filled),
        vec![(Reason::Entry, 100.0), (Reason::Add, 110.0)]
    );
    // At 1.5 times the equity the add is refused, so the bar's take-profit fills,
    // on the hour bar and in a minute alike.
    p.max_leverage = Some(1.5);
    let m = Minutes(vec![(100.0, 112.0, 95.0, 108.0)]);
    for r in [
        run(&ladder_cfg(), &d, &p).unwrap(),
        run_with(&ladder_cfg(), &d, &p, Some(&m)).unwrap(),
    ] {
        assert_eq!(
            reasons(&r),
            vec![(Reason::Entry, 100.0), (Reason::TakeProfit, 95.0)]
        );
        assert_eq!(r.margin_rejects, 1);
        assert_eq!(r.take_profits_after_refused_adds, 1);
    }
}

fn scale_out_cfg() -> StrategyConfig {
    cfg(
        json!({ "initial": { "quote": 100.0 }, "max_legs": 1 }),
        json!({ "scale_out": { "step": 0.03, "parts": 3, "readd": 0.02 } }),
    )
}

#[test]
fn a_minute_that_reaches_two_parts_takes_both_and_not_the_re_add() {
    // Minute 1 goes down through parts 1 (97) and 2 (94) but not 3 (91);
    // its high of 103 passes the re-add at 102, which is planned only after
    // part 1 filled and so waits for the next minute.
    let d = data(&[(100.0, 103.0, 93.5, 99.0)]);
    let m = Minutes(vec![
        (100.0, 100.0, 100.0, 100.0),
        (100.0, 103.0, 93.5, 99.0),
        (99.0, 99.0, 99.0, 99.0),
    ]);
    let r = run_with(&scale_out_cfg(), &d, &params(1, 1000.0), Some(&m)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![
            (Reason::Entry, 100.0),
            (Reason::TakeProfit, 97.0),
            (Reason::TakeProfit, 94.0)
        ]
    );
    assert!(r.fills[1..].iter().all(|f| f.ts == 3 * HOUR_MS + MINUTE_MS));
    assert!((r.fills[1].qty - 1.0 / 3.0).abs() < 1e-12);
    assert!((r.fills[2].qty - 1.0 / 3.0).abs() < 1e-12);
}

#[test]
fn an_hour_bar_that_reaches_every_part_closes_the_position() {
    let d = data(&[(100.0, 100.0, 90.0, 95.0)]);
    let r = run(&scale_out_cfg(), &d, &params(1, 1000.0)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![
            (Reason::Entry, 100.0),
            (Reason::TakeProfit, 97.0),
            (Reason::TakeProfit, 94.0),
            (Reason::TakeProfit, 91.0)
        ]
    );
    assert_eq!(r.positions_closed, 1);
}

#[test]
fn exits_after_a_trigger_entry_rest_from_its_due_price() {
    // Minute 5 enters at 110 and closes at 104, under the take-profit at
    // 104.5: placed at 110, it fills at its level in minute 6 as maker.
    let c = spike_cfg(json!({}), json!({ "take_profit": 0.05 }));
    let mut d = data(&[(100.0, 111.0, 100.0, 104.0)]);
    d.triggers = vec![trig(5, 110.0, 110.0)];
    let mut m = vec![(100.0, 100.0, 100.0, 100.0); 5];
    m.push((100.0, 111.0, 100.0, 104.0));
    m.resize(60, (104.0, 104.0, 104.0, 104.0));
    let r = run_with(&c, &d, &params(1, 1000.0), Some(&Minutes(m))).unwrap();
    assert_eq!(
        reasons(&r),
        vec![(Reason::Entry, 110.0), (Reason::TakeProfit, 104.5)]
    );
    assert_eq!(r.fills[1].ts, 3 * HOUR_MS + 6 * MINUTE_MS);
}

#[test]
fn a_re_add_rests_from_the_part_that_planned_it() {
    // Minute 1 takes part 1 at 97 and closes at 102.5, past the re-add at
    // 102: placed at 97, the re-add fills at 102 in minute 2 as maker.
    let d = data(&[(100.0, 102.5, 96.9, 102.5)]);
    let m = Minutes(vec![
        (100.0, 100.0, 100.0, 100.0),
        (100.0, 102.5, 96.9, 102.5),
        (102.5, 102.5, 102.5, 102.5),
    ]);
    let r = run_with(&scale_out_cfg(), &d, &params(1, 1000.0), Some(&m)).unwrap();
    assert_eq!(
        reasons(&r)[..3],
        [
            (Reason::Entry, 100.0),
            (Reason::TakeProfit, 97.0),
            (Reason::Add, 102.0)
        ]
    );
    assert_eq!(r.fills[2].ts, 3 * HOUR_MS + 2 * MINUTE_MS);
}

#[test]
fn a_take_profit_planned_by_an_add_rests_from_the_add() {
    // Minute 1 adds at 110 and closes at 99, under the new take-profit at
    // 99.75: none in that minute, then at its level in minute 2 as maker.
    let d = data(&[(100.0, 110.5, 99.0, 99.0)]);
    let m = Minutes(vec![
        (100.0, 100.0, 100.0, 100.0),
        (100.0, 110.5, 99.0, 99.0),
        (99.0, 99.0, 99.0, 99.0),
    ]);
    let r = run_with(&ladder_cfg(), &d, &params(1, 1000.0), Some(&m)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![
            (Reason::Entry, 100.0),
            (Reason::Add, 110.0),
            (Reason::TakeProfit, 99.75)
        ]
    );
    assert_eq!(r.fills[2].ts, 3 * HOUR_MS + 2 * MINUTE_MS);
}

#[test]
fn a_fill_in_an_hours_last_minute_places_the_next_hours_orders() {
    // The add at 110 fills in minute 59, which closes at 99; hour 4 (on its
    // hour bar) takes the take-profit at 99.75 as maker, not at 99 as taker.
    let d = data(&[(100.0, 110.5, 99.0, 99.0), (99.0, 99.0, 99.0, 99.0)]);
    let mut m = vec![(100.0, 100.0, 100.0, 100.0); 59];
    m.push((100.0, 110.5, 99.0, 99.0));
    let r = run_with(&ladder_cfg(), &d, &params(2, 1000.0), Some(&Minutes(m))).unwrap();
    assert_eq!(
        reasons(&r),
        vec![
            (Reason::Entry, 100.0),
            (Reason::Add, 110.0),
            (Reason::TakeProfit, 99.75)
        ]
    );
    assert_eq!(r.fills[2].ts, 4 * HOUR_MS);
}

#[test]
fn a_closed_positions_fill_price_does_not_place_the_next_ones_orders() {
    // Hour 3 takes the profit at 95 and closes at 101; hour 4 enters again
    // at 101, and its take-profit at 95.95 rests from 101, out of reach.
    let c = cfg(
        json!({ "initial": { "quote": 100.0 }, "max_legs": 1 }),
        json!({ "take_profit": 0.05 }),
    );
    let d = data(&[(100.0, 101.0, 94.0, 101.0), (101.0, 101.0, 100.0, 100.0)]);
    let r = run(&c, &d, &params(2, 1000.0)).unwrap();
    assert_eq!(
        reasons(&r),
        vec![
            (Reason::Entry, 100.0),
            (Reason::TakeProfit, 95.0),
            (Reason::Entry, 101.0)
        ]
    );
}
