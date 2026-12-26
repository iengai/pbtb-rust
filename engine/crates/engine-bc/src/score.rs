//! One trial: patch the base config, run the backtest for one stage and
//! split, and score it against the leader.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::{Context, Result, bail};
use engine_backtest::{
    BacktestData, Replay, ReplayBlocks, ReplayFill, Report, SimParams, run_with,
};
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
    /// Name -> `[start, end)` of windows the `perf` stage may run on besides
    /// the splits: history outside the leader's record, loaded on demand.
    #[serde(default)]
    pub perf_windows: BTreeMap<String, [String; 2]>,
    /// Days before the leader's first event that a perf window must also
    /// stay clear of.
    #[serde(default = "default_buffer")]
    pub perf_buffer_days: f64,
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
fn default_buffer() -> f64 {
    60.0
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
    /// The strategy alone, nothing replayed: return, drawdown and entry rate
    /// on a split or a perf window.
    Perf,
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
    /// Share of the split, from its start, to run (0, 1]; null or absent
    /// is the whole split.
    #[serde(default)]
    pub fidelity: Option<f64>,
    /// Replaces `entry.sessions.seed` when the config has sessions.
    #[serde(default)]
    pub seed: Option<u64>,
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
    pub perf_windows: BTreeMap<String, (Ms, Ms)>,
    /// Loads bars for perf windows outside the loaded data.
    pub load: Box<dyn Fn(Ms, Ms) -> Result<BacktestData> + 'a>,
    /// The last perf window's bars, so trials on one window load it once.
    pub perf_cache: RefCell<Option<(String, Rc<BacktestData>)>>,
}

/// Perf windows must end `buffer_days` before the leader's first event: a
/// window inside his record would see the period alignment was fitted on,
/// and data after his record start is kept for tracking him.
pub fn check_perf_windows(
    windows: &BTreeMap<String, (Ms, Ms)>,
    splits: &BTreeMap<String, (Ms, Ms)>,
    leader: &[TradeEvent],
    buffer_days: f64,
) -> Result<()> {
    let clear = leader
        .iter()
        .map(|e| e.ts)
        .min()
        .map(|first| first - (buffer_days * DAY_MS as f64) as Ms);
    for (name, &(a, b)) in windows {
        if a >= b {
            bail!("perf window {name}: start must be before end");
        }
        if splits.contains_key(name) {
            bail!("perf window {name} has a split's name");
        }
        if let Some(clear) = clear
            && b > clear
        {
            bail!("perf window {name} must end {buffer_days} days before the leader's first event");
        }
    }
    Ok(())
}

impl<'a> Scorer<'a> {
    pub fn score(&self, t: &Trial) -> Result<Value> {
        if t.stage == Stage::Perf {
            return self.perf(t);
        }
        let &(a, b) = self
            .splits
            .get(&t.split)
            .with_context(|| format!("unknown split {}", t.split))?;
        let fidelity = t.fidelity.unwrap_or(1.0);
        if !(fidelity > 0.0 && fidelity <= 1.0) {
            bail!("fidelity must be in (0, 1]");
        }
        let b = a + ((b - a) as f64 * fidelity) as Ms;
        let cfg = self.config(t)?;
        // His positions entered in the split, and how many of them the
        // loaded data cannot place (no bar at the entry's hour).
        let entered = self.positions_entered(a, b);
        let placeable: BTreeSet<u64> = entries(&entered)
            .filter(|e| self.has_bar(&e.symbol, e.ts))
            .map(|e| e.pos)
            .collect();
        let dropped = entries(&entered).count() - placeable.len();
        let his: Vec<TradeEvent> = entered
            .into_iter()
            .filter(|e| placeable.contains(&e.pos))
            .collect();
        let mut v = match t.stage {
            Stage::Entry => self.entry_stage(&cfg, a, b, &his)?,
            Stage::Add | Stage::Exit => self.replay_stage(&cfg, t.stage, a, b, &his)?,
            Stage::Perf => unreachable!("perf returns above"),
        };
        if let Some(o) = v.as_object_mut() {
            o.insert("dropped".into(), json!(dropped));
            o.insert("minutes".into(), json!(self.intrabar.is_some()));
        }
        Ok(v)
    }

    fn config(&self, t: &Trial) -> Result<StrategyConfig> {
        let mut cfg_json = self.base.clone();
        for (ptr, v) in &t.params {
            set_pointer(&mut cfg_json, ptr, v.clone())?;
        }
        let mut cfg = StrategyConfig::from_json(&cfg_json.to_string())?;
        if cfg.entry.spike.is_some() {
            anyhow::bail!("entry.spike runs on paper only: the backtest has no ticker snapshots");
        }
        if let (Some(k), Some(s)) = (t.seed, cfg.entry.sessions.as_mut()) {
            s.seed = k;
        }
        Ok(cfg)
    }

    /// The strategy run alone on a split (the loaded data) or a perf window
    /// (loaded on demand). No leader events are used.
    fn perf(&self, t: &Trial) -> Result<Value> {
        let (a, b, data) = if let Some(&(a, b)) = self.splits.get(&t.split) {
            (a, b, None)
        } else if let Some(&(a, b)) = self.perf_windows.get(&t.split) {
            (a, b, Some(self.window_data(&t.split, a, b)?))
        } else {
            bail!("unknown split or perf window {}", t.split);
        };
        if t.fidelity.is_some_and(|f| f != 1.0) {
            bail!("perf runs whole windows; fidelity must be 1 or absent");
        }
        let cfg = self.config(t)?;
        let data = data.as_deref().unwrap_or(&self.data);
        // The window as far as the data reaches; a window with no bars in
        // it would read as a quiet, safe run.
        let covered_end = data
            .bars
            .values()
            .filter_map(|bars| bars.iter().rev().find(|c| c.ts < b).map(|c| c.ts + HOUR_MS))
            .max()
            .unwrap_or(a)
            .min(b);
        if covered_end <= a {
            bail!("no bars inside {}", t.split);
        }
        let r = run_with(&cfg, data, &self.sim(a, b, None)?, self.intrabar)?;
        let ret = r.multiple - 1.0;
        let weeks = (covered_end - a) as f64 / (7 * DAY_MS) as f64;
        let entries = r.positions_opened;
        Ok(json!({
            "objectives": {
                "perf": {
                    "ret": ret,
                    "max_dd": r.max_drawdown,
                    "intrabar_dd": r.worst_intrabar_drawdown,
                    "calmar": (r.max_drawdown > 0.0).then(|| ret / r.max_drawdown),
                    "entries": entries,
                    "entries_per_week": entries as f64 / weeks,
                }
            },
            "covered_end": covered_end,
            "n_events": entries,
            "liquidated": r.liquidated_at.is_some(),
            "minute_hours": r.minute_hours,
            "missing_minutes": r.missing_minutes.len(),
            "minutes": self.intrabar.is_some(),
        }))
    }

    fn window_data(&self, name: &str, a: Ms, b: Ms) -> Result<Rc<BacktestData>> {
        if let Some((n, d)) = self.perf_cache.borrow().as_ref()
            && n == name
        {
            return Ok(Rc::clone(d));
        }
        // Drop the previous window before loading the next one.
        *self.perf_cache.borrow_mut() = None;
        let lo = a - (self.spec.warmup_days * DAY_MS as f64) as Ms;
        let d = Rc::new((self.load)(lo, b)?);
        *self.perf_cache.borrow_mut() = Some((name.to_owned(), Rc::clone(&d)));
        Ok(d)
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
        let mut p = sim_params(&self.spec, start, end)?;
        p.replay = replay;
        Ok(p)
    }

    fn entry_stage(&self, cfg: &StrategyConfig, a: Ms, b: Ms, his: &[TradeEvent]) -> Result<Value> {
        let r = run_with(cfg, &self.data, &self.sim(a, b, None)?, self.intrabar)?;
        let ours = leader::from_fills(&r.fills);
        let tau = (self.spec.entry_tau_hours * HOUR_MS as f64) as Ms;
        let (s, pairs) = entry_overlap(&ours, his, tau);
        // Every leader entry is shifted, so entries from outside the split
        // move into it and the placebo keeps the real entry density.
        let all: Vec<TradeEvent> = entries(&self.leader)
            .filter(|e| self.has_bar(&e.symbol, e.ts))
            .cloned()
            .collect();
        let placebo: Vec<f64> = self
            .spec
            .placebo_days
            .iter()
            .map(|&d| {
                let sh: Vec<TradeEvent> = shifted(&all, d * DAY_MS)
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
        let ours_matched: BTreeSet<u64> = pairs.iter().map(|p| p.0).collect();
        let our_entries: Vec<Value> = entries(&ours)
            .map(|e| json!([e.ts, u8::from(ours_matched.contains(&e.pos))]))
            .collect();
        let mut v = reply(
            "entry",
            &s,
            skill(s.f1, base),
            base,
            json!(hits),
            &r,
            json!({"ours": s.ours, "his": s.his}),
        );
        if let Some(o) = v.as_object_mut() {
            o.insert("our_entries".into(), json!(our_entries));
        }
        Ok(v)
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
        // Each position scaled to the configured first-leg notional.
        let scale: BTreeMap<u64, f64> = entries(his)
            .map(|e| (e.pos, self.spec.replay_first_notional / (e.qty * e.price)))
            .collect();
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
        let mut v = reply(
            name,
            s,
            s.f1,
            0.0,
            json!(hits),
            &r,
            json!({"ours": s.ours, "his": s.his, "positions": per.len()}),
        );
        if let Some(o) = v.as_object_mut() {
            o.insert("replay_skipped".into(), json!(r.replay_skipped));
        }
        Ok(v)
    }

    fn has_bar(&self, symbol: &str, ts: Ms) -> bool {
        let hour = ts.div_euclid(HOUR_MS) * HOUR_MS;
        self.data
            .bars
            .get(symbol)
            .is_some_and(|b| b.binary_search_by_key(&hour, |c| c.ts).is_ok())
    }
}

/// The reply body shared by every stage. `n_events` is the leader's event
/// count for the stage, the number the searcher's `min_events` checks.
fn reply(
    stage: &str,
    s: &StageScore,
    skill_v: f64,
    base: f64,
    hits: Value,
    r: &Report,
    counts: Value,
) -> Value {
    json!({
        "objectives": {
            "skill": {stage: skill_v},
            stage: {"p": s.precision, "r": s.recall, "f1": s.f1},
            "time_err_h": s.dt_median as f64 / HOUR_MS as f64,
            "price_err": s.price_err,
        },
        "baseline": {"skill": {stage: base}},
        "n_events": s.his,
        "counts": counts,
        "hits": hits,
        "liquidated": r.liquidated_at.is_some(),
        "minute_hours": r.minute_hours,
        "missing_minutes": r.missing_minutes.len(),
    })
}

/// The run's `SimParams` from the spec's `sim` fields; the window,
/// balance and replay come from the scorer, not from `sim`.
pub fn sim_params(spec: &Spec, start: Ms, end: Ms) -> Result<SimParams> {
    for k in ["start_ms", "end_ms", "starting_balance", "replay"] {
        if spec.sim.contains_key(k) {
            bail!("spec.sim may not set {k}");
        }
    }
    let mut p = json!({"start_ms": start, "end_ms": end, "starting_balance": spec.balance});
    if let Some(o) = p.as_object_mut() {
        o.extend(spec.sim.clone());
    }
    serde_json::from_value(p).context("spec.sim")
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
            },
            intrabar: None,
            splits: BTreeMap::from([("fit".to_string(), (3 * HOUR_MS, 24 * HOUR_MS))]),
            data_end: 48 * HOUR_MS,
            data_hash: String::new(),
            perf_windows: BTreeMap::new(),
            load: Box::new(|_, _| bail!("no perf data in this test")),
            perf_cache: RefCell::new(None),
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
        assert_eq!(v["objectives"]["exit"]["r"], json!(1.0), "{v}");
        assert_eq!(v["objectives"]["skill"]["exit"], json!(1.0));
        assert_eq!(v["hits"], json!([1]));
        // A wider take-profit never closes inside the run: a miss.
        let v = s
            .score(&trial("exit", json!({"/exit/take_profit": 0.2})))
            .unwrap();
        assert_eq!(v["objectives"]["exit"]["r"], json!(0.0), "{v}");
    }

    #[test]
    fn entry_stage_reports_placebo_and_unknown_splits_fail() {
        let mut ev = vec![his(0, EventKind::Entry, 3, 100.0, 1.0)];
        leader::number_legs(&mut ev);
        let s = scorer(ev);
        let v = s.score(&trial("entry", json!({}))).unwrap();
        assert_eq!(v["n_events"], json!(1), "{v}");
        assert!(v["baseline"]["skill"]["entry"].is_number());
        assert_eq!(v["minutes"], json!(false));
        let mut t = trial("entry", json!({}));
        t.split = "nope".into();
        assert!(s.score(&t).is_err());
    }

    #[test]
    fn placebo_shifts_entries_from_outside_the_split_into_it() {
        // Split is hours 3..24; his in-split entry is at hour 3, a second
        // one a day later, outside the split.
        let mut ev = vec![
            his(0, EventKind::Entry, 3, 100.0, 1.0),
            his(1, EventKind::Entry, 27, 100.0, 1.0),
        ];
        leader::number_legs(&mut ev);
        let mut s = scorer(ev);
        s.spec.placebo_days = vec![-1];
        let v = s.score(&trial("entry", json!({}))).unwrap();
        // Shifted back a day, the outside entry lands where the real one is.
        assert_eq!(
            v["baseline"]["skill"]["entry"], v["objectives"]["entry"]["f1"],
            "{v}"
        );
    }

    #[test]
    fn perf_runs_alone_on_a_split_and_on_a_loaded_window() {
        let mut ev = vec![his(0, EventKind::Entry, 3, 100.0, 1.0)];
        leader::number_legs(&mut ev);
        let mut s = scorer(ev);
        let v = s.score(&trial("perf", json!({}))).unwrap();
        let p = &v["objectives"]["perf"];
        assert!(p["ret"].is_number() && p["max_dd"].is_number(), "{v}");
        assert_eq!(v["n_events"], p["entries"]);
        assert_eq!(v["liquidated"], json!(false));
        // A window outside the loaded data comes from the loader, once.
        let calls = Rc::new(RefCell::new(0));
        let (c, data) = (Rc::clone(&calls), s.data.clone());
        s.load = Box::new(move |_, _| {
            *c.borrow_mut() += 1;
            Ok(data.clone())
        });
        s.perf_windows
            .insert("w".into(), (3 * HOUR_MS, 24 * HOUR_MS));
        let mut t = trial("perf", json!({}));
        t.split = "w".into();
        let a = s.score(&t).unwrap();
        let b = s.score(&t).unwrap();
        assert_eq!(a["objectives"], b["objectives"]);
        assert_eq!(*calls.borrow(), 1);
        assert_eq!(a["covered_end"], json!(24 * HOUR_MS));
        t.split = "nope".into();
        assert!(s.score(&t).is_err());
        t.split = "w".into();
        t.fidelity = Some(0.5);
        assert!(s.score(&t).is_err());
        // A window the data does not reach is an error, not a quiet run.
        s.perf_windows
            .insert("empty".into(), (100 * HOUR_MS, 200 * HOUR_MS));
        t.fidelity = None;
        t.split = "empty".into();
        assert!(s.score(&t).is_err());
    }

    #[test]
    fn perf_windows_must_clear_the_record_and_its_buffer() {
        let ev = vec![his(0, EventKind::Entry, 100 * 24, 100.0, 1.0)];
        let day = |d: i64| d * DAY_MS;
        let none = BTreeMap::new();
        let w = |name: &str, a, b| BTreeMap::from([(name.to_string(), (day(a), day(b)))]);
        assert!(check_perf_windows(&w("a", 0, 30), &none, &ev, 60.0).is_ok());
        assert!(check_perf_windows(&w("b", 0, 50), &none, &ev, 60.0).is_err());
        assert!(check_perf_windows(&w("c", 99, 101), &none, &ev, 0.0).is_err());
        assert!(check_perf_windows(&w("d", 101, 120), &none, &ev, 0.0).is_err());
        assert!(check_perf_windows(&w("e", 5, 1), &none, &[], 0.0).is_err());
        let fit = w("fit", 0, 1);
        assert!(check_perf_windows(&w("fit", 0, 10), &fit, &ev, 0.0).is_err());
    }

    #[test]
    fn entry_replies_list_our_entries_with_their_match() {
        let mut ev = vec![his(0, EventKind::Entry, 3, 100.0, 1.0)];
        leader::number_legs(&mut ev);
        let v = scorer(ev).score(&trial("entry", json!({}))).unwrap();
        let ours = v["our_entries"].as_array().unwrap();
        assert_eq!(
            ours.len() as u64,
            v["counts"]["ours"].as_u64().unwrap(),
            "{v}"
        );
    }

    #[test]
    fn sim_may_not_move_the_window() {
        let mut s = scorer(Vec::new());
        s.spec.sim.insert("end_ms".into(), json!(5));
        assert!(sim_params(&s.spec, 0, 10).is_err());
    }
}
