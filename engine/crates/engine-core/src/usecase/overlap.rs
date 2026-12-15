//! Trade-by-trade overlap between two traders' positions, stage by stage.
//!
//! Used to score how closely a strategy reproduces a leader's recorded
//! behaviour. Entries are matched one-to-one in time per symbol and side;
//! adds and exits are compared inside paired positions (a position of ours
//! paired with the leader's by its entry), which is how they are scored when
//! the backtest replays the leader's entries.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::domain::market::{HOUR_MS, Ms, Side};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Entry,
    Add,
    Exit,
}

/// One fill of one position. `pos` identifies the position within its
/// trader's events; `leg` counts opening fills from 0 (the entry).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TradeEvent {
    pub pos: u64,
    pub symbol: String,
    pub side: Side,
    pub kind: EventKind,
    pub ts: Ms,
    pub price: f64,
    pub qty: f64,
    pub leg: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tolerance {
    /// Largest |ln(ours / his)| of a price hit.
    pub price: f64,
    /// Largest |Δt| of a time hit.
    pub time: Ms,
    /// For exits: the time tolerance is at least this share of the leader's
    /// holding time.
    #[serde(default)]
    pub hold_frac: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StageScore {
    /// Events of ours and of the leader that could be matched.
    pub ours: usize,
    pub his: usize,
    pub hits: usize,
    pub precision: f64,
    pub recall: f64,
    pub f1: f64,
    /// Median and 90th percentile |Δt| of hits, ms.
    pub dt_median: Ms,
    pub dt_p90: Ms,
    /// Median |ln(ours / his)| of hits.
    pub price_err: f64,
}

/// One leader position and what the strategy did with it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PositionScore {
    pub his_pos: u64,
    /// The paired position of ours, if any.
    pub ours: Option<u64>,
    pub entry_hit: bool,
    /// The leader's adds and how many of them we matched.
    pub adds: usize,
    pub add_hits: usize,
    /// `None` when either side's position is still open.
    pub exit_hit: Option<bool>,
}

/// Indices into `ours` and `his` (both sorted ascending) matched one-to-one
/// with |Δt| <= `tau`, without crossing: the most pairs, and of those the
/// smallest total |Δt|. Takes O(len(ours) * len(his)) memory.
pub fn match_times(ours: &[Ms], his: &[Ms], tau: Ms) -> Vec<(usize, usize)> {
    let (n, m) = (ours.len(), his.len());
    // best[i][j] over ours[..i], his[..j]: (pairs, -total |Δt|).
    let mut best = vec![vec![(0usize, 0i64); m + 1]; n + 1];
    for i in 1..=n {
        for j in 1..=m {
            let mut b = best[i - 1][j].max(best[i][j - 1]);
            let dt = (ours[i - 1] - his[j - 1]).abs();
            if dt <= tau {
                let (c, s) = best[i - 1][j - 1];
                b = b.max((c + 1, s - dt));
            }
            best[i][j] = b;
        }
    }
    let mut out = Vec::new();
    let (mut i, mut j) = (n, m);
    while i > 0 && j > 0 {
        let dt = (ours[i - 1] - his[j - 1]).abs();
        let (c, s) = best[i - 1][j - 1];
        if dt <= tau && best[i][j] == (c + 1, s - dt) {
            out.push((i - 1, j - 1));
            i -= 1;
            j -= 1;
        } else if best[i][j] == best[i - 1][j] {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    out.reverse();
    out
}

/// Entries matched per symbol and side within `tau`; returns the score and
/// the matched `(our pos, his pos)` pairs.
pub fn entry_overlap(
    ours: &[TradeEvent],
    his: &[TradeEvent],
    tau: Ms,
) -> (StageScore, Vec<(u64, u64)>) {
    let (go, gh) = (entries(ours), entries(his));
    let mut pairs = Vec::new();
    let mut dts = Vec::new();
    let mut errs = Vec::new();
    for (key, h) in &gh {
        let Some(o) = go.get(key) else { continue };
        let to: Vec<Ms> = o.iter().map(|e| e.ts).collect();
        let th: Vec<Ms> = h.iter().map(|e| e.ts).collect();
        for (a, b) in match_times(&to, &th, tau) {
            pairs.push((o[a].pos, h[b].pos));
            dts.push((to[a] - th[b]).abs());
            errs.push(log_err(o[a].price, h[b].price));
        }
    }
    let n_ours = go.values().map(Vec::len).sum();
    let n_his = gh.values().map(Vec::len).sum();
    (score(n_ours, n_his, &mut dts, &mut errs), pairs)
}

type Entries<'a> = BTreeMap<(String, Side), Vec<&'a TradeEvent>>;

/// Entries per symbol and side, by time.
fn entries(ev: &[TradeEvent]) -> Entries<'_> {
    let mut g: Entries<'_> = BTreeMap::new();
    for e in ev.iter().filter(|e| e.kind == EventKind::Entry) {
        g.entry((e.symbol.clone(), e.side)).or_default().push(e);
    }
    for v in g.values_mut() {
        v.sort_by_key(|e| e.ts);
    }
    g
}

/// Adds and exits inside the positions `pairs` links. Adds match by leg
/// index, each of ours at most once; an exit is the position's last closing
/// fill at the quantity-weighted price of all its closing fills. A leader
/// exit our position has not matched by `end` is a miss, unless its
/// tolerance reaches past `end`; a leader position still open is censored.
pub fn position_overlap(
    ours: &[TradeEvent],
    his: &[TradeEvent],
    pairs: &[(u64, u64)],
    add_tol: Tolerance,
    exit_tol: Tolerance,
    end: Ms,
) -> (StageScore, StageScore, Vec<PositionScore>) {
    let po = positions(ours);
    let ph = positions(his);
    let partner: BTreeMap<u64, u64> = pairs.iter().map(|&(o, h)| (h, o)).collect();
    let mut add = Counts::default();
    let mut exit = Counts::default();
    let mut per = Vec::new();
    for (&hp, h) in &ph {
        let o = partner.get(&hp).and_then(|op| po.get(op));
        let mut ps = PositionScore {
            his_pos: hp,
            ours: partner.get(&hp).copied(),
            entry_hit: o.is_some(),
            adds: h.adds.len(),
            add_hits: 0,
            exit_hit: None,
        };
        let Some(o) = o else {
            per.push(ps);
            continue;
        };
        add.ours += o.adds.len();
        add.his += h.adds.len();
        let mut used = vec![false; o.adds.len()];
        for hl in &h.adds {
            let Some(k) = (0..o.adds.len()).find(|&k| !used[k] && o.adds[k].leg == hl.leg) else {
                continue;
            };
            let ol = o.adds[k];
            let dt = (ol.ts - hl.ts).abs();
            let err = log_err(ol.price, hl.price);
            if dt <= add_tol.time && err <= add_tol.price {
                used[k] = true;
                ps.add_hits += 1;
                add.dts.push(dt);
                add.errs.push(err);
            }
        }
        if let Some((ht, hpx)) = h.exit {
            let hold = ht - h.entry_ts;
            let tol = exit_tol.time.max((exit_tol.hold_frac * hold as f64) as Ms);
            match o.exit {
                Some((ot, opx)) => {
                    exit.ours += 1;
                    exit.his += 1;
                    let dt = (ot - ht).abs();
                    let err = log_err(opx, hpx);
                    let hit = dt <= tol && err <= exit_tol.price;
                    if hit {
                        exit.dts.push(dt);
                        exit.errs.push(err);
                    }
                    ps.exit_hit = Some(hit);
                }
                None if ht + tol < end => {
                    exit.his += 1;
                    ps.exit_hit = Some(false);
                }
                None => {}
            }
        }
        per.push(ps);
    }
    (add.score(), exit.score(), per)
}

/// Skill over a placebo: 0 at the placebo's level, 1 at a perfect score.
pub fn skill(metric: f64, placebo: f64) -> f64 {
    if placebo >= 1.0 {
        0.0
    } else {
        (metric - placebo) / (1.0 - placebo)
    }
}

/// `events` with every timestamp moved by `by`; a placebo for timing skill.
pub fn shifted(events: &[TradeEvent], by: Ms) -> Vec<TradeEvent> {
    events
        .iter()
        .map(|e| TradeEvent {
            ts: e.ts + by,
            ..e.clone()
        })
        .collect()
}

/// The default exit time tolerance: an hour, or a tenth of the hold.
pub const EXIT_TOLERANCE: Tolerance = Tolerance {
    price: 0.01,
    time: HOUR_MS,
    hold_frac: 0.1,
};

/// The default add tolerance: 1% in price, an hour in time.
pub const ADD_TOLERANCE: Tolerance = Tolerance {
    price: 0.01,
    time: HOUR_MS,
    hold_frac: 0.0,
};

struct Position<'a> {
    entry_ts: Ms,
    adds: Vec<&'a TradeEvent>,
    /// Last closing time and quantity-weighted closing price, once closed.
    exit: Option<(Ms, f64)>,
}

fn positions(events: &[TradeEvent]) -> BTreeMap<u64, Position<'_>> {
    let mut by: BTreeMap<u64, Vec<&TradeEvent>> = BTreeMap::new();
    for e in events {
        by.entry(e.pos).or_default().push(e);
    }
    by.into_iter()
        .filter_map(|(pos, mut ev)| {
            ev.sort_by_key(|e| e.ts);
            let entry_ts = ev.iter().find(|e| e.kind == EventKind::Entry)?.ts;
            let opened: f64 = ev
                .iter()
                .filter(|e| e.kind != EventKind::Exit)
                .map(|e| e.qty)
                .sum();
            let exits: Vec<&&TradeEvent> =
                ev.iter().filter(|e| e.kind == EventKind::Exit).collect();
            let closed: f64 = exits.iter().map(|e| e.qty).sum();
            let exit = (!exits.is_empty() && closed >= opened * (1.0 - 1e-9)).then(|| {
                let px = exits.iter().map(|e| e.qty * e.price).sum::<f64>() / closed;
                (exits[exits.len() - 1].ts, px)
            });
            Some((
                pos,
                Position {
                    entry_ts,
                    adds: ev
                        .into_iter()
                        .filter(|e| e.kind == EventKind::Add)
                        .collect(),
                    exit,
                },
            ))
        })
        .collect()
}

#[derive(Default)]
struct Counts {
    ours: usize,
    his: usize,
    dts: Vec<Ms>,
    errs: Vec<f64>,
}

impl Counts {
    fn score(mut self) -> StageScore {
        score(self.ours, self.his, &mut self.dts, &mut self.errs)
    }
}

fn score(ours: usize, his: usize, dts: &mut [Ms], errs: &mut [f64]) -> StageScore {
    let hits = dts.len();
    let ratio = |a: usize, b: usize| if b == 0 { 0.0 } else { a as f64 / b as f64 };
    let precision = ratio(hits, ours);
    let recall = ratio(hits, his);
    let f1 = if precision + recall > 0.0 {
        2.0 * precision * recall / (precision + recall)
    } else {
        0.0
    };
    dts.sort_unstable();
    errs.sort_by(f64::total_cmp);
    let q = |n: usize, p: f64| ((n as f64 - 1.0) * p).round() as usize;
    StageScore {
        ours,
        his,
        hits,
        precision,
        recall,
        f1,
        dt_median: dts.get(q(hits, 0.5)).copied().unwrap_or(0),
        dt_p90: dts.get(q(hits, 0.9)).copied().unwrap_or(0),
        price_err: errs.get(q(hits, 0.5)).copied().unwrap_or(0.0),
    }
}

fn log_err(a: f64, b: f64) -> f64 {
    if a > 0.0 && b > 0.0 {
        (a / b).ln().abs()
    } else {
        f64::INFINITY
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const END: Ms = 1000 * HOUR_MS;

    fn ev(pos: u64, kind: EventKind, h: f64, price: f64, qty: f64, leg: u32) -> TradeEvent {
        TradeEvent {
            pos,
            symbol: "A".into(),
            side: Side::Short,
            kind,
            ts: (h * HOUR_MS as f64) as Ms,
            price,
            qty,
            leg,
        }
    }

    #[test]
    fn match_times_prefers_more_pairs_then_closer_ones() {
        // Greedy nearest would take 10-9 and leave 12 unmatched.
        assert_eq!(match_times(&[10, 12], &[9, 11], 2), vec![(0, 0), (1, 1)]);
        // One of ours, two candidates: the closer one wins.
        assert_eq!(match_times(&[10], &[7, 11], 5), vec![(0, 1)]);
        assert!(match_times(&[0], &[10], 5).is_empty());
        assert!(match_times(&[], &[1], 5).is_empty());
    }

    #[test]
    fn entries_match_per_symbol_and_side() {
        let ours = vec![
            ev(1, EventKind::Entry, 0.0, 100.0, 1.0, 0),
            ev(2, EventKind::Entry, 30.0, 100.0, 1.0, 0),
        ];
        let mut other = ev(9, EventKind::Entry, 0.0, 100.0, 1.0, 0);
        other.symbol = "B".into();
        let his = vec![ev(7, EventKind::Entry, 2.0, 101.0, 1.0, 0), other];
        let (s, pairs) = entry_overlap(&ours, &his, 6 * HOUR_MS);
        assert_eq!(pairs, vec![(1, 7)]);
        assert_eq!((s.ours, s.his, s.hits), (2, 2, 1));
        assert!((s.precision - 0.5).abs() < 1e-12 && (s.recall - 0.5).abs() < 1e-12);
        assert_eq!(s.dt_median, 2 * HOUR_MS);
        assert!((s.price_err - (101.0f64 / 100.0).ln()).abs() < 1e-12);
    }

    #[test]
    fn adds_match_by_leg_and_exits_by_vwap_within_hold_share() {
        let his = vec![
            ev(7, EventKind::Entry, 0.0, 100.0, 1.0, 0),
            ev(7, EventKind::Add, 5.0, 110.0, 1.0, 1),
            ev(7, EventKind::Add, 9.0, 115.0, 2.0, 2),
            ev(7, EventKind::Exit, 20.0, 100.0, 2.0, 0),
            ev(7, EventKind::Exit, 30.0, 104.0, 2.0, 0),
        ];
        let ours = vec![
            ev(1, EventKind::Entry, 0.0, 100.0, 1.0, 0),
            ev(1, EventKind::Add, 5.5, 110.5, 1.0, 1),
            ev(1, EventKind::Add, 6.0, 112.0, 2.0, 2),
            // Two hours late, inside a tenth of the 30h hold.
            ev(1, EventKind::Exit, 32.0, 102.5, 4.0, 0),
        ];
        let (add, exit, per) =
            position_overlap(&ours, &his, &[(1, 7)], ADD_TOLERANCE, EXIT_TOLERANCE, END);
        assert_eq!((add.ours, add.his, add.hits), (2, 2, 1));
        assert_eq!((exit.hits, exit.his), (1, 1));
        assert_eq!(per[0].add_hits, 1);
        assert_eq!(per[0].exit_hit, Some(true));
    }

    #[test]
    fn open_positions_are_censored_and_unpaired_ones_miss() {
        let his = vec![
            ev(7, EventKind::Entry, 0.0, 100.0, 1.0, 0),
            ev(8, EventKind::Entry, 1.0, 100.0, 1.0, 0),
            ev(8, EventKind::Exit, 3.0, 96.0, 1.0, 0),
        ];
        let ours = vec![ev(1, EventKind::Entry, 0.0, 100.0, 1.0, 0)];
        let (_, exit, per) =
            position_overlap(&ours, &his, &[(1, 7)], ADD_TOLERANCE, EXIT_TOLERANCE, END);
        assert_eq!(exit.his, 0);
        assert_eq!(per[0].exit_hit, None);
        assert!(!per[1].entry_hit && per[1].ours.is_none());
    }

    #[test]
    fn skill_is_zero_at_placebo_and_one_at_perfect() {
        assert_eq!(skill(0.2, 0.2), 0.0);
        assert_eq!(skill(1.0, 0.2), 1.0);
        assert!(skill(0.1, 0.2) < 0.0);
        let s = shifted(&[ev(1, EventKind::Entry, 1.0, 1.0, 1.0, 0)], HOUR_MS);
        assert_eq!(s[0].ts, 2 * HOUR_MS);
    }

    #[test]
    fn each_of_our_adds_matches_once() {
        let his = vec![
            ev(7, EventKind::Entry, 0.0, 100.0, 1.0, 0),
            ev(7, EventKind::Add, 5.0, 110.0, 1.0, 1),
            ev(7, EventKind::Add, 5.2, 110.0, 1.0, 1),
        ];
        let ours = vec![
            ev(1, EventKind::Entry, 0.0, 100.0, 1.0, 0),
            ev(1, EventKind::Add, 5.0, 110.0, 1.0, 1),
        ];
        let (add, _, _) =
            position_overlap(&ours, &his, &[(1, 7)], ADD_TOLERANCE, EXIT_TOLERANCE, END);
        assert_eq!((add.ours, add.his, add.hits), (1, 2, 1));
        assert!(add.precision <= 1.0);
    }

    #[test]
    fn leader_exit_we_never_made_is_a_miss_unless_near_the_end() {
        let his = vec![
            ev(7, EventKind::Entry, 0.0, 100.0, 1.0, 0),
            ev(7, EventKind::Exit, 10.0, 96.0, 1.0, 0),
        ];
        // Ours partly closed only: still open.
        let ours = vec![
            ev(1, EventKind::Entry, 0.0, 100.0, 1.0, 0),
            ev(1, EventKind::Exit, 10.0, 96.0, 0.5, 0),
        ];
        let (_, exit, per) =
            position_overlap(&ours, &his, &[(1, 7)], ADD_TOLERANCE, EXIT_TOLERANCE, END);
        assert_eq!((exit.ours, exit.his, exit.hits), (0, 1, 0));
        assert_eq!(per[0].exit_hit, Some(false));
        let (_, exit, per) = position_overlap(
            &ours,
            &his,
            &[(1, 7)],
            ADD_TOLERANCE,
            EXIT_TOLERANCE,
            10 * HOUR_MS + 30 * 60_000,
        );
        assert_eq!(exit.his, 0);
        assert_eq!(per[0].exit_hit, None);
    }

    #[test]
    fn no_hits_score_zero() {
        let s = score(3, 2, &mut [], &mut []);
        assert_eq!(
            (s.precision, s.recall, s.f1, s.dt_median),
            (0.0, 0.0, 0.0, 0)
        );
    }

    #[test]
    fn equal_matchings_give_one_valid_answer() {
        // 10 is 1 from both 9 and 11: either pairing has the same cost.
        let m = match_times(&[10], &[9, 11], 2);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].0, 0);
    }
}
