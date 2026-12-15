//! One trial: patch the base config, run the backtest for one stage and
//! split, and score it against the leader.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use engine_backtest::{BacktestData, Replay, ReplayBlocks, ReplayFill, SimParams, run_with};
use engine_core::domain::market::{DAY_MS, HOUR_MS, Ms};
use engine_core::domain::order::Reason;
use engine_core::domain::strategy::StrategyConfig;
use engine_core::ports::IntrabarSource;
use engine_core::usecase::overlap::{
    ADD_TOLERANCE, EXIT_TOLERANCE, EventKind, StageScore, Tolerance, TradeEvent, entry_overlap,
    position_overlap, shifted, skill,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::leader;

/// The scorer's fixed setup, read once at start.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub leader_events: PathBuf,
    pub base_config: PathBuf,
    pub balance: f64,
    /// Extra `SimParams` fields, e.g. `{"slippage": 0.0005}`.
    #[serde(default)]
    pub sim: Map<String, Value>,
    /// Notional of the leader's first leg once injected; his later legs keep
    /// their ratio to it.
    pub replay_first_notional: f64,
    /// Name -> `[start, end)` as `YYYY-MM-DD` or epoch ms; positions belong
    /// to the split their entry falls in.
    pub splits: BTreeMap<String, [String; 2]>,
    #[serde(default = "default_tau")]
    pub entry_tau_hours: f64,
    #[serde(default = "default_add_tol")]
    pub add_tol: Tolerance,
    #[serde(default = "default_exit_tol")]
    pub exit_tol: Tolerance,
    /// Shifts of the leader's entries, in days, whose mean entry F1 is the
    /// placebo baseline.
    #[serde(default = "default_placebo")]
    pub placebo_days: Vec<i64>,
    #[serde(default = "default_warmup")]
    pub warmup_days: f64,
    /// How long add and exit stages run past the split's end so the
    /// positions entered in it can finish.
    #[serde(default = "default_tail")]
    pub tail_days: f64,
}

fn default_tau() -> f64 {
    6.0
}
fn default_add_tol() -> Tolerance {
    ADD_TOLERANCE
}
fn default_exit_tol() -> Tolerance {
    EXIT_TOLERANCE
}
fn default_placebo() -> Vec<i64> {
    vec![-14, -11, -8, -5, -2, 2, 5, 8, 11, 14]
}
fn default_warmup() -> f64 {
    45.0
}
fn default_tail() -> f64 {
    14.0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Our own entries against his.
    Entry,
    /// His entries replayed; our adds against his.
    Add,
    /// His entries and adds replayed; our exits against his.
    Exit,
}

/// One request line.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trial {
    pub trial_id: Value,
    /// JSON pointer into the base config -> value.
    #[serde(default)]
    pub params: Map<String, Value>,
    pub split: String,
    pub stage: Stage,
    /// Share of the split, from its start, to run (0, 1].
    #[serde(default = "one")]
    pub fidelity: f64,
    /// Replaces `entry.sessions.seed` when the config has sessions.
    #[serde(default)]
    pub seed: Option<u64>,
}

fn one() -> f64 {
    1.0
}

pub struct Scorer<'a> {
    pub spec: Spec,
    pub base: Value,
    pub leader: Vec<TradeEvent>,
    pub data: BacktestData,
    pub intrabar: Option<&'a dyn IntrabarSource>,
    pub splits: BTreeMap<String, (Ms, Ms)>,
    pub data_end: Ms,
    pub data_hash: String,
}

impl Scorer<'_> {
    pub fn score(&self, t: &Trial) -> Result<Value> {
        let &(a, b) = self
            .splits
            .get(&t.split)
            .with_context(|| format!("unknown split {}", t.split))?;
        if !(t.fidelity > 0.0 && t.fidelity <= 1.0) {
            bail!("fidelity must be in (0, 1]");
        }
        let b = a + ((b - a) as f64 * t.fidelity) as Ms;
        let mut cfg_json = self.base.clone();
        for (ptr, v) in &t.params {
            set_pointer(&mut cfg_json, ptr, v.clone())?;
        }
        let mut cfg = StrategyConfig::from_json(&cfg_json.to_string())?;
        if let (Some(k), Some(s)) = (t.seed, cfg.entry.sessions.as_mut()) {
            s.seed = k;
        }
        // His positions entered in the split whose fills the data can place.
        let his_all = self.positions_entered(a, b);
        match t.stage {
            Stage::Entry => self.entry_stage(&cfg, a, b, &his_all),
            Stage::Add | Stage::Exit => self.replay_stage(&cfg, t.stage, a, b, &his_all),
        }
    }

    fn positions_entered(&self, a: Ms, b: Ms) -> Vec<TradeEvent> {
        let ids: BTreeSet<u64> = self
            .leader
            .iter()
            .filter(|e| e.kind == EventKind::Entry && e.ts >= a && e.ts < b)
            .map(|e| e.pos)
            .collect();
        self.leader
            .iter()
            .filter(|e| ids.contains(&e.pos))
            .cloned()
            .collect()
    }

    fn sim(&self, start: Ms, end: Ms, replay: Option<Replay>) -> Result<SimParams> {
        let mut p =
            json!({"start_ms": start, "end_ms": end, "starting_balance": self.spec.balance});
        if let Some(o) = p.as_object_mut() {
            o.extend(self.spec.sim.clone());
        }
        let mut p: SimParams = serde_json::from_value(p).context("sim")?;
        p.replay = replay;
        Ok(p)
    }

    fn entry_stage(&self, cfg: &StrategyConfig, a: Ms, b: Ms, his: &[TradeEvent]) -> Result<Value> {
        let r = run_with(cfg, &self.data, &self.sim(a, b, None)?, self.intrabar)?;
        let ours = leader::from_fills(&r.fills);
        let tau = (self.spec.entry_tau_hours * HOUR_MS as f64) as Ms;
        let (s, pairs) = entry_overlap(&ours, his, tau);
        let placebo: Vec<f64> = self
            .spec
            .placebo_days
            .iter()
            .map(|&d| {
                let sh: Vec<TradeEvent> = shifted(his, d * DAY_MS)
                    .into_iter()
                    .filter(|e| e.ts >= a && e.ts < b)
                    .collect();
                entry_overlap(&ours, &sh, tau).0.f1
            })
            .collect();
        let base = if placebo.is_empty() {
            0.0
        } else {
            placebo.iter().sum::<f64>() / placebo.len() as f64
        };
        let matched: BTreeSet<u64> = pairs.iter().map(|p| p.1).collect();
        let hits = entries(his)
            .map(|e| u8::from(matched.contains(&e.pos)))
            .collect::<Vec<_>>();
        Ok(json!({
            "objectives": {
                "entry_p": s.precision, "entry_r": s.recall, "entry_f1": s.f1,
                "entry_skill": skill(s.f1, base),
                "time_err_h": s.dt_median as f64 / HOUR_MS as f64,
                "price_err": s.price_err,
            },
            "baseline": {"entry_f1_placebo": base},
            "n_events": {"ours": s.ours, "his": s.his},
            "hits": hits,
            "liquidated": r.liquidated_at.is_some(),
            "missing_minutes": r.missing_minutes.len(),
        }))
    }

    fn replay_stage(
        &self,
        cfg: &StrategyConfig,
        stage: Stage,
        a: Ms,
        b: Ms,
        his: &[TradeEvent],
    ) -> Result<Value> {
        let end = (b + (self.spec.tail_days * DAY_MS as f64) as Ms).min(self.data_end);
        let keep_adds = stage == Stage::Exit;
        // Scale each position to the configured first-leg notional; drop
        // positions whose entry the data cannot place.
        let mut scale: BTreeMap<u64, f64> = BTreeMap::new();
        let mut dropped = 0usize;
        for e in entries(his) {
            if self.has_bar(&e.symbol, e.ts) {
                scale.insert(e.pos, self.spec.replay_first_notional / (e.qty * e.price));
            } else {
                dropped += 1;
            }
        }
        // Events after the run's end are unseen; his position then counts
        // as open.
        let his: Vec<TradeEvent> = his
            .iter()
            .filter(|e| scale.contains_key(&e.pos) && e.ts < end)
            .cloned()
            .collect();
        let fills: Vec<ReplayFill> = his
            .iter()
            .filter(|e| match e.kind {
                EventKind::Entry => true,
                EventKind::Add => keep_adds && self.has_bar(&e.symbol, e.ts),
                EventKind::Exit => false,
            })
            .map(|e| ReplayFill {
                ts: e.ts,
                symbol: e.symbol.clone(),
                side: e.side,
                price: e.price,
                qty: e.qty * scale[&e.pos],
                reason: if e.kind == EventKind::Entry {
                    Reason::Entry
                } else {
                    Reason::Add
                },
            })
            .collect();
        let blocks = if keep_adds {
            ReplayBlocks::EntriesAndAdds
        } else {
            ReplayBlocks::Entries
        };
        let p = self.sim(a, end, Some(Replay { fills, blocks }))?;
        let r = run_with(cfg, &self.data, &p, self.intrabar)?;
        let ours = leader::from_fills(&r.fills);
        let (_, pairs) = entry_overlap(&ours, &his, 0);
        let (add, exit, per) = position_overlap(
            &ours,
            &his,
            &pairs,
            self.spec.add_tol,
            self.spec.exit_tol,
            end,
        );
        let (s, name): (&StageScore, &str) = if keep_adds {
            (&exit, "exit")
        } else {
            (&add, "add")
        };
        let hits: Vec<Value> = per
            .iter()
            .map(|ps| {
                if keep_adds {
                    ps.exit_hit.map_or(Value::Null, |h| json!(u8::from(h)))
                } else if ps.adds == 0 {
                    Value::Null
                } else {
                    json!(ps.add_hits as f64 / ps.adds as f64)
                }
            })
            .collect();
        Ok(json!({
            "objectives": {
                format!("{name}_p"): s.precision, format!("{name}_r"): s.recall,
                format!("{name}_f1"): s.f1,
                "time_err_h": s.dt_median as f64 / HOUR_MS as f64,
                "price_err": s.price_err,
            },
            "baseline": Value::Null,
            "n_events": {"ours": s.ours, "his": s.his, "positions": per.len(), "dropped": dropped},
            "hits": hits,
            "replay_skipped": r.replay_skipped,
            "liquidated": r.liquidated_at.is_some(),
            "missing_minutes": r.missing_minutes.len(),
        }))
    }

    fn has_bar(&self, symbol: &str, ts: Ms) -> bool {
        let hour = ts.div_euclid(HOUR_MS) * HOUR_MS;
        self.data
            .bars
            .get(symbol)
            .is_some_and(|b| b.binary_search_by_key(&hour, |c| c.ts).is_ok())
    }
}

fn entries(ev: &[TradeEvent]) -> impl Iterator<Item = &TradeEvent> {
    ev.iter().filter(|e| e.kind == EventKind::Entry)
}

/// Sets `ptr` (a JSON pointer) in `v`, creating objects along the way.
pub fn set_pointer(v: &mut Value, ptr: &str, new: Value) -> Result<()> {
    let Some(rest) = ptr.strip_prefix('/') else {
        bail!("param {ptr} is not a JSON pointer");
    };
    let parts: Vec<String> = rest
        .split('/')
        .map(|p| p.replace("~1", "/").replace("~0", "~"))
        .collect();
    let mut cur = v;
    for (i, p) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        cur = match cur {
            Value::Object(m) => {
                if last {
                    m.insert(p.clone(), new);
                    return Ok(());
                }
                m.entry(p.clone()).or_insert_with(|| json!({}))
            }
            Value::Array(a) => {
                let k: usize = p
                    .parse()
                    .with_context(|| format!("param {ptr}: index {p}"))?;
                let Some(slot) = a.get_mut(k) else {
                    bail!("param {ptr}: index {k} out of range");
                };
                if last {
                    *slot = new;
                    return Ok(());
                }
                slot
            }
            _ => bail!("param {ptr}: {p} is inside a non-container"),
        };
    }
    bail!("param {ptr} is empty")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointers_set_nested_and_array_values() {
        let mut v = json!({"exit": {}, "ladder": {"legs": [{"distance": 0.1}]}});
        set_pointer(&mut v, "/exit/take_profit", json!(0.05)).unwrap();
        set_pointer(&mut v, "/ladder/legs/0/distance", json!(0.2)).unwrap();
        set_pointer(&mut v, "/risk/max_positions", json!(3)).unwrap();
        assert_eq!(v["exit"]["take_profit"], json!(0.05));
        assert_eq!(v["ladder"]["legs"][0]["distance"], json!(0.2));
        assert_eq!(v["risk"]["max_positions"], json!(3));
        assert!(set_pointer(&mut v, "exit", json!(1)).is_err());
        assert!(set_pointer(&mut v, "/ladder/legs/5/distance", json!(1)).is_err());
    }

    use engine_core::domain::market::{Candle, Instrument, Side};

    fn scorer(leader: Vec<TradeEvent>) -> Scorer<'static> {
        let base = json!({
            "version": 1, "name": "t", "side": "short",
            "features": { "rise": { "kind": "rise_from_low", "hours": 2 } },
            "universe": {},
            "score": { "terms": [ { "feature": "rise", "weight": 1.0 } ] },
            "entry": { "top_n": 1 },
            "ladder": { "initial": { "quote": 100.0 }, "legs": [ { "distance": 0.10, "from": "avg_price", "qty_mult": 1.0 } ], "max_legs": 2 },
            "exit": { "take_profit": 0.05 },
            "risk": { "max_positions": 1 }
        });
        let bars: Vec<Candle> = (0..48)
            .map(|h| {
                let low = if h == 11 { 94.0 } else { 100.0 };
                Candle {
                    ts: h * HOUR_MS,
                    open: 100.0,
                    high: 100.0,
                    low,
                    close: 100.0,
                    turnover: 1.0,
                }
            })
            .collect();
        let spec: Spec = serde_json::from_value(json!({
            "leader_events": "x", "base_config": "x", "balance": 1000.0,
            "sim": {"maker_fee": 0.0, "taker_fee": 0.0},
            "replay_first_notional": 100.0,
            "splits": {"fit": ["0", "86400000"]},
            "tail_days": 1.0
        }))
        .unwrap();
        Scorer {
            spec,
            base,
            leader,
            data: BacktestData {
                instruments: vec![Instrument {
                    symbol: "A".into(),
                    listed_ms: 0,
                    min_qty: 0.0,
                }],
                bars: BTreeMap::from([("A".to_string(), bars)]),
            },
            intrabar: None,
            splits: BTreeMap::from([("fit".to_string(), (3 * HOUR_MS, 24 * HOUR_MS))]),
            data_end: 48 * HOUR_MS,
            data_hash: String::new(),
        }
    }

    fn his(pos: u64, kind: EventKind, h: i64, price: f64, qty: f64) -> TradeEvent {
        TradeEvent {
            pos,
            symbol: "A".into(),
            side: Side::Short,
            kind,
            ts: h * HOUR_MS,
            price,
            qty,
            leg: 0,
        }
    }

    fn trial(stage: &str, params: Value) -> Trial {
        serde_json::from_value(
            json!({"trial_id": 1, "split": "fit", "stage": stage, "params": params}),
        )
        .unwrap()
    }

    #[test]
    fn exit_stage_scores_our_take_profit_against_his_exit() {
        let mut ev = vec![
            his(0, EventKind::Entry, 10, 100.0, 2.0),
            his(0, EventKind::Exit, 12, 95.0, 2.0),
        ];
        leader::number_legs(&mut ev);
        let s = scorer(ev);
        let v = s.score(&trial("exit", json!({}))).unwrap();
        assert_eq!(v["objectives"]["exit_r"], json!(1.0), "{v}");
        assert_eq!(v["hits"], json!([1]));
        // A wider take-profit never closes inside the run: a miss.
        let v = s
            .score(&trial("exit", json!({"/exit/take_profit": 0.2})))
            .unwrap();
        assert_eq!(v["objectives"]["exit_r"], json!(0.0), "{v}");
    }

    #[test]
    fn entry_stage_reports_placebo_and_unknown_splits_fail() {
        let mut ev = vec![his(0, EventKind::Entry, 3, 100.0, 1.0)];
        leader::number_legs(&mut ev);
        let s = scorer(ev);
        let v = s.score(&trial("entry", json!({}))).unwrap();
        assert_eq!(v["n_events"]["his"], json!(1), "{v}");
        assert!(v["baseline"]["entry_f1_placebo"].is_number());
        let mut t = trial("entry", json!({}));
        t.split = "nope".into();
        assert!(s.score(&t).is_err());
    }
}
