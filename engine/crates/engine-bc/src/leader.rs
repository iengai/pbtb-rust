//! Leader events (`leader_events.jsonl`) and our fills as positions.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use engine_core::domain::market::{Ms, Side};
use engine_core::ports::Fill;
use engine_core::usecase::overlap::{EventKind, TradeEvent};
use serde::Deserialize;
use serde_json::Value;

/// One line of `leader_events.jsonl`. `leg_idx`, `leader`, `regime_id` and
/// `source` are informational; legs are recounted from fill order.
#[derive(Deserialize)]
struct Line {
    pos_id: Value,
    symbol: String,
    side: Side,
    kind: EventKind,
    ts_ms: Ms,
    price: f64,
    qty: f64,
}

/// The leader's events, legs numbered from 0 per position by time.
pub fn read(path: &Path) -> Result<Vec<TradeEvent>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    parse(&text)
}

pub fn parse(text: &str) -> Result<Vec<TradeEvent>> {
    let mut ids: BTreeMap<String, u64> = BTreeMap::new();
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let l: Line = serde_json::from_str(line).with_context(|| format!("line {}", n + 1))?;
        if !(l.price > 0.0 && l.qty > 0.0) {
            bail!("line {}: price and qty must be > 0", n + 1);
        }
        let key = match &l.pos_id {
            Value::String(s) => s.clone(),
            Value::Number(x) => x.to_string(),
            _ => bail!("line {}: pos_id must be a string or number", n + 1),
        };
        let next = ids.len() as u64;
        let pos = *ids.entry(key).or_insert(next);
        out.push(TradeEvent {
            pos,
            symbol: l.symbol,
            side: l.side,
            kind: l.kind,
            ts: l.ts_ms,
            price: l.price,
            qty: l.qty,
            leg: 0,
        });
    }
    number_legs(&mut out);
    // Each position opens once, with its entry first.
    let mut seen: BTreeMap<u64, bool> = BTreeMap::new();
    for e in &out {
        let opened = seen.entry(e.pos).or_insert(false);
        match (e.kind, *opened) {
            (EventKind::Entry, false) => *opened = true,
            (EventKind::Entry, true) => bail!("position {} has two entries", e.pos),
            (_, false) => bail!("position {} has a fill before its entry", e.pos),
            _ => {}
        }
    }
    Ok(out)
}

/// Sorts by time and numbers each position's opening fills 0, 1, ...
pub fn number_legs(events: &mut [TradeEvent]) {
    events.sort_by_key(|e| (e.ts, e.kind != EventKind::Entry));
    let mut legs: BTreeMap<u64, u32> = BTreeMap::new();
    for e in events.iter_mut() {
        if e.kind != EventKind::Exit {
            let k = legs.entry(e.pos).or_insert(0);
            e.leg = *k;
            *k += 1;
        }
    }
}

/// Our backtest fills as positions: a fill on a flat symbol opens one, an
/// opening fill on a held one adds, closing fills exit until it is flat.
pub fn from_fills(fills: &[Fill]) -> Vec<TradeEvent> {
    let mut open: BTreeMap<&str, (u64, f64)> = BTreeMap::new();
    let mut next = 0u64;
    let mut out = Vec::new();
    for f in fills {
        let opening = f.order_side == f.side.opening();
        let (kind, pos) = match (opening, open.get_mut(f.symbol.as_str())) {
            (true, None) => {
                next += 1;
                open.insert(&f.symbol, (next, f.qty));
                (EventKind::Entry, next)
            }
            (true, Some((pos, qty))) => {
                *qty += f.qty;
                (EventKind::Add, *pos)
            }
            (false, Some((pos, qty))) => {
                let pos = *pos;
                *qty -= f.qty;
                if *qty <= 1e-12 * f.qty.max(1.0) {
                    open.remove(f.symbol.as_str());
                }
                (EventKind::Exit, pos)
            }
            (false, None) => continue,
        };
        out.push(TradeEvent {
            pos,
            symbol: f.symbol.clone(),
            side: f.side,
            kind,
            ts: f.ts,
            price: f.price,
            qty: f.qty,
            leg: 0,
        });
    }
    number_legs(&mut out);
    out
}

/// Per closed leader position: `[profit share, hold hours, legs, first-leg
/// notional]` with the position's entry time, in entry order.
pub fn position_features(events: &[TradeEvent]) -> Vec<(Ms, Vec<f64>)> {
    let mut by: BTreeMap<u64, Vec<&TradeEvent>> = BTreeMap::new();
    for e in events {
        by.entry(e.pos).or_default().push(e);
    }
    let mut out: Vec<(Ms, Vec<f64>)> = by
        .values()
        .filter_map(|ev| {
            let entry = ev.iter().find(|e| e.kind == EventKind::Entry)?;
            let (mut oq, mut on, mut cq, mut cn, mut legs, mut last) =
                (0.0, 0.0, 0.0, 0.0, 0.0, entry.ts);
            for e in ev {
                if e.kind == EventKind::Exit {
                    cq += e.qty;
                    cn += e.qty * e.price;
                    last = last.max(e.ts);
                } else {
                    oq += e.qty;
                    on += e.qty * e.price;
                    legs += 1.0;
                }
            }
            if cq < oq * (1.0 - 1e-9) {
                return None;
            }
            let (avg_in, avg_out) = (on / oq, cn / cq);
            let profit = entry.side.sign() * (avg_out - avg_in) / avg_in;
            let hold_h = (last - entry.ts) as f64 / 3_600_000.0;
            Some((
                entry.ts,
                vec![profit, hold_h, legs, entry.qty * entry.price],
            ))
        })
        .collect();
    out.sort_by_key(|r| r.0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::domain::market::OrderSide;
    use engine_core::domain::order::Reason;

    #[test]
    fn parses_lines_and_numbers_legs() {
        let text = r#"
{"leader":"pi","pos_id":"x","symbol":"A","side":"short","kind":"add","ts_ms":20,"price":110,"qty":1,"leg_idx":7}
{"leader":"pi","pos_id":"x","symbol":"A","side":"short","kind":"entry","ts_ms":10,"price":100,"qty":1}
{"pos_id":"x","symbol":"A","side":"short","kind":"exit","ts_ms":30,"price":96,"qty":2}
"#;
        let ev = parse(text).unwrap();
        assert_eq!(ev.len(), 3);
        assert_eq!((ev[0].kind, ev[0].leg), (EventKind::Entry, 0));
        assert_eq!((ev[1].kind, ev[1].leg), (EventKind::Add, 1));
        let f = position_features(&ev);
        assert_eq!(f.len(), 1);
        assert!((f[0].1[0] - (105.0 - 96.0) / 105.0).abs() < 1e-12);
        assert!(parse(r#"{"pos_id":1,"symbol":"A","side":"short","kind":"entry","ts_ms":1,"price":0,"qty":1}"#).is_err());
        let add_first = r#"{"pos_id":1,"symbol":"A","side":"short","kind":"add","ts_ms":1,"price":1,"qty":1}
{"pos_id":1,"symbol":"A","side":"short","kind":"entry","ts_ms":2,"price":1,"qty":1}"#;
        assert!(parse(add_first).is_err());
    }

    fn fill(ts: Ms, os: OrderSide, qty: f64, price: f64) -> Fill {
        Fill {
            ts,
            symbol: "A".into(),
            side: Side::Short,
            order_side: os,
            qty,
            price,
            fee: 0.0,
            reason: Reason::Entry,
        }
    }

    #[test]
    fn fills_become_positions() {
        let ev = from_fills(&[
            fill(1, OrderSide::Sell, 1.0, 100.0),
            fill(2, OrderSide::Sell, 1.0, 110.0),
            fill(3, OrderSide::Buy, 2.0, 99.0),
            fill(4, OrderSide::Sell, 1.0, 100.0),
        ]);
        let kinds: Vec<_> = ev.iter().map(|e| (e.pos, e.kind, e.leg)).collect();
        assert_eq!(
            kinds,
            vec![
                (1, EventKind::Entry, 0),
                (1, EventKind::Add, 1),
                (1, EventKind::Exit, 0),
                (2, EventKind::Entry, 0)
            ]
        );
    }
}
