//! The decision step: state in, orders out. Pure and deterministic.

use std::collections::BTreeMap;

use crate::domain::account::{Account, Position};
use crate::domain::features::FeatureStore;
use crate::domain::market::{Candle, DAY_MS, HOUR_MS, Instrument, MINUTE_MS, Ms, Side};
use crate::domain::order::{Order, OrderKind, Plan, Reason};
use crate::domain::signals::BarCondition;
use crate::domain::strategy::{
    AddMode, ExitTarget, LegAnchor, MaLevel, MarketGate, ScaleOut, StrategyConfig, in_bounds,
};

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
    let scanning = scanning(cfg, input.now);

    let mut kept = 0usize;
    for (symbol, pos) in &acct.positions {
        let Some(price) = input.price(symbol) else {
            // No price: keep whatever is resting; nothing new can be priced.
            kept += 1;
            continue;
        };
        if let Some(reason) = forced_exit(cfg, acct, symbol, pos, price, equity, input.now) {
            plan.market
                .push(close_order(symbol, pos, OrderKind::Market, reason));
            total_notional -= pos.notional(price);
            continue;
        }
        kept += 1;
        if let Some(so) = &cfg.exit.scale_out {
            scale_out(
                cfg,
                input,
                so,
                symbol,
                pos,
                equity,
                total_notional,
                &mut plan,
            );
            if let Some(sl) = cfg.exit.stop_loss {
                let trigger = pos.side.adverse(pos.avg_price, sl);
                plan.resting.push(close_order(
                    symbol,
                    pos,
                    OrderKind::Stop { trigger },
                    Reason::StopLoss,
                ));
            }
            continue;
        }
        if let Some(px) = closing_limit(cfg, acct, symbol, pos, input.now) {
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
        let grid = cfg.ladder.add_mode == AddMode::Resting
            && cfg
                .leg(pos.legs as usize - 1)
                .is_some_and(|l| l.from.is_grid());
        if grid {
            // Every leg of a first-fill grid rests at once, as the exchange
            // would hold them, so one candle can fill several.
            let mut queued = 0.0;
            for k in pos.legs..cfg.ladder.max_legs {
                let Some(add) = next_add(
                    cfg,
                    input,
                    symbol,
                    pos,
                    equity,
                    total_notional,
                    price,
                    k,
                    queued,
                ) else {
                    break;
                };
                queued += add.qty;
                plan.resting.push(add);
            }
        } else if let Some(add) = next_add(
            cfg,
            input,
            symbol,
            pos,
            equity,
            total_notional,
            price,
            pos.legs,
            0.0,
        ) {
            match add.kind {
                OrderKind::Market if scanning => {
                    total_notional += add.qty * price;
                    plan.market.push(add);
                }
                OrderKind::Market => {}
                _ => plan.resting.push(add),
            }
        }
    }

    if cfg.entry.spike.is_none() && scanning && entry_due(cfg, input.now) && market_open(cfg, input)
    {
        plan_entries(cfg, input, equity, total_notional, kept, &mut plan);
    }
    plan
}

/// `exit.scale_out`: the next partial close, with `rest_all` every one still
/// to come, nearest first, and the re-add of what the partial closes took
/// since the last opening or add fill.
#[allow(clippy::too_many_arguments)]
fn scale_out(
    cfg: &StrategyConfig,
    input: &DecisionInput,
    so: &ScaleOut,
    symbol: &str,
    pos: &Position,
    equity: f64,
    total_notional: f64,
    plan: &mut Plan,
) {
    let step = lot(input, symbol).1;
    let mut held = pos.qty;
    for n in pos.reductions.min(so.parts.saturating_sub(1))..so.parts {
        let price = pos
            .side
            .favourable(pos.avg_price, so.step * f64::from(n + 1));
        let left = so.parts - n;
        let part = round_to_step(held / f64::from(left), step);
        let last = left == 1 || part <= 0.0 || part >= held;
        let mut close = close_order(symbol, pos, OrderKind::Limit { price }, Reason::TakeProfit);
        close.qty = if last { held } else { part };
        plan.resting.push(close);
        if last || !so.rest_all {
            break;
        }
        held -= part;
    }
    let Some(readd) = so.readd else {
        return;
    };
    let qty = round_to_step(pos.reduced_qty, step);
    let trigger = pos.side.adverse(pos.avg_price, readd);
    if qty <= 0.0 || trigger <= 0.0 {
        return;
    }
    if let Some(cap) = cfg.risk.max_total_exposure
        && total_notional + qty * trigger > cap * equity
    {
        return;
    }
    plan.resting.push(Order {
        symbol: symbol.to_string(),
        side: pos.side,
        order_side: pos.side.opening(),
        qty,
        kind: OrderKind::Limit { price: trigger },
        reduce_only: false,
        reason: Reason::Add,
    });
}

/// `entry.spike`: market entries for the `due` symbols, in order, that are
/// flat and priced, within `risk.max_positions`, the exposure caps, the
/// universe's include and exclude lists, the market gates and the spike's
/// cooldown after a losing close. Which symbols jumped and passed the spike's rules is
/// the caller's to say.
pub fn spike_entries(cfg: &StrategyConfig, input: &DecisionInput, due: &[String]) -> Vec<Order> {
    let acct = input.account;
    let equity = acct.equity(|s| input.price(s));
    let mut out = Vec::new();
    if equity <= 0.0 || !market_open(cfg, input) {
        return out;
    }
    let mut total_notional = acct.total_notional(|s| input.price(s));
    let mut slots = cfg.risk.max_positions.saturating_sub(acct.positions.len());
    let excluded = |s: &str| {
        cfg.universe.exclude.iter().any(|x| x == s)
            || cfg
                .universe
                .include
                .as_ref()
                .is_some_and(|inc| !inc.iter().any(|x| x == s))
    };
    for symbol in due {
        if slots == 0 {
            break;
        }
        let cooling = cfg
            .entry
            .spike
            .as_ref()
            .and_then(|s| s.loss_cooldown_hours)
            .zip(acct.last_loss_exit_ms.get(symbol))
            .is_some_and(|(h, &at)| ((input.now - at) as f64) < h * HOUR_MS as f64);
        if acct.positions.contains_key(symbol) || excluded(symbol) || cooling {
            continue;
        }
        let Some(price) = input.price(symbol) else {
            continue;
        };
        let notional = cfg.initial(symbol).notional(equity, acct.balance);
        let (min_qty, step) = lot(input, symbol);
        let mut qty = round_to_step(notional / price, step);
        if cfg.ladder.round_up_to_min_qty && qty < min_qty {
            qty = min_qty;
        }
        if qty <= 0.0 {
            continue;
        }
        let notional = qty * price;
        if cfg
            .risk
            .max_total_exposure
            .is_some_and(|cap| total_notional + notional > cap * equity)
            || cfg
                .risk
                .max_symbol_exposure
                .is_some_and(|cap| notional > cap * equity)
        {
            continue;
        }
        total_notional += notional;
        slots -= 1;
        out.push(Order {
            symbol: symbol.clone(),
            side: cfg.side,
            order_side: cfg.side.opening(),
            qty,
            kind: OrderKind::Market,
            reduce_only: false,
            reason: Reason::Entry,
        });
    }
    out
}

/// Where the position's closing limit rests at `now`: the timed exit in
/// force, else the take-profit.
fn closing_limit(
    cfg: &StrategyConfig,
    acct: &Account,
    symbol: &str,
    pos: &Position,
    now: Ms,
) -> Option<f64> {
    let step = Ms::from(cfg.exit.timed_step_minutes.unwrap_or(1)) * MINUTE_MS;
    let mark = now.div_euclid(step) * step;
    let since = if pos.last_fill_ms > 0 {
        pos.last_fill_ms
    } else {
        pos.opened_ms
    };
    let age = (mark - since) as f64 / MINUTE_MS as f64;
    let timed = cfg
        .timed_exits(symbol)
        .iter()
        .filter(|t| {
            // A zero age holds from the fill on, before the next mark too.
            (t.after_minutes == 0.0 || age >= t.after_minutes)
                && pos.legs >= t.min_legs
                && t.max_legs.is_none_or(|m| pos.legs <= m)
        })
        .max_by(|a, b| a.after_minutes.total_cmp(&b.after_minutes));
    let take_profit = |tp: f64| pos.side.favourable(pos.avg_price, tp);
    match timed.map(|t| t.target) {
        Some(ExitTarget::TakeProfit(tp)) => Some(take_profit(tp)),
        Some(ExitTarget::Ma(level)) => ma_price(cfg, acct, symbol, &level, pos.side, now),
        None => cfg.take_profit(symbol).map(take_profit),
    }
}

/// `level` for `symbol` on the intraday bars completed by `at`.
fn ma_price(
    cfg: &StrategyConfig,
    acct: &Account,
    symbol: &str,
    level: &MaLevel,
    side: Side,
    at: Ms,
) -> Option<f64> {
    let width = bar_width(cfg)?;
    let average = acct.average_close(symbol, at, width, level.length)?;
    Some(level.price(side, average))
}

/// Whether `now` is a minute at which positions may open.
fn entry_due(cfg: &StrategyConfig, now: Ms) -> bool {
    cfg.entry
        .cadence_minutes
        .is_none_or(|m| now.div_euclid(MINUTE_MS) % Ms::from(m) == 0)
}

/// The entry band's level that rested during the minute closing at `now`:
/// `None` without a band, `Some(None)` while its average has no value.
fn band_level(cfg: &StrategyConfig, acct: &Account, symbol: &str, now: Ms) -> Option<Option<f64>> {
    let band = cfg.entry_band(symbol)?;
    Some(ma_price(cfg, acct, symbol, band, cfg.side, now - MINUTE_MS))
}

/// Whether every `entry.market_gates` condition holds.
pub fn market_open(cfg: &StrategyConfig, input: &DecisionInput) -> bool {
    cfg.entry.market_gates.iter().all(|g| match g {
        MarketGate::Symbol {
            symbol,
            feature,
            min,
            max,
        } => input
            .price(symbol)
            .and_then(|px| input.features.value(symbol, feature, px))
            .is_some_and(|v| in_bounds(v, *min, *max)),
        MarketGate::Breadth {
            feature,
            above,
            min_share,
            max_share,
        } => {
            let (mut n, mut up) = (0usize, 0usize);
            for inst in input.instruments {
                let s = inst.symbol.as_str();
                if let Some(v) = input
                    .price(s)
                    .and_then(|px| input.features.value(s, feature, px))
                {
                    n += 1;
                    up += usize::from(v > *above);
                }
            }
            n > 0 && in_bounds(up as f64 / n as f64, *min_share, *max_share)
        }
    })
}

/// Whether `now` falls in an hour where the strategy scans: one of
/// `entry.hours_utc` (any when empty) and, with sessions, a drawn session.
pub fn scanning(cfg: &StrategyConfig, now: Ms) -> bool {
    let e = &cfg.entry;
    let hour = now.rem_euclid(DAY_MS) / HOUR_MS;
    (e.hours_utc.is_empty() || e.hours_utc.iter().any(|&h| h as i64 == hour))
        && e.sessions
            .as_ref()
            .is_none_or(|s| s.is_session(now, &e.hours_utc))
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
    acct: &Account,
    symbol: &str,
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
        let run = if !t.threshold_on_close {
            profit(pos, pos.best_price)
        } else if pos.best_close > 0.0 {
            profit(pos, pos.best_close)
        } else {
            0.0
        };
        let pullback = -pos.side.sign() * (price / pos.best_price - 1.0);
        if t.due(now)
            && run >= t.threshold
            && pullback >= t.retracement
            && t.min_profit.is_none_or(|p| profit(pos, price) >= p)
            && t.recent_high.is_none_or(|r| {
                bar_width(cfg)
                    .and_then(|w| acct.highest_high_since(symbol, now, w, r.bars, pos.last_fill_ms))
                    .is_some_and(|h| profit(pos, h) >= r.min)
            })
        {
            return Some(Reason::TrailingExit);
        }
    }
    if let Some(x) = &cfg.exit.signal
        && signals_hold(cfg, acct, symbol, &x.signals, now)
        && x.min_profit.is_none_or(|p| {
            // The bar's close: a later price would let an hourly step made
            // late close what the minute's own decision kept.
            bar_width(cfg)
                .and_then(|w| acct.last_closes(symbol, now, w, 1))
                .is_some_and(|c| profit(pos, c[0]) >= p)
        })
    {
        return Some(Reason::SignalExit);
    }
    None
}

/// How far `price` is in favour of the position's average, as a fraction.
fn profit(pos: &Position, price: f64) -> f64 {
    pos.side.sign() * (price / pos.avg_price - 1.0)
}

/// Whether an intraday bar of `symbol` completes at `now` with every one of
/// `signals` holding on it.
fn signals_hold(
    cfg: &StrategyConfig,
    acct: &Account,
    symbol: &str,
    signals: &[BarCondition],
    now: Ms,
) -> bool {
    let Some(width) = bar_width(cfg) else {
        return false;
    };
    now.rem_euclid(width) == 0 && signals.iter().all(|c| c.holds(acct, symbol, now, width))
}

fn bar_width(cfg: &StrategyConfig) -> Option<Ms> {
    Some(Ms::from(cfg.intraday?.bar_minutes) * MINUTE_MS)
}

/// Whether `entry.sell_off_pause` holds entries back at `now`.
fn sell_off_paused(cfg: &StrategyConfig, acct: &Account, now: Ms) -> bool {
    let (Some(p), Some(width)) = (cfg.entry.sell_off_pause, bar_width(cfg)) else {
        return false;
    };
    let symbols = cfg.universe.include.as_deref().unwrap_or_default();
    let closes: Option<Vec<Vec<f64>>> = symbols
        .iter()
        .map(|s| acct.last_closes(s, now, width, p.bars + p.within_bars))
        .collect();
    let Some(closes) = closes else {
        return true;
    };
    (0..p.within_bars).any(|i| closes.iter().all(|c| c[i + p.bars] / c[i] - 1.0 <= -p.drop))
}

/// The add that brings the position to `k + 1` fills: a resting limit at the
/// trigger, or in scan mode a market order when price is already at or past
/// it. `queued` is the quantity of the position's adds resting ahead of this
/// one, counted against the exposure caps.
#[allow(clippy::too_many_arguments)]
fn next_add(
    cfg: &StrategyConfig,
    input: &DecisionInput,
    symbol: &str,
    pos: &Position,
    equity: f64,
    total_notional: f64,
    price: f64,
    k: u32,
    queued: f64,
) -> Option<Order> {
    let ladder = &cfg.ladder;
    if k >= ladder.max_legs
        || ladder
            .max_cost_to_add
            .is_some_and(|cap| pos.qty * pos.avg_price >= cap)
    {
        return None;
    }
    let leg = cfg.leg(k as usize - 1)?;
    let distance = cfg.leg_distance(symbol, k as usize - 1, leg);
    let mut trigger = match leg.from {
        LegAnchor::AvgPrice => pos.side.adverse(pos.avg_price, distance),
        LegAnchor::LastFill => pos.side.adverse(pos.last_fill_price, distance),
        LegAnchor::FirstFill if pos.first_fill_price > 0.0 => pos
            .side
            .adverse(pos.first_fill_price, distance * f64::from(k)),
        LegAnchor::FirstFillAbsolute if pos.first_fill_price > 0.0 => {
            pos.side.adverse(pos.first_fill_price, distance)
        }
        // Without its first fill the position cannot place the grid.
        LegAnchor::FirstFill | LegAnchor::FirstFillAbsolute => return None,
    };
    if trigger <= 0.0 {
        return None;
    }
    if ladder.add_mode == AddMode::Scan {
        // Short: add once price >= trigger; long: once price <= trigger.
        if pos.side.sign() * (price - trigger) > 0.0 {
            return None;
        }
        trigger = price;
    }
    if let Some(d) = ladder.max_add_distance
        && pos.side.sign() * (trigger / pos.avg_price - 1.0) < -d
    {
        return None;
    }
    let conditions_hold = ladder.add_conditions.iter().all(|c| {
        input
            .features
            .value(symbol, &c.feature, price)
            .is_some_and(|v| c.holds(v))
    });
    if !conditions_hold {
        return None;
    }
    let target = match leg.from {
        LegAnchor::FirstFill | LegAnchor::FirstFillAbsolute => {
            pos.first_fill_qty
                * (0..k as usize)
                    .filter_map(|n| cfg.leg(n))
                    .map(|l| l.qty_mult)
                    .product::<f64>()
        }
        _ => pos.last_fill_qty * leg.qty_mult,
    };
    let qty = round_to_step(target, lot(input, symbol).1);
    if qty <= 0.0 {
        return None;
    }
    let added = qty * trigger;
    let held = (pos.qty + queued) * trigger;
    if let Some(cap) = cfg.risk.max_symbol_exposure
        && held + added > cap * equity
    {
        return None;
    }
    if let Some(cap) = cfg.risk.max_total_exposure {
        // Other positions at today's price, this one at the trigger.
        if total_notional - pos.notional(price) + held + added > cap * equity {
            return None;
        }
    }
    Some(Order {
        symbol: symbol.to_string(),
        side: pos.side,
        order_side: pos.side.opening(),
        qty,
        kind: match ladder.add_mode {
            AddMode::Resting => OrderKind::Limit { price: trigger },
            AddMode::Scan => OrderKind::Market,
        },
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
    if let Some(gap) = entry.min_gap_minutes {
        let last = input.account.last_opened_ms;
        if last > 0 && input.now - last < Ms::from(gap) * MINUTE_MS {
            return;
        }
        slots = slots.min(1);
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
        if !ok || !pulled_back(cfg, input, symbol, price) {
            continue;
        }
        let signals = cfg.entry_signals(symbol);
        if !signals.is_empty() && !signals_hold(cfg, input.account, symbol, signals, input.now) {
            continue;
        }
        // After the signals: it is the same for every candidate and costly.
        if sell_off_paused(cfg, input.account, input.now) {
            return;
        }
        let kind = match band_level(cfg, input.account, symbol, input.now) {
            None => OrderKind::Market,
            Some(Some(level)) if price == level => OrderKind::Limit { price },
            Some(Some(level)) if cfg.side.sign() * (price - level) < 0.0 => OrderKind::Market,
            Some(_) => continue,
        };
        let notional = cfg.initial(symbol).notional(equity, input.account.balance);
        let (min_qty, step) = lot(input, symbol);
        let mut qty = round_to_step(notional / price, step);
        if cfg.ladder.round_up_to_min_qty && qty < min_qty {
            qty = min_qty;
        }
        if qty <= 0.0 {
            continue;
        }
        let notional = qty * price;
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
            qty,
            kind,
            reduce_only: false,
            reason: Reason::Entry,
        });
    }
}

/// The symbol's minimum order quantity and quantity step (0 when unknown).
fn lot(input: &DecisionInput, symbol: &str) -> (f64, f64) {
    input
        .instruments
        .iter()
        .find(|i| i.symbol == symbol)
        .map_or((0.0, 0.0), |i| (i.min_qty, i.qty_step))
}

/// `qty` rounded to the nearest multiple of `step`; unchanged when `step` is 0.
pub fn round_to_step(qty: f64, step: f64) -> f64 {
    if step > 0.0 {
        let n = (qty / step).round();
        // Printed the way the exchange states the step (0.1 x 3 = 0.30000000000000004).
        let decimals = (-step.log10()).ceil().max(0.0) as i32 + 1;
        let scale = 10f64.powi(decimals);
        (n * step * scale).round() / scale
    } else {
        qty
    }
}

/// Whether `price` has pulled back far enough for the symbol's entry
/// pullback; true when it has none, false while its range is unobserved.
fn pulled_back(cfg: &StrategyConfig, input: &DecisionInput, symbol: &str, price: f64) -> bool {
    let Some(p) = cfg.entry_pullback(symbol) else {
        return true;
    };
    input
        .account
        .flat_range
        .get(symbol)
        .is_some_and(|&(high, low)| match cfg.side {
            Side::Long => price <= high * (1.0 - p),
            Side::Short => price >= low * (1.0 + p),
        })
}

/// Where a flat symbol's pullback entry triggers inside `bar`, its latest
/// 1m candle, already observed into the flat range: the pullback level
/// from the range's extreme, crossed inside the candle. `None` when the
/// symbol has no pullback, the level was not reached, the candle opened past
/// it (the price was there before the entry gates were checked at this
/// close), or the candle itself set the extreme (the order of its high and
/// low is unknown); the close rule then applies.
/// Executors fill the entry there instead of at the close, as a trailing
/// entry resting on the exchange would.
pub fn pullback_trigger(
    cfg: &StrategyConfig,
    account: &Account,
    symbol: &str,
    bar: &Candle,
) -> Option<f64> {
    let p = cfg.entry_pullback(symbol)?;
    let &(high, low) = account.flat_range.get(symbol)?;
    match cfg.side {
        Side::Long => {
            let level = high * (1.0 - p);
            (bar.high < high && bar.open > level && bar.low <= level).then_some(level)
        }
        Side::Short => {
            let level = low * (1.0 + p);
            (bar.low > low && bar.open < level && bar.high >= level).then_some(level)
        }
    }
}

/// The price at which flat `symbol` opens inside `bar`, its latest 1m candle,
/// when that is not the candle's close: its pullback level
/// ([`pullback_trigger`]), or its entry band when the candle reached it (the
/// open when the candle opened past it). `bar` is already observed into the
/// flat range, unless a position closed inside it: its extremes may then come
/// from before the close, and the close rule applies.
pub fn entry_trigger(
    cfg: &StrategyConfig,
    account: &Account,
    symbol: &str,
    bar: &Candle,
) -> Option<f64> {
    let Some(level) = band_level(cfg, account, symbol, bar.ts + MINUTE_MS) else {
        return pullback_trigger(cfg, account, symbol, bar);
    };
    let level = level?;
    let &(high, low) = account.flat_range.get(symbol)?;
    if bar.high > high || bar.low < low {
        return None;
    }
    match cfg.side {
        Side::Long => (bar.low <= level).then(|| level.min(bar.open)),
        Side::Short => (bar.high >= level).then(|| level.max(bar.open)),
    }
}

/// Eligible symbols with their price, best score first. The score of a symbol
/// is the weighted sum of its cross-sectional percentile on each term; with
/// no terms the order is that of `universe.include`.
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
    let listed = |s: &str| {
        let list = u.include.as_ref().filter(|_| cfg.score.terms.is_empty())?;
        list.iter().position(|x| x == s)
    };
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| {
        score[b]
            .total_cmp(&score[a])
            .then_with(|| listed(rows[a].0).cmp(&listed(rows[b].0)))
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
    use crate::domain::account::tests::x;
    use crate::domain::market::{Candle, OrderSide, Side};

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
                min_qty: 0.0,
                qty_step: 0.0,
                margin_tiers: Vec::new(),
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
        c.ladder.legs = vec![crate::domain::strategy::Leg {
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

    fn scan_cfg(ladder: serde_json::Value, entry: serde_json::Value) -> StrategyConfig {
        let mut c = cfg(entry, serde_json::json!({ "max_positions": 1 }));
        let mut v = serde_json::to_value(&c).unwrap();
        v["ladder"] = ladder;
        c = StrategyConfig::from_json(&v.to_string()).unwrap();
        c
    }

    fn adds(plan: &Plan) -> Vec<&Order> {
        plan.market
            .iter()
            .chain(&plan.resting)
            .filter(|o| o.reason == Reason::Add)
            .collect()
    }

    #[test]
    fn scan_adds_are_market_orders_once_price_is_past_the_trigger() {
        let c = scan_cfg(
            serde_json::json!({
                "initial": { "quote": 10.0 }, "max_legs": 3, "add_mode": "scan",
                "legs": [ { "distance": 0.1, "from": "avg_price", "qty_mult": 2.0 } ]
            }),
            serde_json::json!({ "top_n": 1, "hours_utc": [1] }),
        );
        let (inst, mut prices, store) = world(1, &c);
        let mut acct = Account::new(1000.0);
        acct.apply_fill("S0", &x(Side::Short, OrderSide::Sell, 1.0, 100.0, 0.0, 0));
        let mut at = |px: f64, h: i64| {
            prices.insert("S0".into(), px);
            decide(
                &c,
                &DecisionInput {
                    now: h * HOUR_MS,
                    instruments: &inst,
                    prices: &prices,
                    features: &store,
                    account: &acct,
                },
            )
        };
        assert!(adds(&at(109.0, 1)).is_empty());
        let plan = at(112.0, 1);
        let a = adds(&plan);
        assert_eq!(a.len(), 1);
        assert_eq!((a[0].kind, a[0].qty), (OrderKind::Market, 2.0));
        // Outside a scan hour nothing is added, at market or resting.
        assert!(adds(&at(112.0, 2)).is_empty());
    }

    #[test]
    fn cost_cap_and_add_conditions_stop_adds() {
        let ladder = |extra: serde_json::Value| {
            let mut l = serde_json::json!({
                "initial": { "quote": 10.0 }, "max_legs": 5,
                "legs": [ { "distance": 0.1, "from": "avg_price", "qty_mult": 1.0 } ]
            });
            l.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            l
        };
        let (inst, prices, store) = world(
            1,
            &cfg(
                serde_json::json!({ "top_n": 1 }),
                serde_json::json!({ "max_positions": 1 }),
            ),
        );
        let mut acct = Account::new(1000.0);
        acct.apply_fill("S0", &x(Side::Short, OrderSide::Sell, 1.0, 100.0, 0.0, 0));
        let run = |c: &StrategyConfig| {
            adds(&decide(
                c,
                &DecisionInput {
                    now: HOUR_MS,
                    instruments: &inst,
                    prices: &prices,
                    features: &store,
                    account: &acct,
                },
            ))
            .len()
        };
        let entry = serde_json::json!({ "top_n": 1 });
        // Cost is 1 x 100 = 100.
        assert_eq!(
            run(&scan_cfg(
                ladder(serde_json::json!({ "max_cost_to_add": 100.01 })),
                entry.clone()
            )),
            1
        );
        assert_eq!(
            run(&scan_cfg(
                ladder(serde_json::json!({ "max_cost_to_add": 100.0 })),
                entry.clone()
            )),
            0
        );
        // S0 trades at the close an hour back: its return is 0.
        let cond = |min: f64| serde_json::json!({ "add_conditions": [ { "feature": "ret", "min": min } ] });
        assert_eq!(run(&scan_cfg(ladder(cond(-0.01)), entry.clone())), 1);
        assert_eq!(run(&scan_cfg(ladder(cond(0.01)), entry)), 0);
    }

    #[test]
    fn max_add_distance_stops_adds_far_from_the_average() {
        let ladder = |mode: &str, max: f64| {
            serde_json::json!({
                "initial": { "quote": 10.0 }, "max_legs": 5, "add_mode": mode,
                "max_add_distance": max,
                "legs": [ { "distance": 0.1, "from": "avg_price", "qty_mult": 1.0 } ]
            })
        };
        let entry = serde_json::json!({ "top_n": 1 });
        let (inst, mut prices, store) = world(1, &scan_cfg(ladder("scan", 1.0), entry.clone()));
        let mut acct = Account::new(1000.0);
        acct.apply_fill("S0", &x(Side::Short, OrderSide::Sell, 1.0, 100.0, 0.0, 0));
        let mut run = |c: &StrategyConfig, px: f64| {
            prices.insert("S0".into(), px);
            adds(&decide(
                c,
                &DecisionInput {
                    now: HOUR_MS,
                    instruments: &inst,
                    prices: &prices,
                    features: &store,
                    account: &acct,
                },
            ))
            .len()
        };
        // Short at 100: a scan at 150 is 50% against the average.
        assert_eq!(run(&scan_cfg(ladder("scan", 0.5), entry.clone()), 150.0), 1);
        assert_eq!(
            run(&scan_cfg(ladder("scan", 0.49), entry.clone()), 150.0),
            0
        );
        // A resting add's trigger (110) is 10% away.
        assert_eq!(
            run(&scan_cfg(ladder("resting", 0.11), entry.clone()), 100.0),
            1
        );
        assert_eq!(run(&scan_cfg(ladder("resting", 0.09), entry), 100.0), 0);
    }

    #[test]
    fn market_gates_close_entries() {
        let with = |gate: serde_json::Value| {
            cfg(
                serde_json::json!({ "top_n": 4, "market_gates": [gate] }),
                serde_json::json!({ "max_positions": 5 }),
            )
        };
        // Returns: S0 0%, S1 10%, S2 20%, S3 30%.
        let (inst, prices, store) = world(
            4,
            &with(serde_json::json!({ "kind": "breadth", "feature": "ret", "above": 0.0 })),
        );
        let acct = Account::new(1000.0);
        let opened = |c: &StrategyConfig| {
            entries(&decide(
                c,
                &DecisionInput {
                    now: HOUR_MS,
                    instruments: &inst,
                    prices: &prices,
                    features: &store,
                    account: &acct,
                },
            ))
            .len()
        };
        let sym = |max: f64| serde_json::json!({ "kind": "symbol", "symbol": "S1", "feature": "ret", "max": max });
        assert_eq!(opened(&with(sym(0.11))), 4);
        assert_eq!(opened(&with(sym(0.09))), 0);
        let missing =
            serde_json::json!({ "kind": "symbol", "symbol": "BTC", "feature": "ret", "max": 1.0 });
        assert_eq!(opened(&with(missing)), 0);
        // 3 of 4 are up more than 5%.
        let breadth = |max: f64| serde_json::json!({ "kind": "breadth", "feature": "ret", "above": 0.05, "max_share": max });
        assert_eq!(opened(&with(breadth(0.75))), 4);
        assert_eq!(opened(&with(breadth(0.7))), 0);
    }

    #[test]
    fn sessions_gate_entries() {
        let with = |per_day: f64| {
            cfg(
                serde_json::json!({ "top_n": 1, "sessions": { "per_day": per_day, "seed": 3 } }),
                serde_json::json!({ "max_positions": 1 }),
            )
        };
        let (inst, prices, store) = world(2, &with(0.0));
        let acct = Account::new(1000.0);
        let opened = |c: &StrategyConfig| {
            (0..48)
                .filter(|h| {
                    !entries(&decide(
                        c,
                        &DecisionInput {
                            now: h * HOUR_MS,
                            instruments: &inst,
                            prices: &prices,
                            features: &store,
                            account: &acct,
                        },
                    ))
                    .is_empty()
                })
                .count()
        };
        assert_eq!(opened(&with(0.0)), 0);
        assert_eq!(opened(&with(24.0)), 48);
        let some = opened(&with(3.0));
        assert!((1..48).contains(&some), "{some}");
        assert_eq!(
            some,
            (0..48)
                .filter(|h| scanning(&with(3.0), h * HOUR_MS))
                .count()
        );
    }

    #[test]
    fn example_short_scan_config_loads() {
        let s = include_str!("../../../../configs/example_short_scan.json");
        let c = StrategyConfig::from_json(s).unwrap();
        assert_eq!(c.ladder.add_mode, AddMode::Scan);
        assert!(c.entry.sessions.is_some());
    }

    #[test]
    fn example_short_ladder_config_loads() {
        let s = include_str!("../../../../configs/example_short_ladder.json");
        let c = StrategyConfig::from_json(s).unwrap();
        assert_eq!(c.leg(0).unwrap().qty_mult, 1.0);
        assert_eq!(c.leg(7).unwrap().from, LegAnchor::LastFill);
    }

    fn grid_cfg() -> StrategyConfig {
        let v = serde_json::json!({
            "version": 1, "name": "t", "side": "long",
            "features": { "ret": { "kind": "return", "hours": 1 } },
            "universe": { "include": ["S0", "S1"] },
            "score": { "terms": [ { "feature": "ret", "weight": 1.0 } ] },
            "entry": { "top_n": 2, "every_minute": true },
            "ladder": {
                "initial": { "quote": 1.0 },
                "repeat": { "distance": 0.01, "from": "first_fill", "qty_mult": 1.42 },
                "max_legs": 60,
                "round_up_to_min_qty": true
            },
            "exit": { "take_profit": 0.01 },
            "risk": { "max_positions": 2 },
            "symbols": { "S1": { "leg_distance": 0.02, "take_profit": 0.03, "entry_pullback": 0.05 } }
        });
        StrategyConfig::from_json(&v.to_string()).unwrap()
    }

    fn plan_for(
        c: &StrategyConfig,
        inst: &[Instrument],
        prices: &BTreeMap<String, f64>,
        store: &FeatureStore,
        acct: &Account,
    ) -> Plan {
        decide(
            c,
            &DecisionInput {
                now: HOUR_MS,
                instruments: inst,
                prices,
                features: store,
                account: acct,
            },
        )
    }

    #[test]
    fn first_fill_grid_spaces_adds_and_sizes_them_from_the_first_quantity() {
        let c = grid_cfg();
        let (mut inst, prices, store) = world(2, &c);
        inst[0].qty_step = 0.01;
        let mut acct = Account::new(1000.0);
        acct.apply_fill("S0", &x(Side::Long, OrderSide::Buy, 0.01, 100.0, 0.0, 0));
        acct.apply_fill("S0", &x(Side::Long, OrderSide::Buy, 0.01, 99.0, 0.0, 1));
        acct.apply_fill("S0", &x(Side::Long, OrderSide::Buy, 0.02, 98.0, 0.0, 2));
        let plan = plan_for(&c, &inst, &prices, &store, &acct);
        let add = plan
            .resting
            .iter()
            .find(|o| o.reason == Reason::Add)
            .unwrap();
        // Add 3 rests 3 steps below the first fill, sized 0.01 x 1.42^3 = 0.0286.
        assert_eq!(add.kind, OrderKind::Limit { price: 97.0 });
        assert_eq!(add.qty, 0.03);
        let tp = plan
            .resting
            .iter()
            .find(|o| o.reason == Reason::TakeProfit)
            .unwrap();
        let avg = (1.0 + 0.99 + 1.96) / 0.04;
        assert_eq!(tp.kind, OrderKind::Limit { price: avg * 1.01 });
    }

    #[test]
    fn symbol_overrides_replace_leg_distance_and_take_profit() {
        let c = grid_cfg();
        let (inst, prices, store) = world(2, &c);
        let mut acct = Account::new(1000.0);
        acct.apply_fill("S1", &x(Side::Long, OrderSide::Buy, 1.0, 100.0, 0.0, 0));
        let plan = plan_for(&c, &inst, &prices, &store, &acct);
        let kinds: Vec<(Reason, OrderKind)> =
            plan.resting.iter().map(|o| (o.reason, o.kind)).collect();
        assert!(
            kinds.contains(&(Reason::Add, OrderKind::Limit { price: 98.0 })),
            "{kinds:?}"
        );
        assert!(
            kinds.contains(&(Reason::TakeProfit, OrderKind::Limit { price: 103.0 })),
            "{kinds:?}"
        );
    }

    #[test]
    fn a_symbol_initial_replaces_the_strategy_first_order() {
        let mut v = serde_json::to_value(grid_cfg()).unwrap();
        v["symbols"]["S1"]["initial"] = serde_json::json!({ "quote": 3.0 });
        v["entry"]["pullback"] = serde_json::Value::Null;
        v["symbols"]["S1"]["entry_pullback"] = serde_json::Value::Null;
        let c = StrategyConfig::from_json(&v.to_string()).unwrap();
        let (mut inst, prices, store) = world(2, &c);
        for i in &mut inst {
            i.qty_step = 0.01;
        }
        let acct = Account::new(1000.0);
        let plan = plan_for(&c, &inst, &prices, &store, &acct);
        let qty = |s: &str| {
            plan.market
                .iter()
                .find(|o| o.symbol == s && o.reason == Reason::Entry)
                .map(|o| o.qty)
                .unwrap()
        };
        let price = |s: &str| prices[s];
        assert_eq!(qty("S0"), round_to_step(1.0 / price("S0"), 0.01));
        assert_eq!(qty("S1"), round_to_step(3.0 / price("S1"), 0.01));
    }

    #[test]
    fn a_pullback_triggers_inside_the_candle_at_its_level() {
        let c = grid_cfg();
        // S1's pullback is 5% (see grid_cfg); its range high is 116.
        let mut acct = Account::new(1000.0);
        acct.observe_flat("S1", 116.0, 109.0);
        let bar = |open, high, low| Candle {
            ts: 0,
            open,
            high,
            low,
            close: open,
            turnover: 0.0,
        };
        let level = 116.0 * 0.95;
        assert_eq!(
            pullback_trigger(&c, &acct, "S1", &bar(112.0, 112.5, 110.0)),
            Some(level)
        );
        assert_eq!(
            pullback_trigger(&c, &acct, "S1", &bar(109.0, 109.5, 108.0)),
            None
        );
        assert_eq!(
            pullback_trigger(&c, &acct, "S1", &bar(112.0, 112.5, 111.0)),
            None
        );
        // The candle that set the high: its low may have come first.
        acct.observe_flat("S1", 118.0, 100.0);
        assert_eq!(
            pullback_trigger(&c, &acct, "S1", &bar(112.0, 118.0, 100.0)),
            None
        );
        assert_eq!(
            pullback_trigger(&c, &acct, "S0", &bar(112.0, 112.5, 1.0)),
            None
        );
    }

    #[test]
    fn pullback_entries_wait_for_the_pullback_from_the_observed_high() {
        let c = grid_cfg();
        let (inst, prices, store) = world(2, &c);
        // S1 is priced 110: unobserved, then too close to its high, then pulled back.
        let mut acct = Account::new(1000.0);
        assert_eq!(
            entries(&plan_for(&c, &inst, &prices, &store, &acct)),
            vec!["S0"]
        );
        acct.observe_flat("S1", 114.0, 109.0);
        assert_eq!(
            entries(&plan_for(&c, &inst, &prices, &store, &acct)),
            vec!["S0"]
        );
        acct.observe_flat("S1", 116.0, 109.0);
        assert_eq!(
            entries(&plan_for(&c, &inst, &prices, &store, &acct)),
            vec!["S1", "S0"]
        );
        // A close restarts the range at the closing price.
        acct.apply_fill("S1", &x(Side::Long, OrderSide::Buy, 1.0, 110.0, 0.0, 0));
        acct.apply_fill("S1", &x(Side::Long, OrderSide::Sell, 1.0, 112.0, 0.0, 1));
        assert_eq!(acct.flat_range["S1"], (112.0, 112.0));
        assert_eq!(
            entries(&plan_for(&c, &inst, &prices, &store, &acct)),
            vec!["S0"]
        );
    }

    #[test]
    fn entries_round_to_the_step_and_up_to_the_minimum() {
        let mut c = grid_cfg();
        let (mut inst, prices, store) = world(1, &c);
        inst[0].min_qty = 0.05;
        inst[0].qty_step = 0.01;
        let acct = Account::new(1000.0);
        // 1 USDT at 100 = 0.01, below the 0.05 minimum.
        let plan = plan_for(&c, &inst, &prices, &store, &acct);
        assert_eq!(plan.market[0].qty, 0.05);
        c.ladder.round_up_to_min_qty = false;
        let plan = plan_for(&c, &inst, &prices, &store, &acct);
        assert_eq!(plan.market[0].qty, 0.01);
        assert_eq!(round_to_step(0.0286, 0.01), 0.03);
        assert_eq!(round_to_step(2.6, 1.0), 3.0);
        assert_eq!(round_to_step(0.123, 0.0), 0.123);
    }

    /// `grid_cfg` without its pullback, on 15-minute bars, with `patch` applied.
    fn intraday_cfg(patch: &dyn Fn(&mut serde_json::Value)) -> Result<StrategyConfig, String> {
        let mut v = serde_json::to_value(grid_cfg()).unwrap();
        v["symbols"] = serde_json::json!({});
        v["intraday"] = serde_json::json!({ "bar_minutes": 15 });
        patch(&mut v);
        StrategyConfig::from_json(&v.to_string()).map_err(|e| e.to_string())
    }

    const BAR: Ms = 15 * MINUTE_MS;

    /// Closes 100 and 102 of the two 15-minute bars ending at 00:45 and 01:00.
    fn with_closes(symbol: &str) -> Account {
        let mut a = Account::new(1000.0);
        a.observe_close(symbol, 3 * BAR, 100.0, BAR, 3);
        a.observe_close(symbol, 4 * BAR, 102.0, BAR, 3);
        a
    }

    #[test]
    fn an_average_needs_every_bar_it_covers() {
        let mut a = with_closes("A");
        assert_eq!(a.average_close("A", 4 * BAR, BAR, 2), Some(101.0));
        assert_eq!(a.average_close("A", 5 * BAR - 1, BAR, 2), Some(101.0));
        assert_eq!(a.average_close("A", 4 * BAR - 1, BAR, 1), Some(100.0));
        assert_eq!(a.average_close("A", 4 * BAR, BAR, 3), None);
        assert_eq!(a.average_close("A", 5 * BAR, BAR, 1), None);
        assert_eq!(a.average_close("B", 4 * BAR, BAR, 1), None);
        // A gap: the bar ending at 01:15 is missing.
        a.observe_close("A", 6 * BAR, 104.0, BAR, 3);
        assert_eq!(a.average_close("A", 6 * BAR, BAR, 2), None);
        // Off the grid, or older than the last: ignored.
        a.observe_close("A", 6 * BAR + MINUTE_MS, 1.0, BAR, 3);
        a.observe_close("A", 5 * BAR, 1.0, BAR, 3);
        a.observe_close("A", 7 * BAR, 106.0, BAR, 3);
        let kept: Vec<f64> = a.closes["A"].iter().map(|c| c.1).collect();
        assert_eq!(kept, vec![102.0, 104.0, 106.0]);
    }

    #[test]
    fn a_band_enters_at_its_level_as_a_limit_or_past_it_at_the_market() {
        let c = intraday_cfg(&|v| {
            v["entry"]["band"] = serde_json::json!({ "length": 2, "offset": -0.02 });
            v["symbols"] =
                serde_json::json!({ "S1": { "entry_band": { "length": 1, "offset": -0.5 } } });
        })
        .unwrap();
        assert_eq!(
            c.intraday_history(),
            Some(crate::domain::account::IntradayHistory {
                width: BAR,
                closes: 2,
                highs: 0
            })
        );
        let (inst, mut prices, store) = world(2, &c);
        let mut acct = with_closes("S0");
        acct.observe_close("S1", 4 * BAR, 102.0, BAR, 3);
        let level = 101.0 * 0.98;
        let kinds = |acct: &Account, prices: &BTreeMap<String, f64>, now: Ms| {
            let input = DecisionInput {
                now,
                instruments: &inst,
                prices,
                features: &store,
                account: acct,
            };
            let plan = decide(&c, &input);
            plan.market
                .iter()
                .map(|o| (o.symbol.clone(), o.kind))
                .collect::<Vec<_>>()
        };
        let now = 4 * BAR + MINUTE_MS;
        assert_eq!(kinds(&acct, &prices, now), vec![]);
        prices.insert("S0".into(), level);
        assert_eq!(
            kinds(&acct, &prices, now),
            vec![("S0".to_string(), OrderKind::Limit { price: level })]
        );
        prices.insert("S0".into(), 90.0);
        assert_eq!(
            kinds(&acct, &prices, now),
            vec![("S0".to_string(), OrderKind::Market)]
        );
        // In the minute that closes the 01:00 bar the level still read the
        // bars before it, and one of them is missing.
        assert_eq!(kinds(&acct, &prices, 4 * BAR), vec![]);

        let bar = |open, low| Candle {
            ts: 4 * BAR,
            open,
            high: 101.0,
            low,
            close: 101.0,
            turnover: 0.0,
        };
        acct.observe_flat("S0", 101.0, 90.0);
        assert_eq!(
            entry_trigger(&c, &acct, "S0", &bar(100.0, 98.0)),
            Some(level)
        );
        assert_eq!(entry_trigger(&c, &acct, "S0", &bar(98.0, 97.0)), Some(98.0));
        assert_eq!(entry_trigger(&c, &acct, "S0", &bar(100.0, 99.5)), None);
        // A position closed inside the candle: its low may have come first.
        acct.flat_range.insert("S0".into(), (100.5, 100.5));
        assert_eq!(entry_trigger(&c, &acct, "S0", &bar(100.0, 98.0)), None);
    }

    #[test]
    fn entries_wait_for_the_cadence_minute() {
        let c = intraday_cfg(&|v| v["entry"]["cadence_minutes"] = 5.into()).unwrap();
        let (inst, prices, store) = world(1, &c);
        let acct = Account::new(1000.0);
        let at = |now| {
            let input = DecisionInput {
                now,
                instruments: &inst,
                prices: &prices,
                features: &store,
                account: &acct,
            };
            entries(&decide(&c, &input)).len()
        };
        assert_eq!(at(HOUR_MS + 4 * MINUTE_MS), 0);
        assert_eq!(at(HOUR_MS + 5 * MINUTE_MS), 1);
    }

    /// A long on 1m bars that opens on a one-bar fall of 1% or more, in the
    /// order S1, S0, with `patch` applied.
    fn signal_cfg(patch: &dyn Fn(&mut serde_json::Value)) -> Result<StrategyConfig, String> {
        intraday_cfg(&|v| {
            v["intraday"]["bar_minutes"] = 1.into();
            v["universe"]["include"] = serde_json::json!(["S1", "S0"]);
            v["score"]["terms"] = serde_json::json!([]);
            v["entry"]["signals"] = serde_json::json!([
                { "signal": { "kind": "return", "bars": 1 }, "max": -0.01 }
            ]);
            patch(v);
        })
    }

    /// Feeds each symbol's closes as the 1m bars ending at `end` and before.
    fn feed(acct: &mut Account, c: &StrategyConfig, end: Ms, closes: &[(&str, &[f64])]) {
        let h = c.intraday_history().unwrap();
        for (s, closes) in closes {
            for (i, &close) in closes.iter().rev().enumerate().rev() {
                acct.observe_bar(s, end - i as Ms * MINUTE_MS, close, close, &h);
            }
        }
    }

    fn market_at(c: &StrategyConfig, acct: &Account, now: Ms, price: f64) -> Vec<(String, Reason)> {
        let (inst, _, store) = world(2, c);
        let prices = BTreeMap::from([("S0".to_string(), price), ("S1".to_string(), price)]);
        let input = DecisionInput {
            now,
            instruments: &inst,
            prices: &prices,
            features: &store,
            account: acct,
        };
        let orders = decide(c, &input).market;
        orders.into_iter().map(|o| (o.symbol, o.reason)).collect()
    }

    fn opened(symbols: &[&str]) -> Vec<(String, Reason)> {
        let entry = |s: &&str| (s.to_string(), Reason::Entry);
        symbols.iter().map(entry).collect()
    }

    #[test]
    fn signals_open_at_the_bar_they_hold_on_in_the_listed_order() {
        let c = signal_cfg(&|_| {}).unwrap();
        assert!(c.enters_by_the_minute("S0"));
        let now = HOUR_MS + 7 * MINUTE_MS;
        let mut acct = Account::new(1000.0);
        assert_eq!(market_at(&c, &acct, now, 99.0), vec![], "no bars yet");
        feed(
            &mut acct,
            &c,
            now,
            &[("S0", &[100.0, 99.0]), ("S1", &[100.0, 99.0])],
        );
        assert_eq!(market_at(&c, &acct, now, 99.0), opened(&["S1", "S0"]));
        // The next minute has no completed bar yet, then one that did not fall.
        assert_eq!(market_at(&c, &acct, now + MINUTE_MS, 99.0), vec![]);
        feed(
            &mut acct,
            &c,
            now + MINUTE_MS,
            &[("S0", &[99.0]), ("S1", &[97.0])],
        );
        assert_eq!(market_at(&c, &acct, now + MINUTE_MS, 97.0), opened(&["S1"]));
        // A symbol's own list replaces the strategy's.
        let own = signal_cfg(&|v| {
            v["symbols"] = serde_json::json!({ "S1": { "entry_signals": [
                { "signal": { "kind": "return", "bars": 1 }, "max": -0.03 }
            ] } });
        })
        .unwrap();
        assert_eq!(market_at(&own, &acct, now + MINUTE_MS, 97.0), vec![]);
    }

    #[test]
    fn signals_on_wider_bars_hold_only_where_one_completes() {
        let c = signal_cfg(&|v| v["intraday"]["bar_minutes"] = 5.into()).unwrap();
        let mut acct = Account::new(1000.0);
        let h = c.intraday_history().unwrap();
        for (i, close) in [(0, 100.0), (5, 99.0)] {
            acct.observe_bar("S0", HOUR_MS + i * MINUTE_MS, close, close, &h);
        }
        let at = |m: Ms| market_at(&c, &acct, HOUR_MS + m * MINUTE_MS, 99.0);
        assert_eq!(at(5), opened(&["S0"]));
        assert_eq!(at(6), vec![]);
    }

    #[test]
    fn a_minimum_gap_opens_one_position_at_a_time() {
        let c = signal_cfg(&|v| v["entry"]["min_gap_minutes"] = 5.into()).unwrap();
        let now = 2 * HOUR_MS;
        let mut acct = Account::new(1000.0);
        let fall: &[(&str, &[f64])] = &[("S0", &[100.0, 99.0]), ("S1", &[100.0, 99.0])];
        feed(&mut acct, &c, now, fall);
        assert_eq!(market_at(&c, &acct, now, 99.0), opened(&["S1"]));
        for (minutes_ago, expected) in [(4, vec![]), (5, opened(&["S1"]))] {
            // Opened and closed since: the gap counts from the opening.
            let ts = now - minutes_ago * MINUTE_MS;
            acct.apply_fill("S9", &x(Side::Long, OrderSide::Buy, 1.0, 1.0, 0.0, ts));
            acct.apply_fill("S9", &x(Side::Long, OrderSide::Sell, 1.0, 1.0, 0.0, ts + 1));
            assert_eq!(market_at(&c, &acct, now, 99.0), expected);
        }
    }

    #[test]
    fn a_sell_off_of_the_whole_universe_pauses_entries() {
        let c = signal_cfg(&|v| {
            v["entry"]["sell_off_pause"] =
                serde_json::json!({ "bars": 1, "drop": 0.05, "within_bars": 3 });
        })
        .unwrap();
        let now = 2 * HOUR_MS;
        let run = |s0: &[f64], s1: &[f64]| {
            let mut acct = Account::new(1000.0);
            feed(&mut acct, &c, now, &[("S0", s0), ("S1", s1)]);
            market_at(&c, &acct, now, 90.0)
        };
        let calm = [94.0, 94.0, 94.0, 94.0, 93.0];
        let fell = [100.0, 94.0, 94.0, 94.0, 93.0];
        // One symbol alone falling 6% does not pause; both together do, until
        // three bars have completed after the drop's own.
        assert_eq!(run(&fell[1..], &calm[1..]), opened(&["S1", "S0"]));
        assert_eq!(
            run(&[100.0, 94.0, 94.0, 93.0], &calm[1..]),
            opened(&["S1", "S0"])
        );
        assert_eq!(
            run(&[100.0, 94.0, 94.0, 93.0], &[100.0, 94.0, 94.0, 93.0]),
            vec![]
        );
        assert_eq!(run(&fell, &fell), opened(&["S1", "S0"]));
        assert_eq!(run(&fell[2..], &fell), vec![], "S0 lacks bars");
    }

    #[test]
    fn a_signal_exit_closes_at_the_market_from_its_minimum_profit() {
        let c = signal_cfg(&|v| {
            v["exit"]["signal"] = serde_json::json!({
                "signals": [{ "signal": { "kind": "return", "bars": 1 }, "min": 0.01 }],
                "min_profit": 0.02
            });
        })
        .unwrap();
        let now = 2 * HOUR_MS;
        let close = |closes: &[f64], price: f64| {
            let mut acct = Account::new(1000.0);
            acct.apply_fill(
                "S0",
                &x(Side::Long, OrderSide::Buy, 1.0, 100.0, 0.0, MINUTE_MS),
            );
            feed(&mut acct, &c, now, &[("S0", closes)]);
            market_at(&c, &acct, now, price)
        };
        let exit = vec![("S0".to_string(), Reason::SignalExit)];
        assert_eq!(close(&[100.0, 102.0], 102.0), exit);
        assert_eq!(close(&[102.5, 103.0], 103.0), vec![], "no signal");
        // The bar closed under the minimum; the price has moved on since.
        assert_eq!(close(&[100.0, 101.9], 103.0), vec![]);
    }

    #[test]
    fn a_stepped_trailing_exit_waits_for_its_minute_and_profit() {
        let c = signal_cfg(&|v| {
            v["exit"]["trailing"] = serde_json::json!({
                "threshold": 0.02, "retracement": 0.01, "min_profit": 0.005,
                "step_minutes": 15, "offset_minutes": 2
            });
        })
        .unwrap();
        let mut acct = Account::new(1000.0);
        acct.apply_fill(
            "S0",
            &x(Side::Long, OrderSide::Buy, 1.0, 100.0, 0.0, MINUTE_MS),
        );
        acct.positions
            .get_mut("S0")
            .unwrap()
            .observe(103.0, 100.0, 102.0);
        let at = |m: Ms, price: f64| market_at(&c, &acct, HOUR_MS + m * MINUTE_MS, price).len();
        assert_eq!([at(16, 101.0), at(17, 101.0), at(18, 101.0)], [0, 1, 0]);
        assert_eq!(at(17, 100.4), 0);
    }

    #[test]
    fn a_trailing_exit_can_need_a_run_in_closes_and_a_recent_high() {
        let cfg = |on_close: bool, recent: serde_json::Value| {
            signal_cfg(&|v| {
                v["exit"]["trailing"] = serde_json::json!({
                    "threshold": 0.02, "retracement": 0.01,
                    "threshold_on_close": on_close, "recent_high": recent
                });
            })
        };
        let none = serde_json::Value::Null;
        // Bars after an entry at 100, as (high, close); the last close is
        // the price the exit is decided at.
        let exits = |c: &StrategyConfig, bars: &[(f64, f64)]| {
            let h = c.intraday_history().unwrap();
            let mut acct = Account::new(1000.0);
            // Before the entry: a high the position never saw.
            for i in -30..=0 {
                acct.observe_bar("S0", HOUR_MS + i * MINUTE_MS, 200.0, 100.0, &h);
            }
            let fill = x(Side::Long, OrderSide::Buy, 1.0, 100.0, 0.0, HOUR_MS);
            acct.apply_fill("S0", &fill);
            let mut end = HOUR_MS;
            for &(high, close) in bars {
                end += MINUTE_MS;
                let p = acct.positions.get_mut("S0").unwrap();
                p.observe(high, close, close);
                acct.observe_bar("S0", end, high, close, &h);
            }
            !market_at(c, &acct, end, bars.last().unwrap().1).is_empty()
        };

        let on_high = cfg(false, none.clone()).unwrap();
        let on_close = cfg(true, none).unwrap();
        let wick = [(103.0, 101.0), (101.0, 101.0)];
        assert!(exits(&on_high, &wick));
        assert!(!exits(&on_close, &wick), "no close reached the threshold");
        let closed = [(103.0, 102.5), (102.0, 101.0)];
        assert!(exits(&on_close, &closed));

        let recent =
            |bars: usize, min: f64| cfg(false, serde_json::json!({"bars": bars, "min": min}));
        let c = recent(3, 0.015).unwrap();
        let quiet = (101.0, 101.0);
        assert!(exits(&c, &[(103.0, 101.0), quiet, quiet]));
        assert!(
            !exits(&c, &[(103.0, 101.0), quiet, quiet, quiet]),
            "the high is too old"
        );
        assert!(
            !exits(&recent(3, 0.04).unwrap(), &wick),
            "only highs since the fill count"
        );

        assert!(recent(0, 0.01).is_err());
        assert!(recent(3, 0.0).is_err());
        let without_bars = signal_cfg(&|v| {
            v["exit"]["trailing"] = serde_json::json!({
                "threshold": 0.02, "retracement": 0.01, "recent_high": {"bars": 3, "min": 0.01}
            });
            v["entry"]["signals"] = serde_json::json!([]);
            v["intraday"] = serde_json::Value::Null;
        });
        assert!(without_bars.is_err());
    }

    #[test]
    fn the_best_close_restarts_at_an_add_and_loads_from_older_state() {
        let mut acct = Account::new(1000.0);
        let buy = |price: f64, ts: Ms| x(Side::Long, OrderSide::Buy, 1.0, price, 0.0, ts);
        acct.apply_fill("S0", &buy(100.0, 0));
        let p = acct.positions.get_mut("S0").unwrap();
        p.observe(103.0, 99.0, 102.0);
        p.observe(102.0, 99.0, 101.0);
        assert_eq!(p.best_close, 102.0);
        let mut old = serde_json::to_value(&*p).unwrap();
        old.as_object_mut().unwrap().remove("best_close");
        let mut old: crate::domain::account::Position = serde_json::from_value(old).unwrap();
        assert_eq!(old.best_close, 0.0);
        old.observe(101.0, 100.0, 100.5);
        assert_eq!(old.best_close, 100.5);
        acct.apply_fill("S0", &buy(98.0, 1));
        assert_eq!(acct.positions["S0"].best_close, 0.0);
    }

    #[test]
    fn an_absolute_grid_rests_every_add_at_its_own_distance() {
        let grid = |v: &mut serde_json::Value| {
            v["ladder"]["repeat"] = serde_json::Value::Null;
            v["ladder"]["max_legs"] = 4.into();
            v["ladder"]["legs"] = serde_json::json!([
                { "distance": 0.02, "from": "first_fill_absolute", "qty_mult": 2.0 },
                { "distance": 0.05, "from": "first_fill_absolute", "qty_mult": 2.0 },
                { "distance": 0.06, "from": "first_fill_absolute", "qty_mult": 2.0 }
            ]);
            v["symbols"] = serde_json::json!({ "S1": { "leg_distances": [0.01, 0.02, 0.03] } });
        };
        let c = signal_cfg(&grid).unwrap();
        let (inst, prices, store) = world(2, &c);
        let mut acct = Account::new(1000.0);
        for s in ["S0", "S1"] {
            acct.apply_fill(s, &x(Side::Long, OrderSide::Buy, 1.0, 100.0, 0.0, 0));
        }
        acct.apply_fill("S1", &x(Side::Long, OrderSide::Buy, 2.0, 99.0, 0.0, 1));
        let plan = plan_for(&c, &inst, &prices, &store, &acct);
        let adds = |s: &str| -> Vec<(OrderKind, f64)> {
            let of = plan.resting.iter().filter(|o| o.symbol == s);
            of.filter(|o| o.reason == Reason::Add)
                .map(|o| (o.kind, o.qty))
                .collect()
        };
        let at = |price: f64| OrderKind::Limit { price };
        let expected = [(98.0, 2.0), (95.0, 4.0), (94.0, 8.0)];
        assert_eq!(adds("S0"), expected.map(|(p, q)| (at(p), q)).to_vec());
        assert_eq!(adds("S1"), vec![(at(98.0), 4.0), (at(97.0), 8.0)]);

        let bad = |patch: &dyn Fn(&mut serde_json::Value)| {
            signal_cfg(&|v| {
                grid(v);
                patch(v);
            })
            .is_err()
        };
        assert!(!bad(&|_| {}));
        assert!(bad(&|v| v["ladder"]["legs"][1]["distance"] = 0.02.into()));
        assert!(bad(&|v| v["ladder"]["legs"][1]["from"] = "last_fill".into()));
        assert!(bad(
            &|v| v["ladder"]["repeat"] = v["ladder"]["legs"][2].clone()
        ));
        // Its last distance would repeat for the third add.
        assert!(bad(&|v| {
            v["symbols"]["S1"]["leg_distances"] = serde_json::json!([0.01, 0.02]);
        }));
    }

    #[test]
    fn signal_rules_need_their_prerequisites() {
        use serde_json::json;
        let bad = |patch: &dyn Fn(&mut serde_json::Value)| signal_cfg(patch).is_err();
        assert!(!bad(&|_| {}));
        assert!(bad(&|v| v["intraday"] = json!(null)));
        assert!(bad(&|v| v["entry"]["every_minute"] = false.into()));
        assert!(bad(&|v| v["entry"]["pullback"] = 0.01.into()));
        assert!(bad(&|v| v["universe"] = json!({})));
        assert!(bad(&|v| v["entry"]["signals"][0]["max"] = json!(null)));
        assert!(bad(&|v| v["entry"]["signals"][0]["min"] = 0.5.into()));
        assert!(bad(
            &|v| v["entry"]["signals"][0]["signal"]["bars"] = 0.into()
        ));
        assert!(bad(&|v| v["entry"]["min_gap_minutes"] = 0.into()));
        assert!(bad(&|v| {
            v["entry"]["sell_off_pause"] = json!({ "bars": 1, "drop": -0.05, "within_bars": 3 });
        }));
        assert!(bad(&|v| v["exit"]["signal"] = json!({ "signals": [] })));
        let trailing = |step: u32, offset: u32| {
            bad(&|v| {
                v["exit"]["trailing"] = json!({
                    "threshold": 0.02, "retracement": 0.01,
                    "step_minutes": step, "offset_minutes": offset
                });
            })
        };
        assert!(!trailing(15, 14));
        assert!(trailing(15, 15));
        assert!(trailing(7, 0));
    }

    #[test]
    fn timed_exits_follow_the_age_since_the_last_fill_and_the_leg_count() {
        let c = intraday_cfg(&|v| {
            v["exit"]["timed_step_minutes"] = 15.into();
            v["exit"]["timed"] = serde_json::json!([
                { "after_minutes": 60, "max_legs": 1, "target": { "ma": { "length": 2, "offset": 0.01 } } },
                { "after_minutes": 30, "max_legs": 1, "target": { "take_profit": 0.005 } },
                { "min_legs": 2, "target": { "take_profit": 0.02 } }
            ]);
        })
        .unwrap();
        let mut acct = with_closes("S0");
        let t0 = MINUTE_MS;
        acct.apply_fill("S0", &x(Side::Long, OrderSide::Buy, 1.0, 100.0, 0.0, t0));
        let exit =
            |acct: &Account, now: Ms| closing_limit(&c, acct, "S0", &acct.positions["S0"], now);
        assert_eq!(exit(&acct, 2 * BAR), Some(101.0));
        // 31 minutes after the fill, but only 29 at the last mark.
        assert_eq!(exit(&acct, 2 * BAR + 2 * MINUTE_MS), Some(101.0));
        assert_eq!(exit(&acct, 3 * BAR), Some(100.0 * 1.005));
        // The average has no bar ending at 01:15, then it does.
        assert_eq!(exit(&acct, 5 * BAR), None);
        acct.observe_close("S0", 5 * BAR, 104.0, BAR, 3);
        assert_eq!(exit(&acct, 5 * BAR), Some(103.0 * 1.01));
        // An add restarts the age and switches to the two-leg target at once.
        acct.apply_fill(
            "S0",
            &x(Side::Long, OrderSide::Buy, 1.0, 90.0, 0.0, 5 * BAR + 1),
        );
        assert_eq!(exit(&acct, 5 * BAR + 2), Some(95.0 * 1.02));
        // State saved without the last fill's time measures from the opening.
        let mut old = with_closes("S0");
        old.apply_fill("S0", &x(Side::Long, OrderSide::Buy, 1.0, 100.0, 0.0, t0));
        old.positions.get_mut("S0").unwrap().last_fill_ms = 0;
        assert_eq!(exit(&old, 3 * BAR), Some(100.0 * 1.005));
        assert!(c.exits_move_at("S0", 3 * BAR));
        assert!(!c.exits_move_at("S0", 3 * BAR + MINUTE_MS));
        assert!(!grid_cfg().exits_move_at("S0", 3 * BAR));
    }

    #[test]
    fn short_levels_mirror() {
        let band = MaLevel {
            length: 1,
            offset: -0.02,
        };
        assert_eq!(band.price(Side::Long, 100.0), 98.0);
        assert_eq!(band.price(Side::Short, 100.0), 102.0);
    }

    #[test]
    fn per_symbol_distances_apply_add_by_add_and_the_last_repeats() {
        let distances = |v: &mut serde_json::Value| {
            v["symbols"] = serde_json::json!({ "S1": { "leg_distances": [0.03, 0.04] } });
        };
        assert!(intraday_cfg(&distances).is_err());
        let c = intraday_cfg(&|v| {
            distances(v);
            v["ladder"]["repeat"]["from"] = "last_fill".into();
        })
        .unwrap();
        let leg = c.ladder.repeat.clone().unwrap();
        let d = |s, n| c.leg_distance(s, n, &leg);
        assert_eq!([d("S1", 0), d("S1", 1), d("S1", 5)], [0.03, 0.04, 0.04]);
        assert_eq!(d("S0", 1), 0.01);
    }

    #[test]
    fn intraday_rules_need_their_prerequisites() {
        use serde_json::json;
        let bad = |patch: &dyn Fn(&mut serde_json::Value)| intraday_cfg(patch).is_err();
        let band = json!({ "length": 2, "offset": -0.02 });
        assert!(!bad(&|v| v["entry"]["band"] = band.clone()));
        assert!(bad(&|v| v["intraday"]["bar_minutes"] = 7.into()));
        assert!(bad(&|v| v["intraday"]["bar_minutes"] = 0.into()));
        assert!(bad(&|v| v["entry"]["cadence_minutes"] = 7.into()));
        assert!(bad(&|v| v["exit"]["timed_step_minutes"] = 0.into()));
        assert!(bad(&|v| {
            v["entry"]["band"] = band.clone();
            v["intraday"] = json!(null);
        }));
        assert!(bad(&|v| {
            v["entry"]["band"] = band.clone();
            v["entry"]["pullback"] = 0.01.into();
        }));
        assert!(bad(&|v| {
            v["entry"]["band"] = band.clone();
            v["entry"]["cadence_minutes"] = 5.into();
        }));
        assert!(bad(&|v| v["entry"]["every_minute"] = false.into()));
        assert!(bad(
            &|v| v["entry"]["band"] = json!({ "length": 0, "offset": 0.0 })
        ));
        assert!(bad(&|v| {
            v["exit"]["timed"] = json!([{ "after_minutes": -1, "target": { "take_profit": 0.01 } }])
        }));
        assert!(bad(&|v| {
            v["exit"]["timed"] = json!([{ "target": { "take_profit": 0 } }])
        }));
        assert!(bad(&|v| {
            v["ladder"]["repeat"]["from"] = "last_fill".into();
            v["symbols"] = json!({ "S1": { "leg_distances": [] } });
        }));
    }

    #[test]
    fn every_minute_and_pullback_need_their_prerequisites() {
        let base = serde_json::to_value(grid_cfg()).unwrap();
        let with = |f: &dyn Fn(&mut serde_json::Value)| {
            let mut v = base.clone();
            f(&mut v);
            StrategyConfig::from_json(&v.to_string())
        };
        assert!(with(&|_| {}).is_ok());
        assert!(with(&|v| v["universe"]["include"] = serde_json::json!(null)).is_err());
        assert!(with(&|v| v["entry"]["every_minute"] = serde_json::json!(false)).is_err());
        assert!(with(&|v| v["symbols"]["S1"]["take_profit"] = serde_json::json!(0.0)).is_err());
        assert!(
            with(&|v| v["symbols"]["S9"] = serde_json::json!({ "take_profit": 0.02 })).is_err()
        );
    }

    #[test]
    fn a_strategy_naming_its_symbols_is_scoped_to_them_and_its_gates() {
        let mut c = grid_cfg();
        assert_eq!(
            c.symbol_scope(),
            Some(vec!["S0".to_string(), "S1".to_string()])
        );
        c.entry
            .market_gates
            .push(crate::domain::strategy::MarketGate::Symbol {
                symbol: "BTCUSDT".into(),
                feature: "ret".into(),
                min: None,
                max: None,
            });
        assert_eq!(c.symbol_scope().unwrap()[0], "BTCUSDT");
        c.entry
            .market_gates
            .push(crate::domain::strategy::MarketGate::Breadth {
                feature: "ret".into(),
                above: 0.0,
                min_share: None,
                max_share: None,
            });
        assert_eq!(c.symbol_scope(), None);
        c.entry.market_gates.clear();
        c.universe.include = None;
        assert_eq!(c.symbol_scope(), None);
    }

    fn spike_cfg(patch: &dyn Fn(&mut serde_json::Value)) -> Result<StrategyConfig, String> {
        let mut v = serde_json::json!({
            "version": 1, "name": "t", "side": "short",
            "features": {},
            "universe": {},
            "score": { "terms": [] },
            "entry": { "top_n": 1, "spike": { "rise": 0.1, "window_seconds": 600, "check_seconds": 3, "delay_seconds": 6 } },
            "ladder": { "initial": { "balance_fraction": 0.12 }, "max_legs": 1 },
            "exit": { "scale_out": { "step": 0.03, "parts": 3, "readd": 0.02 } },
            "risk": { "max_positions": 2 }
        });
        patch(&mut v);
        StrategyConfig::from_json(&v.to_string()).map_err(|e| e.0)
    }

    #[test]
    fn spike_entries_size_from_the_balance_and_fill_free_slots() {
        let c = spike_cfg(&|_| {}).unwrap();
        let (inst, prices, store) = world(4, &c);
        let mut acct = Account::new(100.0);
        acct.apply_fill("S3", &x(Side::Short, OrderSide::Sell, 0.1, 130.0, 0.0, 0));
        // An open loss does not shrink the size: it reads the balance.
        let input = DecisionInput {
            now: HOUR_MS,
            instruments: &inst,
            prices: &prices,
            features: &store,
            account: &acct,
        };
        let due: Vec<String> = ["S3", "S0", "S1"].iter().map(|s| s.to_string()).collect();
        let got = spike_entries(&c, &input, &due);
        assert_eq!(got.len(), 1, "S3 is held and one slot is left");
        assert_eq!(got[0].symbol, "S0");
        assert!((got[0].qty * 100.0 - 12.0).abs() < 1e-9);
        assert_eq!(got[0].order_side, OrderSide::Sell);
        // Scan steps never open a spike strategy.
        assert!(entries(&decide(&c, &input)).is_empty());
    }

    #[test]
    fn a_losing_close_holds_the_symbol_for_its_cooldown() {
        let c = spike_cfg(&|v| {
            v["entry"]["spike"]["loss_cooldown_hours"] = serde_json::json!(24);
        })
        .unwrap();
        let (inst, prices, store) = world(2, &c);
        let mut acct = Account::new(100.0);
        // S0 shorted at 90 and stopped out above; S1 closed at a profit.
        acct.apply_fill("S0", &x(Side::Short, OrderSide::Sell, 0.1, 90.0, 0.0, 0));
        acct.apply_fill("S0", &x(Side::Short, OrderSide::Buy, 0.1, 100.0, 0.0, 0));
        acct.apply_fill("S1", &x(Side::Short, OrderSide::Sell, 0.1, 120.0, 0.0, 0));
        acct.apply_fill("S1", &x(Side::Short, OrderSide::Buy, 0.1, 110.0, 0.0, 0));
        assert_eq!(
            acct.last_loss_exit_ms.keys().collect::<Vec<_>>(),
            vec!["S0"]
        );
        let due: Vec<String> = vec!["S0".into(), "S1".into()];
        let at = |now| {
            let input = DecisionInput {
                now,
                instruments: &inst,
                prices: &prices,
                features: &store,
                account: &acct,
            };
            let got: Vec<String> = spike_entries(&c, &input, &due)
                .into_iter()
                .map(|o| o.symbol)
                .collect();
            got
        };
        assert_eq!(at(23 * HOUR_MS), vec!["S1"]);
        assert_eq!(at(24 * HOUR_MS), vec!["S0", "S1"]);
    }

    #[test]
    fn scale_out_closes_in_thirds_and_re_adds_what_it_closed() {
        let c = spike_cfg(&|_| {}).unwrap();
        let (inst, mut prices, store) = world(1, &c);
        prices.insert("S0".into(), 100.0);
        let mut acct = Account::new(1000.0);
        acct.apply_fill("S0", &x(Side::Short, OrderSide::Sell, 3.0, 100.0, 0.0, 0));
        let resting = |acct: &Account| {
            let input = DecisionInput {
                now: HOUR_MS,
                instruments: &inst,
                prices: &prices,
                features: &store,
                account: acct,
            };
            let mut r: Vec<(Reason, f64, f64)> = decide(&c, &input)
                .resting
                .iter()
                .map(|o| match o.kind {
                    OrderKind::Limit { price } => (o.reason, o.qty, (price * 1e6).round() / 1e6),
                    _ => unreachable!(),
                })
                .collect();
            r.sort_by(|a, b| a.2.total_cmp(&b.2));
            r
        };
        assert_eq!(resting(&acct), vec![(Reason::TakeProfit, 1.0, 97.0)]);
        acct.apply_fill("S0", &x(Side::Short, OrderSide::Buy, 1.0, 97.0, 0.0, 1));
        assert_eq!(
            resting(&acct),
            vec![(Reason::TakeProfit, 1.0, 94.0), (Reason::Add, 1.0, 102.0)]
        );
        acct.apply_fill("S0", &x(Side::Short, OrderSide::Buy, 1.0, 94.0, 0.0, 2));
        assert_eq!(
            resting(&acct),
            vec![(Reason::TakeProfit, 1.0, 91.0), (Reason::Add, 2.0, 102.0)]
        );
        // The re-add restarts the parts from the new average.
        acct.apply_fill("S0", &x(Side::Short, OrderSide::Sell, 2.0, 102.0, 0.0, 3));
        let avg = (100.0 + 2.0 * 102.0) / 3.0;
        let tp = ((avg * 0.97) * 1e6_f64).round() / 1e6;
        assert_eq!(resting(&acct), vec![(Reason::TakeProfit, 1.0, tp)]);
    }

    #[test]
    fn resting_parts_add_up_to_the_position_and_keep_their_size() {
        let c = spike_cfg(&|v| {
            v["exit"]["scale_out"]["rest_all"] = serde_json::json!(true);
        })
        .unwrap();
        let (mut inst, mut prices, store) = world(1, &c);
        inst[0].qty_step = 1.0;
        prices.insert("S0".into(), 100.0);
        let parts = |acct: &Account| -> Vec<(f64, f64)> {
            let input = DecisionInput {
                now: HOUR_MS,
                instruments: &inst,
                prices: &prices,
                features: &store,
                account: acct,
            };
            decide(&c, &input)
                .resting
                .iter()
                .filter(|o| o.reason == Reason::TakeProfit)
                .map(|o| match o.kind {
                    OrderKind::Limit { price } => (o.qty, (price * 1e6).round() / 1e6),
                    _ => unreachable!(),
                })
                .collect()
        };
        for (qty, want) in [
            (2011.0, vec![(670.0, 97.0), (671.0, 94.0), (670.0, 91.0)]),
            (2.0, vec![(1.0, 97.0), (1.0, 94.0)]),
            // Too small to split: whole at the first level.
            (1.0, vec![(1.0, 97.0)]),
        ] {
            let mut acct = Account::new(1e6);
            acct.apply_fill("S0", &x(Side::Short, OrderSide::Sell, qty, 100.0, 0.0, 0));
            assert_eq!(parts(&acct), want);
            let first = want[0].0;
            acct.apply_fill("S0", &x(Side::Short, OrderSide::Buy, first, 97.0, 0.0, 1));
            assert_eq!(parts(&acct), want[1..]);
        }
    }

    #[test]
    fn spike_and_scale_out_need_their_prerequisites() {
        assert!(spike_cfg(&|_| {}).is_ok());
        assert!(spike_cfg(&|v| v["entry"]["spike"]["rise"] = serde_json::json!(0)).is_err());
        assert!(spike_cfg(&|v| v["entry"]["every_minute"] = serde_json::json!(true)).is_err());
        assert!(spike_cfg(&|v| v["entry"]["max_per_day"] = serde_json::json!(3)).is_err());
        assert!(
            spike_cfg(&|v| v["entry"]["reentry_cooldown_hours"] = serde_json::json!(1)).is_err()
        );
        assert!(spike_cfg(&|v| v["exit"]["take_profit"] = serde_json::json!(0.03)).is_err());
        assert!(spike_cfg(&|v| v["exit"]["scale_out"]["parts"] = serde_json::json!(0)).is_err());
        assert!(
            spike_cfg(&|v| v["ladder"] = serde_json::json!({
                "initial": { "quote": 1.0 }, "max_legs": 3,
                "legs": [ { "distance": 0.1, "from": "avg_price", "qty_mult": 1.0 } ]
            }))
            .is_err()
        );
        assert_eq!(spike_cfg(&|_| {}).unwrap().symbol_scope(), Some(Vec::new()));
    }
}
