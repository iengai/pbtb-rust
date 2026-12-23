//! Engine output -> cancel/create plan (docs/RECONCILE_SPEC.md sections 1-2,
//! "minimal faithful subset" 4.1).
//!
//! Given the engine's executable orders, the positions, the open orders and
//! the per-side `PB_modes`, produce the ordered, batched lists of orders to
//! cancel and to create exactly as `calc_orders_to_cancel_and_create` does:
//! conversion with reduce-only trimming, open-order normalisation, exact
//! 8-key matching, mode filters, tolerance matching (maximum-cardinality),
//! market-distance sorting, cancel batch limit, cancel-first barrier and the
//! recent-execution guard. `admit_and_cap` applies the order churn gate
//! admission and the create batch limit; the pre-create market snapshot
//! filter (`market_filter.rs`) runs between the two, as in Python.

use crate::churn::ChurnGate;
use passivbot_rust::types::OrderType;
use pb_exchange_bybit::{OpenOrder, PositionSide, Side};
use std::collections::{BTreeMap, HashSet};
use strum::IntoEnumIterator;

pub const CUSTOM_ID_MAX_LEN: usize = 36;

/// One planned exchange action derived from an engine order.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedOrder {
    pub symbol: String,
    pub side: Side,
    pub pside: PositionSide,
    pub qty: f64,
    pub price: f64,
    pub order_type: String,
    pub reduce_only: bool,
    pub market: bool,
    pub risk_critical: bool,
}

/// Bot-side order (a resting open order or a planned create), normalised the
/// way `snapshot_actual_orders` / `to_executable_orders` do.
#[derive(Debug, Clone, PartialEq)]
pub struct OrderRec {
    pub symbol: String,
    pub side: Side,
    pub pside: PositionSide,
    pub qty: f64,
    pub price: f64,
    pub reduce_only: bool,
    /// `true` = limit, `false` = market (open orders are always limit here).
    pub limit: bool,
    /// Snake order type from the custom id / engine, `"unknown"` otherwise.
    pub pb_order_type: String,
    pub risk_critical: bool,
    /// `_churn_evidence` set by `ChurnGate::evaluate` (planned creates only).
    pub churn_evidenced: bool,
    /// `_churn_gate_market_distance`: signed `order_market_diff` against the
    /// pre-create market snapshot, set by the market-distance filter
    /// (`market_filter.rs`) and read by the churn admission.
    pub market_distance: Option<f64>,
    /// Exchange id (open orders only).
    pub id: Option<String>,
    pub custom_id: Option<String>,
}

impl OrderRec {
    fn cohort(&self) -> (String, PositionSide, Side, bool, bool, String) {
        (
            self.symbol.clone(),
            self.pside,
            self.side,
            self.reduce_only,
            self.limit,
            self.pb_order_type.clone(),
        )
    }

    fn exact_key(&self) -> (String, Side, PositionSide, bool, bool, String, u64, u64) {
        (
            self.symbol.clone(),
            self.side,
            self.pside,
            self.reduce_only,
            self.limit,
            self.pb_order_type.clone(),
            self.qty.to_bits(),
            self.price.to_bits(),
        )
    }
}

/// `type_token(id) + uuid4().hex`, truncated to 36 chars (SPEC 1.4).
pub fn format_custom_id(order_type: &str) -> String {
    let id = OrderType::from_snake(order_type)
        .map(|t| t.id())
        .unwrap_or(0);
    let token = format!("0x{id:04x}");
    let rand = uuid::Uuid::new_v4().simple().to_string();
    let mut s = token + &rand;
    s.truncate(CUSTOM_ID_MAX_LEN);
    s
}

/// `custom_id_to_snake` restricted to ids with the explicit `0x` marker.
pub fn pb_order_type_from_custom_id(custom_id: Option<&str>) -> String {
    let Some(cid) = custom_id else {
        return "unknown".into();
    };
    let Some(pos) = cid.find("0x") else {
        return "unknown".into();
    };
    let hex = &cid[pos + 2..];
    if hex.len() < 4 {
        return "unknown".into();
    }
    match u16::from_str_radix(&hex[..4], 16)
        .ok()
        .and_then(|id| OrderType::iter().find(|t| t.id() == id))
    {
        Some(t) => serde_json::to_value(t)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or("unknown".into()),
        None => "unknown".into(),
    }
}

/// `order_market_diff` = engine `calc_order_price_diff`: buy `1 - p/m`, sell `p/m - 1`.
pub fn order_market_diff(side: Side, price: f64, market: f64) -> f64 {
    if !price.is_finite() || !market.is_finite() || market <= 0.0 {
        return 0.0;
    }
    match side {
        Side::Buy => 1.0 - price / market,
        Side::Sell => price / market - 1.0,
    }
}

fn round12(x: f64) -> f64 {
    (x * 1e12).round() / 1e12
}

/// Step B + C of SPEC 1.2: planned engine orders -> executable order dicts
/// with reduce-only quantities trimmed to the position (per order and in
/// aggregate per pside).
pub fn to_executable(
    planned: &[PlannedOrder],
    position_size: &dyn Fn(&str, PositionSide) -> f64,
    last_price: &dyn Fn(&str) -> f64,
) -> Vec<OrderRec> {
    let mut out: Vec<OrderRec> = planned
        .iter()
        .filter(|o| o.qty != 0.0)
        .map(|o| OrderRec {
            symbol: o.symbol.clone(),
            side: o.side,
            pside: o.pside,
            qty: o.qty.abs(),
            price: o.price,
            reduce_only: o.reduce_only,
            limit: !o.market,
            pb_order_type: o.order_type.clone(),
            risk_critical: o.risk_critical,
            churn_evidenced: false,
            market_distance: None,
            id: None,
            custom_id: Some(format_custom_id(&o.order_type)),
        })
        .collect();
    // Per-order cap.
    for o in out.iter_mut().filter(|o| o.reduce_only) {
        let pos = position_size(&o.symbol, o.pside).abs();
        if o.qty > pos {
            o.qty = round12(pos);
        }
    }
    // Aggregate cap per (symbol, pside): trim ordinary closes farthest from
    // market first, protective (risk-critical) reducers last.
    let mut groups: BTreeMap<(String, PositionSide), Vec<usize>> = BTreeMap::new();
    for (i, o) in out.iter().enumerate() {
        if o.reduce_only {
            groups
                .entry((o.symbol.clone(), o.pside))
                .or_default()
                .push(i);
        }
    }
    for ((symbol, pside), idxs) in groups {
        let pos = position_size(&symbol, pside).abs();
        let total: f64 = idxs.iter().map(|&i| out[i].qty).sum();
        let tol = 4.0 * f64::EPSILON * total.abs().max(pos.abs());
        if total <= pos + tol {
            continue;
        }
        let mut excess = total - pos;
        let mkt = last_price(&symbol);
        let mut order: Vec<usize> = idxs.clone();
        order.sort_by(|&a, &b| {
            let ka = (
                u8::from(!out[a].risk_critical),
                order_market_diff(out[a].side, out[a].price, mkt),
            );
            let kb = (
                u8::from(!out[b].risk_critical),
                order_market_diff(out[b].side, out[b].price, mkt),
            );
            kb.partial_cmp(&ka).unwrap_or(std::cmp::Ordering::Equal)
        });
        for i in order {
            if excess <= 0.0 {
                break;
            }
            let cut = excess.min(out[i].qty);
            out[i].qty = round12(out[i].qty - cut);
            excess -= cut;
        }
    }
    out.retain(|o| o.qty > 0.0);
    out
}

/// SPEC 2.1: an exchange open order as the reconciler sees it.
pub fn normalize_open_order(o: &OpenOrder, hedge_mode: bool) -> OrderRec {
    let reduce_only = if hedge_mode {
        matches!(
            (o.pside, o.side),
            (PositionSide::Long, Side::Sell) | (PositionSide::Short, Side::Buy)
        )
    } else {
        o.reduce_only
    };
    OrderRec {
        symbol: o.symbol.clone(),
        side: o.side,
        pside: o.pside,
        qty: o.qty,
        price: o.price,
        reduce_only,
        limit: true,
        pb_order_type: pb_order_type_from_custom_id(o.client_id.as_deref()),
        risk_critical: false,
        churn_evidenced: false,
        market_distance: None,
        id: Some(o.id.clone()),
        custom_id: o.client_id.clone(),
    }
}

/// `PB_modes[pside][symbol]` (SPEC 1.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PbMode {
    Normal,
    GracefulStop,
    Panic,
    TpOnly,
    TpOnlyWithActiveEntryCancellation,
    Manual,
}

impl PbMode {
    pub fn parse(s: &str) -> PbMode {
        match s {
            "normal" => PbMode::Normal,
            "graceful_stop" => PbMode::GracefulStop,
            "panic" => PbMode::Panic,
            "tp_only" => PbMode::TpOnly,
            "tp_only_with_active_entry_cancellation" => PbMode::TpOnlyWithActiveEntryCancellation,
            _ => PbMode::Manual,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReconcileParams {
    pub hedge_mode: bool,
    /// `live.order_match_tolerance_pct` (fraction; <= 0 disables).
    pub match_tolerance: f64,
    pub max_cancels_per_batch: usize,
    pub max_creates_per_batch: usize,
    /// passivbot v9: reduce-only `close_unstuck_*` orders are never
    /// tolerance-matched, on either side (`apply_order_match_tolerance`'s
    /// `exact_close`).
    pub exact_unstuck_closes: bool,
    /// Apply the cancel-first barrier (2.7) inside [`reconcile`]. passivbot
    /// v9 runs its close-first creations between reconciliation and the
    /// barrier, so line 9 calls [`cancel_first_barrier`] itself.
    pub inline_barrier: bool,
}

/// Sides whose close branch the engine reported unavailable this cycle
/// (passivbot v9 `close_unavailable_pairs_from_rust_output`), with the held
/// position size of each such side.
#[derive(Debug, Clone, Default)]
pub struct CloseUnavailable {
    /// `(symbol, pside)` -> signed held size (`None`: no usable position).
    pub sides: BTreeMap<(String, PositionSide), Option<f64>>,
}

impl CloseUnavailable {
    fn psides(&self, symbol: &str) -> Vec<PositionSide> {
        self.sides
            .keys()
            .filter(|(s, _)| s == symbol)
            .map(|(_, p)| *p)
            .collect()
    }
}

impl OrderRec {
    fn is_panic(&self) -> bool {
        self.pb_order_type.contains("panic")
    }

    fn is_unstuck_close(&self) -> bool {
        self.reduce_only && self.pb_order_type.starts_with("close_unstuck_")
    }
}

/// `preserve_close_unavailable_resting_closes`: of the cancels on a side
/// whose close branch is unavailable, keep the resting limit reduce-only
/// closes nearest to touch while their total stays within the held size
/// less the reduce-only quantity the engine planned for the side. Skipped
/// for a side in `panic` or `manual`, with a planned panic, or without a
/// held position of the side's sign. Returns the indices into `cancels` to
/// keep resting.
fn preserved_closes(
    symbol: &str,
    wanted: &[&OrderRec],
    cancels: &[&OrderRec],
    close: &CloseUnavailable,
    modes: &dyn Fn(&str, PositionSide) -> PbMode,
) -> HashSet<usize> {
    let mut kept = HashSet::new();
    for pside in close.psides(symbol) {
        if matches!(modes(symbol, pside), PbMode::Panic | PbMode::Manual) {
            continue;
        }
        if wanted.iter().any(|o| o.pside == pside && o.is_panic()) {
            continue;
        }
        let Some(size) = close.sides[&(symbol.to_string(), pside)] else {
            continue;
        };
        if size == 0.0 || (size > 0.0) != (pside == PositionSide::Long) {
            continue;
        }
        let close_side = if pside == PositionSide::Long {
            Side::Sell
        } else {
            Side::Buy
        };
        let mut budget = decimal(size.abs());
        for o in wanted.iter().filter(|o| o.pside == pside && o.reduce_only) {
            budget -= decimal(o.qty);
        }
        let mut candidates: Vec<usize> = (0..cancels.len())
            .filter(|&i| {
                let o = cancels[i];
                o.pside == pside
                    && o.reduce_only
                    && o.side == close_side
                    && o.limit
                    && !o.is_panic()
                    && !o.pb_order_type.starts_with("entry_")
            })
            .collect();
        candidates.sort_by(|&a, &b| {
            let ord = cancels[a]
                .price
                .partial_cmp(&cancels[b].price)
                .unwrap_or(std::cmp::Ordering::Equal);
            if pside == PositionSide::Short {
                ord.reverse()
            } else {
                ord
            }
        });
        for i in candidates {
            let qty = decimal(cancels[i].qty);
            if qty > 0 && qty <= budget {
                kept.insert(i);
                budget -= qty;
            }
        }
    }
    kept
}

/// `Decimal(str(x))` for the preservation budget: Python's shortest repr as
/// an exact scaled integer (18 fractional digits).
fn decimal(x: f64) -> i128 {
    let s = crate::pyjson::float_repr(x).unwrap_or_else(|_| "0".into());
    let (mantissa, exp) = match s.split_once(['e', 'E']) {
        Some((m, e)) => (m.to_string(), e.parse::<i32>().unwrap_or(0)),
        None => (s.clone(), 0),
    };
    let neg = mantissa.starts_with('-');
    let digits = mantissa.trim_start_matches('-');
    let (int_part, frac_part) = digits.split_once('.').unwrap_or((digits, ""));
    let all: String = format!("{int_part}{frac_part}");
    let scale = 18 + exp - frac_part.len() as i32;
    let mut v: i128 = all.parse().unwrap_or(0);
    if scale >= 0 {
        v = v.saturating_mul(10i128.saturating_pow(scale as u32));
    } else {
        v /= 10i128.pow((-scale) as u32);
    }
    if neg {
        -v
    } else {
        v
    }
}

#[derive(Debug, Default, Clone)]
pub struct Plan {
    pub cancels: Vec<OrderRec>,
    pub creates: Vec<OrderRec>,
    pub matched_exact: usize,
    pub matched_tolerance: usize,
    pub deferred_by_barrier: usize,
    pub deferred_recent: usize,
    /// Creates deferred by the churn gate admission (SPEC 2.9).
    pub deferred_churn: usize,
    pub deferred_capacity: usize,
    /// Creates dropped because the pre-create market snapshot gate skipped
    /// the whole cycle (SPEC 2.10 / 3.1 step 8).
    pub skipped_market_snapshot: usize,
    /// Limit creates dropped by the market-distance filter (SPEC 2.10).
    pub skipped_market_distance: usize,
    /// Every order the plan wanted but did not submit, paired with the rule
    /// that held it: `barrier`, `recent`, `margin`, `churn`, `create_capacity`,
    /// `cancel_capacity`. The counters above say how many; this says which,
    /// which is the difference between a log that reports a disagreement and
    /// one that can be acted on -- a dry run cannot advance its own state, so
    /// a deferred create reprints every cycle with nothing naming it.
    pub deferred_orders: Vec<(OrderRec, &'static str)>,
    /// Line 9: the cancels close-first postponed behind creates that are
    /// planned to go out. They are sent in the same cycle when none of those
    /// creates reaches the exchange or every one is rejected outright
    /// (`v9::live::release_after_execute`).
    pub postponed_cancels: Vec<OrderRec>,
}

/// How long a sent create holds back an equal one (SPEC 2.8).
pub const RECENT_GUARD_MS: u64 = 15_000;
/// How long an insufficient-margin rejection holds back every entry of its
/// symbol and position side.
pub const MARGIN_RETRY_MS: u64 = 60_000;

/// A create sent recently, and what it holds back.
#[derive(Debug, Clone)]
pub struct RecentExecution {
    pub order: OrderRec,
    pub timestamp_ms: u64,
    /// The exchange rejected this entry for insufficient margin.
    pub margin_rejected: bool,
}

impl RecentExecution {
    /// Still holding something back at `now_ms`.
    pub fn is_live(&self, now_ms: u64) -> bool {
        let guard = if self.margin_rejected {
            MARGIN_RETRY_MS
        } else {
            RECENT_GUARD_MS
        };
        now_ms.saturating_sub(self.timestamp_ms) < guard
    }

    /// Why a planned create `o` waits behind this one, if it does. A margin
    /// rejection holds entries at any price and size, never closes.
    fn holds(&self, o: &OrderRec, now_ms: u64) -> Option<&'static str> {
        let r = &self.order;
        if !self.is_live(now_ms) || r.symbol != o.symbol || r.pside != o.pside {
            return None;
        }
        if self.margin_rejected {
            return (!o.reduce_only).then_some("margin");
        }
        (r.side == o.side
            && r.reduce_only == o.reduce_only
            && (r.qty - o.qty).abs() <= o.qty * 0.01
            && (r.price - o.price).abs() <= o.price * 0.002)
            .then_some("recent")
    }
}

fn tolerance_match(prev: &OrderRec, cur: &OrderRec, tol: f64) -> Option<f64> {
    if prev.cohort() != cur.cohort() || cur.price <= 0.0 || cur.qty <= 0.0 {
        return None;
    }
    let dp = (prev.price - cur.price).abs() / cur.price;
    let dq = (prev.qty - cur.qty).abs() / cur.qty;
    (dp <= tol && dq <= tol).then_some(dp + dq)
}

/// Maximum-cardinality one-to-one matching over the tolerance candidates,
/// candidates tried in `(distance, cur index, prev index)` order.
fn max_matching(cur: &[OrderRec], prev: &[OrderRec], tol: f64) -> Vec<(usize, usize)> {
    let mut adj: Vec<Vec<(f64, usize)>> = vec![Vec::new(); cur.len()];
    for (ci, c) in cur.iter().enumerate() {
        for (pi, p) in prev.iter().enumerate() {
            if let Some(d) = tolerance_match(p, c, tol) {
                adj[ci].push((d, pi));
            }
        }
        adj[ci].sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    }
    let mut match_prev: Vec<Option<usize>> = vec![None; prev.len()];
    fn augment(
        ci: usize,
        adj: &[Vec<(f64, usize)>],
        seen: &mut [bool],
        match_prev: &mut [Option<usize>],
    ) -> bool {
        for &(_, pi) in &adj[ci] {
            if seen[pi] {
                continue;
            }
            seen[pi] = true;
            if match_prev[pi].is_none() || augment(match_prev[pi].unwrap(), adj, seen, match_prev) {
                match_prev[pi] = Some(ci);
                return true;
            }
        }
        false
    }
    for ci in 0..cur.len() {
        let mut seen = vec![false; prev.len()];
        augment(ci, &adj, &mut seen, &mut match_prev);
    }
    match_prev
        .iter()
        .enumerate()
        .filter_map(|(pi, c)| c.map(|ci| (ci, pi)))
        .collect()
}

/// SPEC 2.2-2.9. `modes` maps `(symbol, pside)` to the current `PB_mode`;
/// `last_price` supplies the market price for sorting and for the churn
/// gate's market distance. `churn` is the gate (already fed this cycle's
/// ideal orders through `ChurnGate::evaluate`) with the cycle's monotonic
/// time in seconds; its admission runs after the recent-execution guard and
/// before the creation capacity, and the creates left in the plan are
/// recorded as attempts (the executor submits `plan.creates` as-is).
#[allow(clippy::too_many_arguments)]
pub fn reconcile(
    ideal: &[OrderRec],
    open: &[OrderRec],
    modes: &dyn Fn(&str, PositionSide) -> PbMode,
    last_price: &dyn Fn(&str) -> f64,
    recent: &[RecentExecution],
    now_ms: u64,
    params: &ReconcileParams,
) -> Plan {
    reconcile_with(
        ideal,
        open,
        modes,
        last_price,
        recent,
        now_ms,
        params,
        &CloseUnavailable::default(),
    )
}

/// [`reconcile`] with passivbot v9's close-unavailable handling
/// (`reconcile_symbol_orders` and the forced cancels of
/// `calc_orders_to_cancel_and_create_from_ideal`): on such a side, resting
/// orders that are not reduce-only never match a planned order, the
/// preserved closes stay resting, and the remaining cancels skip tolerance
/// matching.
#[allow(clippy::too_many_arguments)]
pub fn reconcile_with(
    ideal: &[OrderRec],
    open: &[OrderRec],
    modes: &dyn Fn(&str, PositionSide) -> PbMode,
    last_price: &dyn Fn(&str) -> f64,
    recent: &[RecentExecution],
    now_ms: u64,
    params: &ReconcileParams,
    close: &CloseUnavailable,
) -> Plan {
    let mut plan = Plan::default();
    let symbols: HashSet<&str> = ideal
        .iter()
        .chain(open.iter())
        .map(|o| o.symbol.as_str())
        .collect();
    let mut to_cancel: Vec<OrderRec> = Vec::new();
    let mut to_create: Vec<OrderRec> = Vec::new();
    let mut symbols: Vec<&str> = symbols.into_iter().collect();
    symbols.sort();
    for symbol in symbols {
        let actual: Vec<&OrderRec> = open.iter().filter(|o| o.symbol == symbol).collect();
        let wanted: Vec<&OrderRec> = ideal.iter().filter(|o| o.symbol == symbol).collect();
        // 2.2 exact matching, first match wins in ideal-list order.
        let unavailable = close.psides(symbol);
        let ineligible: Vec<bool> = actual
            .iter()
            .map(|a| unavailable.contains(&a.pside) && !a.reduce_only)
            .collect();
        let mut used = ineligible.clone();
        let mut creates: Vec<OrderRec> = Vec::new();
        for w in &wanted {
            let key = w.exact_key();
            match actual
                .iter()
                .enumerate()
                .find(|(i, a)| !used[*i] && a.exact_key() == key)
            {
                Some((i, _)) => {
                    used[i] = true;
                    plan.matched_exact += 1;
                }
                None => creates.push((*w).clone()),
            }
        }
        let leftover: Vec<usize> = (0..actual.len())
            .filter(|&i| !used[i] || ineligible[i])
            .collect();
        let preserved = if unavailable.is_empty() {
            HashSet::new()
        } else {
            let eligible: Vec<usize> = leftover
                .iter()
                .copied()
                .filter(|&i| !ineligible[i])
                .collect();
            let rows: Vec<&OrderRec> = eligible.iter().map(|&i| actual[i]).collect();
            preserved_closes(symbol, &wanted, &rows, close, modes)
                .into_iter()
                .map(|k| eligible[k])
                .collect()
        };
        let mut cancels: Vec<OrderRec> = leftover
            .iter()
            .filter(|i| !preserved.contains(i))
            .map(|&i| actual[i].clone())
            .collect();
        // 2.4 mode filters.
        cancels.retain(|o| match modes(symbol, o.pside) {
            PbMode::Manual => false,
            PbMode::TpOnly => o.reduce_only,
            _ => true,
        });
        creates.retain(|o| match modes(symbol, o.pside) {
            PbMode::Manual => false,
            PbMode::TpOnly | PbMode::TpOnlyWithActiveEntryCancellation => o.reduce_only,
            _ => true,
        });
        let (forced, mut cancels): (Vec<OrderRec>, Vec<OrderRec>) = cancels
            .into_iter()
            .partition(|o| unavailable.contains(&o.pside));
        // 2.3 tolerance matching.
        if params.match_tolerance > 0.0 {
            let exact = |o: &OrderRec| params.exact_unstuck_closes && o.is_unstuck_close();
            let cur_idx: Vec<usize> = (0..creates.len())
                .filter(|&i| !exact(&creates[i]))
                .collect();
            let cur: Vec<OrderRec> = cur_idx.iter().map(|&i| creates[i].clone()).collect();
            let prev: Vec<OrderRec> = cancels
                .iter()
                .filter(|o| o.pb_order_type != "unknown" && !exact(o))
                .cloned()
                .collect();
            let pairs = max_matching(&cur, &prev, params.match_tolerance);
            if !pairs.is_empty() {
                let matched_cur: HashSet<usize> = pairs.iter().map(|p| cur_idx[p.0]).collect();
                let matched_prev_ids: HashSet<Option<String>> =
                    pairs.iter().map(|p| prev[p.1].id.clone()).collect();
                creates = creates
                    .into_iter()
                    .enumerate()
                    .filter(|(i, _)| !matched_cur.contains(i))
                    .map(|(_, o)| o)
                    .collect();
                cancels.retain(|o| !matched_prev_ids.contains(&o.id));
                plan.matched_tolerance += pairs.len();
            }
        }
        cancels.extend(forced);
        to_cancel.extend(cancels);
        to_create.extend(creates);
    }
    // 2.5 sort by market distance ascending.
    let dist = |o: &OrderRec| order_market_diff(o.side, o.price, last_price(&o.symbol));
    to_cancel.sort_by(|a, b| {
        dist(a)
            .partial_cmp(&dist(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    to_create.sort_by(|a, b| {
        dist(a)
            .partial_cmp(&dist(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    plan.cancels = to_cancel;
    plan.creates = to_create;
    // passivbot v9 caps the cancels only when it sends them, after close-first
    // and the barrier have read every planned cancel's scope: with
    // `inline_barrier` off the caller applies both steps itself.
    if params.inline_barrier {
        cap_cancels(&mut plan, params.max_cancels_per_batch);
        // 2.7 cancel-first barrier.
        cancel_first_barrier(&mut plan, params.hedge_mode);
    }
    // 2.8 recent-execution guard (15 s; qty 1 %, price 0.2 %) and the
    // insufficient-margin backoff, both ahead of the create capacity.
    for o in std::mem::take(&mut plan.creates) {
        match recent.iter().find_map(|r| r.holds(&o, now_ms)) {
            Some(why) => {
                plan.deferred_recent += 1;
                plan.deferred_orders.push((o, why));
            }
            None => plan.creates.push(o),
        }
    }
    plan
}

/// 2.7 cancel-first barrier: creates in the scope of a planned cancel wait
/// for the next cycle (`execute_order_plan`'s `cancel_first_barrier`; the
/// scope is the symbol, and the position side in hedge mode).
pub fn cancel_first_barrier(plan: &mut Plan, hedge_mode: bool) {
    let to_cancel = &plan.cancels;
    let mut to_create = std::mem::take(&mut plan.creates);
    if !to_cancel.is_empty() {
        let scopes: HashSet<(String, Option<PositionSide>)> = to_cancel
            .iter()
            .map(|o| {
                (
                    o.symbol.clone(),
                    if hedge_mode { Some(o.pside) } else { None },
                )
            })
            .collect();
        let (kept, held): (Vec<OrderRec>, Vec<OrderRec>) = to_create.into_iter().partition(|o| {
            let scope = (
                o.symbol.clone(),
                if hedge_mode { Some(o.pside) } else { None },
            );
            // No bypass: Python's `_is_dedicated_protective_market_panic`
            // (executor.py:120-128) needs `configure_creations=False`, which
            // only the HSL protective-panic input path passes
            // (passivbot_hsl.py:8191, 8335). On line 8 the runner's panic
            // closes go through the normal planning path (D16 item 3); line 9
            // takes market panic closes out before calling this
            // (`v9::live::protective_barrier`, D36).
            !scopes.contains(&scope)
        });
        plan.deferred_by_barrier += held.len();
        plan.deferred_orders
            .extend(held.into_iter().map(|o| (o, "barrier")));
        to_create = kept;
    }
    plan.creates = to_create;
}

/// The tail of `execute_order_plan` after the pre-create market snapshot
/// filter (SPEC 3.1 steps 8-9): churn gate admission (2.9) reading each
/// create's `market_distance` (`_churn_gate_market_distance`, unset ->
/// `market_distance_unavailable` -> deferred), the create batch capacity
/// (2.6, risk-critical first), and the attempt bookkeeping for every create
/// that is submitted (exempt ones included, as Python records every
/// submitted create). Call order in the live loop and in plancheck:
/// `reconcile()` -> `MarketFilter::filter_fresh_creations` -> `admit_and_cap`.
pub fn admit_and_cap(
    plan: &mut Plan,
    params: &ReconcileParams,
    mut churn: Option<(&mut ChurnGate, f64)>,
) {
    let mut to_create = std::mem::take(&mut plan.creates);
    // 2.9 churn gate admission.
    if let Some((gate, now_s)) = churn.as_mut() {
        let (admitted, deferred) = gate.admit(to_create, &|o| o.market_distance, *now_s);
        to_create = admitted;
        plan.deferred_churn += deferred.len();
        plan.deferred_orders
            .extend(deferred.into_iter().map(|o| (o, "churn")));
    }
    // 2.6 create capacity: risk-critical first (stable), then truncate.
    if to_create.len() > params.max_creates_per_batch {
        let (mut rc, rest): (Vec<OrderRec>, Vec<OrderRec>) =
            to_create.into_iter().partition(|o| o.risk_critical);
        rc.extend(rest);
        plan.deferred_capacity += rc.len() - params.max_creates_per_batch;
        let held = rc.split_off(params.max_creates_per_batch);
        plan.deferred_orders
            .extend(held.into_iter().map(|o| (o, "create_capacity")));
        to_create = rc;
    }
    // 2.9 every submitted create is an attempt, exempt ones included.
    if let Some((gate, now_s)) = churn.as_mut() {
        gate.record_attempts(to_create.len(), *now_s);
    }
    plan.creates = to_create;
}

/// 2.6 cancel capacity: over capacity, reduce-only cancels go first.
pub fn cap_cancels(plan: &mut Plan, max_cancels: usize) {
    if plan.cancels.len() <= max_cancels {
        return;
    }
    let (mut ro, rest): (Vec<OrderRec>, Vec<OrderRec>) = std::mem::take(&mut plan.cancels)
        .into_iter()
        .partition(|o| o.reduce_only);
    ro.extend(rest);
    let held = ro.split_off(max_cancels);
    plan.deferred_capacity += held.len();
    plan.deferred_orders
        .extend(held.into_iter().map(|o| (o, "cancel_capacity")));
    plan.cancels = ro;
}

/// passivbot v9's churn admission and create capacity: an uncovered close is exempt from an
/// exhausted churn allowance and from needing a market distance, and the creates are always put in stable
/// priority order (risk-critical, then uncovered closes, then the rest)
/// before the batch capacity (`_apply_creation_batch_capacity`). Attempts are
/// not recorded here: v9 records one per create the connector actually
/// sends, which only the caller knows ([`ChurnGate::record_attempts`]).
pub fn admit_and_cap_v9(
    plan: &mut Plan,
    params: &ReconcileParams,
    churn: (&mut ChurnGate, f64),
    uncovered_close: &dyn Fn(&OrderRec) -> bool,
) {
    let (gate, now_s) = churn;
    let to_create = std::mem::take(&mut plan.creates);
    let (admitted, deferred) =
        gate.admit_with(to_create, &|o| o.market_distance, uncovered_close, now_s);
    plan.deferred_churn += deferred.len();
    plan.deferred_orders
        .extend(deferred.into_iter().map(|o| (o, "churn")));
    let mut to_create = admitted;
    to_create.sort_by_key(|o| {
        if o.risk_critical {
            0
        } else if uncovered_close(o) {
            1
        } else {
            2
        }
    });
    if to_create.len() > params.max_creates_per_batch {
        let held = to_create.split_off(params.max_creates_per_batch);
        plan.deferred_capacity += held.len();
        plan.deferred_orders
            .extend(held.into_iter().map(|o| (o, "create_capacity")));
    }
    plan.creates = to_create;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(
        symbol: &str,
        side: Side,
        pside: PositionSide,
        qty: f64,
        price: f64,
        t: &str,
        id: Option<&str>,
    ) -> OrderRec {
        OrderRec {
            symbol: symbol.into(),
            side,
            pside,
            qty,
            price,
            reduce_only: t.contains("close"),
            limit: true,
            pb_order_type: t.into(),
            risk_critical: false,
            churn_evidenced: false,
            market_distance: None,
            id: id.map(str::to_string),
            custom_id: None,
        }
    }

    fn params() -> ReconcileParams {
        ReconcileParams {
            hedge_mode: false,
            match_tolerance: 0.0002,
            max_cancels_per_batch: 5,
            max_creates_per_batch: 3,
            exact_unstuck_closes: false,
            inline_barrier: true,
        }
    }

    #[test]
    fn deferred_cancel_cap_leaves_every_scope_to_the_barrier() {
        // Three stale entries on A and B, capacity one: the cap keeps A's
        // cancel. Without `inline_barrier` the plan holds all three, so B's
        // scope is still seen by the barrier when the caller caps later.
        let open = vec![
            rec(
                "A",
                Side::Buy,
                PositionSide::Long,
                1.0,
                99.0,
                "entry_grid_normal_long",
                Some("a"),
            ),
            rec(
                "B",
                Side::Buy,
                PositionSide::Long,
                1.0,
                98.0,
                "entry_grid_normal_long",
                Some("b1"),
            ),
            rec(
                "B",
                Side::Buy,
                PositionSide::Long,
                1.0,
                97.0,
                "entry_grid_normal_long",
                Some("b2"),
            ),
        ];
        let ideal = vec![rec(
            "B",
            Side::Buy,
            PositionSide::Long,
            1.0,
            90.0,
            "entry_grid_normal_long",
            None,
        )];
        let run = |inline: bool| {
            let p = ReconcileParams {
                max_cancels_per_batch: 1,
                inline_barrier: inline,
                ..params()
            };
            reconcile(
                &ideal,
                &open,
                &|_, _| PbMode::Normal,
                &|_| 100.0,
                &[],
                0,
                &p,
            )
        };
        let inline = run(true);
        assert_eq!(inline.cancels.len(), 1);
        assert_eq!(inline.deferred_capacity, 2);
        let mut deferred = run(false);
        assert_eq!(deferred.cancels.len(), 3);
        assert_eq!(deferred.creates.len(), 1);
        cancel_first_barrier(&mut deferred, false);
        cap_cancels(&mut deferred, 1);
        assert!(deferred.creates.is_empty());
        assert_eq!(deferred.deferred_by_barrier, 1);
        assert_eq!(deferred.cancels.len(), 1);
        assert_eq!(deferred.deferred_capacity, 2);
    }

    #[test]
    fn decimal_reads_python_repr() {
        assert_eq!(decimal(0.1), 100_000_000_000_000_000);
        assert_eq!(decimal(1e-5), 10_000_000_000_000);
        assert_eq!(decimal(-2.5), -2_500_000_000_000_000_000);
        assert_eq!(decimal(0.1) + decimal(0.2), decimal(0.3));
    }

    #[test]
    fn unstuck_closes_are_never_tolerance_matched() {
        let ideal = vec![rec(
            "A",
            Side::Sell,
            PositionSide::Long,
            1.0,
            100.01,
            "close_unstuck_long",
            None,
        )];
        let open = vec![rec(
            "A",
            Side::Sell,
            PositionSide::Long,
            1.0,
            100.0,
            "close_unstuck_long",
            Some("x"),
        )];
        let run = |exact: bool| {
            let p = ReconcileParams {
                exact_unstuck_closes: exact,
                ..params()
            };
            reconcile(
                &ideal,
                &open,
                &|_, _| PbMode::Normal,
                &|_| 100.0,
                &[],
                0,
                &p,
            )
        };
        assert_eq!(run(false).matched_tolerance, 1);
        let plan = run(true);
        assert_eq!(plan.matched_tolerance, 0);
        assert_eq!(plan.cancels.len(), 1);
    }

    #[test]
    fn close_unavailable_keeps_resting_closes_within_the_held_size() {
        let close = |qty: f64, price: f64, id: &str| {
            rec(
                "A",
                Side::Sell,
                PositionSide::Long,
                qty,
                price,
                "close_grid_long",
                Some(id),
            )
        };
        let mut entry = rec(
            "A",
            Side::Buy,
            PositionSide::Long,
            1.0,
            90.0,
            "entry_grid_normal_long",
            Some("e"),
        );
        entry.reduce_only = false;
        // The entry matches the plan exactly but is not reduce-only on an
        // unavailable side: cancelled and recreated.
        let ideal = vec![entry.clone()];
        let open = vec![
            close(1.0, 103.0, "c3"),
            close(1.0, 101.0, "c1"),
            close(1.5, 102.0, "c2"),
            entry,
        ];
        let mut cu = CloseUnavailable::default();
        cu.sides.insert(("A".into(), PositionSide::Long), Some(2.0));
        let plan = reconcile_with(
            &ideal,
            &open,
            &|_, _| PbMode::Normal,
            &|_| 100.0,
            &[],
            0,
            &params(),
            &cu,
        );
        let mut cancelled: Vec<_> = plan.cancels.iter().filter_map(|o| o.id.clone()).collect();
        cancelled.sort();
        // Nearest first: c1 (1.0) kept, c2 (1.5) over the remaining 1.0,
        // c3 (1.0) kept.
        assert_eq!(cancelled, vec!["c2".to_string(), "e".to_string()]);
        assert_eq!(plan.deferred_by_barrier, 1);
        assert_eq!(plan.matched_tolerance, 0);

        // A panic mode side keeps nothing.
        let plan = reconcile_with(
            &[],
            &open[..3],
            &|_, _| PbMode::Panic,
            &|_| 100.0,
            &[],
            0,
            &params(),
            &cu,
        );
        assert_eq!(plan.cancels.len(), 3);
    }

    #[test]
    fn custom_id_format_and_decode() {
        let id = format_custom_id("entry_grid_normal_long");
        assert_eq!(id.len(), 36);
        assert!(id.starts_with("0x0004"));
        assert_eq!(
            pb_order_type_from_custom_id(Some(&id)),
            "entry_grid_normal_long"
        );
        assert_eq!(
            pb_order_type_from_custom_id(Some("0x00048ead933b53284cf7b9836e62b694cf")),
            "entry_grid_normal_long"
        );
        assert_eq!(pb_order_type_from_custom_id(Some("manual-123")), "unknown");
        assert_eq!(pb_order_type_from_custom_id(None), "unknown");
    }

    #[test]
    fn exact_match_keeps_resting_order_and_cancels_foreign() {
        let ideal = vec![rec(
            "A",
            Side::Buy,
            PositionSide::Long,
            10.0,
            1.0,
            "entry_grid_normal_long",
            None,
        )];
        let open = vec![
            rec(
                "A",
                Side::Buy,
                PositionSide::Long,
                10.0,
                1.0,
                "entry_grid_normal_long",
                Some("1"),
            ),
            rec(
                "A",
                Side::Buy,
                PositionSide::Long,
                5.0,
                0.9,
                "unknown",
                Some("2"),
            ),
        ];
        let plan = reconcile(
            &ideal,
            &open,
            &|_, _| PbMode::Normal,
            &|_| 1.0,
            &[],
            0,
            &params(),
        );
        assert_eq!(plan.matched_exact, 1);
        assert!(plan.creates.is_empty());
        assert_eq!(plan.cancels.len(), 1);
        assert_eq!(plan.cancels[0].id.as_deref(), Some("2"));
    }

    #[test]
    fn tolerance_match_skips_recreate_and_barrier_defers() {
        let ideal = vec![
            rec(
                "A",
                Side::Buy,
                PositionSide::Long,
                10.0,
                1.0001,
                "entry_grid_normal_long",
                None,
            ),
            rec(
                "A",
                Side::Sell,
                PositionSide::Long,
                3.0,
                1.2,
                "close_grid_long",
                None,
            ),
        ];
        let open = vec![
            rec(
                "A",
                Side::Buy,
                PositionSide::Long,
                10.0,
                1.0,
                "entry_grid_normal_long",
                Some("1"),
            ),
            rec(
                "A",
                Side::Sell,
                PositionSide::Long,
                3.0,
                1.3,
                "close_grid_long",
                Some("2"),
            ),
        ];
        let plan = reconcile(
            &ideal,
            &open,
            &|_, _| PbMode::Normal,
            &|_| 1.0,
            &[],
            0,
            &params(),
        );
        assert_eq!(plan.matched_tolerance, 1);
        assert_eq!(plan.cancels.len(), 1); // the 1.3 close
                                           // the 1.2 close is deferred by the cancel-first barrier (same symbol, one-way scope)
        assert!(plan.creates.is_empty());
        assert_eq!(plan.deferred_by_barrier, 1);
        // The count says a create was held; this says which one, and it is the
        // only thing that makes a standing deferral readable in a log.
        assert_eq!(plan.deferred_orders.len(), 1);
        assert_eq!(plan.deferred_orders[0].0.price, 1.2);
        assert_eq!(plan.deferred_orders[0].1, "barrier");
        let hedged = ReconcileParams {
            hedge_mode: true,
            ..params()
        };
        let plan = reconcile(
            &ideal,
            &open,
            &|_, _| PbMode::Normal,
            &|_| 1.0,
            &[],
            0,
            &hedged,
        );
        assert!(plan.creates.is_empty()); // same (symbol, pside) scope still deferred
    }

    #[test]
    fn mode_filters() {
        let ideal = vec![
            rec(
                "A",
                Side::Buy,
                PositionSide::Long,
                10.0,
                1.0,
                "entry_grid_normal_long",
                None,
            ),
            rec(
                "A",
                Side::Sell,
                PositionSide::Long,
                3.0,
                1.2,
                "close_grid_long",
                None,
            ),
        ];
        let open = vec![rec(
            "A",
            Side::Buy,
            PositionSide::Long,
            7.0,
            0.8,
            "unknown",
            Some("m"),
        )];
        let plan = reconcile(
            &ideal,
            &open,
            &|_, _| PbMode::TpOnly,
            &|_| 1.0,
            &[],
            0,
            &params(),
        );
        assert!(plan.cancels.is_empty()); // manual entry kept under tp_only (not reduce-only)
        assert_eq!(plan.creates.len(), 1);
        assert!(plan.creates[0].reduce_only);
        let plan = reconcile(
            &ideal,
            &open,
            &|_, _| PbMode::Manual,
            &|_| 1.0,
            &[],
            0,
            &params(),
        );
        assert!(plan.cancels.is_empty() && plan.creates.is_empty());
    }

    /// A margin rejection holds every entry of its symbol and side for a
    /// minute, whatever the price and size, and frees the create capacity
    /// for the others; closes, the other side and other symbols go on.
    #[test]
    fn margin_rejection_holds_only_its_side_entries() {
        let entry = |symbol: &str, pside, qty, price| {
            let (side, t) = match pside {
                PositionSide::Long => (Side::Buy, "entry_grid_normal_long"),
                PositionSide::Short => (Side::Sell, "entry_grid_normal_short"),
            };
            rec(symbol, side, pside, qty, price, t, None)
        };
        let rejected = RecentExecution {
            order: entry("A", PositionSide::Long, 1.0, 0.99),
            timestamp_ms: 1_000,
            margin_rejected: true,
        };
        let close = rec(
            "A",
            Side::Sell,
            PositionSide::Long,
            1.0,
            1.01,
            "close_grid_long",
            None,
        );
        let ideal = [
            entry("A", PositionSide::Long, 2.0, 0.95),
            entry("A", PositionSide::Short, 1.0, 1.05),
            entry("B", PositionSide::Long, 1.0, 0.9),
            close,
        ];
        let at = |now| {
            reconcile(
                &ideal,
                &[],
                &|_, _| PbMode::Normal,
                &|_| 1.0,
                std::slice::from_ref(&rejected),
                now,
                &params(),
            )
        };
        let plan = at(60_999);
        assert_eq!(plan.creates.len(), 3);
        assert_eq!(plan.deferred_orders.len(), 1);
        let (held, why) = &plan.deferred_orders[0];
        assert_eq!(
            (held.symbol.as_str(), held.pside),
            ("A", PositionSide::Long)
        );
        assert!(!held.reduce_only);
        assert_eq!(*why, "margin");
        assert_eq!(at(61_000).creates.len(), 4);
    }

    #[test]
    fn sorting_and_capacity() {
        let mut ideal = Vec::new();
        for i in 0..6 {
            ideal.push(rec(
                "A",
                Side::Buy,
                PositionSide::Long,
                1.0,
                1.0 - 0.01 * (i as f64 + 1.0),
                "entry_grid_normal_long",
                None,
            ));
        }
        ideal[4].risk_critical = true;
        let mut plan = reconcile(
            &ideal,
            &[],
            &|_, _| PbMode::Normal,
            &|_| 1.0,
            &[],
            0,
            &params(),
        );
        assert_eq!(plan.creates.len(), 6); // capacity is applied by admit_and_cap
        admit_and_cap(&mut plan, &params(), None);
        assert_eq!(plan.creates.len(), 3);
        assert!(plan.creates[0].risk_critical);
        assert!(plan.creates[1].price > plan.creates[2].price); // closest to market first
        assert_eq!(plan.deferred_capacity, 3);
        assert_eq!(plan.deferred_orders.len(), 3);
        assert!(plan
            .deferred_orders
            .iter()
            .all(|(_, why)| *why == "create_capacity"));
    }

    #[test]
    fn market_ideal_never_matches_a_resting_limit_and_waits_for_the_barrier() {
        // SPEC 2.2: `type` is in the exact key, so a market ideal (which
        // never rests) is always created; a resting limit order of the same
        // shape is cancelled. On the normal planning path a market panic
        // close waits for the scope's cancel like any create (2.7); once
        // executed it is gone and the engine stops emitting it.
        let mut ideal = rec(
            "A",
            Side::Sell,
            PositionSide::Long,
            5.0,
            1.0,
            "close_panic_long",
            None,
        );
        ideal.limit = false;
        ideal.risk_critical = true;
        let open = vec![rec(
            "A",
            Side::Sell,
            PositionSide::Long,
            5.0,
            1.0,
            "close_panic_long",
            Some("1"),
        )];
        let plan = reconcile(
            &[ideal.clone()],
            &open,
            &|_, _| PbMode::Panic,
            &|_| 1.0,
            &[],
            0,
            &params(),
        );
        assert_eq!(plan.matched_exact + plan.matched_tolerance, 0);
        assert_eq!(plan.cancels.len(), 1);
        assert!(plan.creates.is_empty());
        assert_eq!(plan.deferred_by_barrier, 1);
        // With nothing to cancel in the scope the market close goes out.
        let plan = reconcile(
            &[ideal.clone()],
            &[],
            &|_, _| PbMode::Panic,
            &|_| 1.0,
            &[],
            0,
            &params(),
        );
        assert_eq!(plan.creates.len(), 1);
        assert!(!plan.creates[0].limit);
        // A market entry (market_orders_allowed) is deferred by the barrier
        // like any other create.
        let mut entry = rec(
            "A",
            Side::Buy,
            PositionSide::Long,
            5.0,
            1.0,
            "entry_grid_normal_long",
            None,
        );
        entry.limit = false;
        let plan = reconcile(
            &[entry],
            &open,
            &|_, _| PbMode::Normal,
            &|_| 1.0,
            &[],
            0,
            &params(),
        );
        assert_eq!(plan.deferred_by_barrier, 1);
        assert!(plan.creates.is_empty());
    }

    #[test]
    fn reduce_only_trim() {
        let planned = vec![
            PlannedOrder {
                symbol: "A".into(),
                side: Side::Sell,
                pside: PositionSide::Long,
                qty: 6.0,
                price: 1.1,
                order_type: "close_grid_long".into(),
                reduce_only: true,
                market: false,
                risk_critical: false,
            },
            PlannedOrder {
                symbol: "A".into(),
                side: Side::Sell,
                pside: PositionSide::Long,
                qty: 6.0,
                price: 1.2,
                order_type: "close_grid_long".into(),
                reduce_only: true,
                market: false,
                risk_critical: false,
            },
        ];
        let out = to_executable(&planned, &|_, _| 10.0, &|_| 1.0);
        let total: f64 = out.iter().map(|o| o.qty).sum();
        assert_eq!(total, 10.0);
        assert_eq!(out.iter().find(|o| o.price == 1.2).unwrap().qty, 4.0); // farthest trimmed first
    }
}
