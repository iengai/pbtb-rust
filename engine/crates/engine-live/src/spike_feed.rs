//! What `entry.spike`'s desk reads from the exchange besides the snapshots:
//! the symbol table, the start's hour and minute bars, the minute bars of
//! symbols near a jump, the hour bars of a late symbol, and the
//! open-interest boundaries a pending jump lacks. Paper and real accounts
//! read the same way.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use engine_core::domain::market::{HOUR_MS, MINUTE_MS, Ms};
use engine_core::domain::spike::{SymbolFacts, Ticker, refusal, static_refusal};
use engine_core::domain::strategy::SpikeEntry;
use engine_live::bybit::{BybitPublic, Interval, REQUEST_GAP};
use engine_live::spike_desk::SpikeDesk;
use engine_live::store::{self, ObjectStore};
use tokio::time::timeout;

/// A completed minute is read this long after it closes.
const SETTLE_MS: Ms = 5_000;
/// Wait after each answer of the start's hour- and minute-bar reads, so they come at
/// least this far apart.
pub const SEED_GAP: Duration = Duration::from_millis(250);
/// The longest one symbol of the start's reads may hold up a step whose
/// limit is shorter.
const SYMBOL_LIMIT: Duration = Duration::from_secs(5);
/// The longest one round of open-interest history reads may hold up the
/// step it runs in; symbols left over are read in the next round.
const OI_ROUND_LIMIT: Duration = Duration::from_secs(3);
/// A read is not started with less of the round left than this.
const OI_READ_MIN: Duration = Duration::from_millis(250);

/// Reloads the symbol table; a missing or unreadable one keeps the last
/// loaded.
pub async fn load_facts(store: &dyn ObjectStore, desk: &mut SpikeDesk) {
    match store::load_symbol_table(store).await {
        Ok(Some(t)) => {
            tracing::info!(symbols = t.symbols.len(), "symbol table");
            desk.facts = t.symbols;
        }
        Ok(None) => {
            tracing::warn!("no symbol table: rules that need a fact fail, except the all-time high")
        }
        Err(e) => tracing::error!("symbol table: {e}; keeping the last one"),
    }
}

/// The symbols a start reads: those the table lets open, and those held.
pub fn start_symbols<'a>(
    spec: &SpikeEntry,
    facts: &BTreeMap<String, SymbolFacts>,
    listed: impl Iterator<Item = &'a String>,
    held: &BTreeSet<String>,
) -> Vec<String> {
    listed
        .filter(|s| held.contains(*s) || static_refusal(spec, facts.get(s.as_str())).is_none())
        .cloned()
        .collect()
}

/// The start's reads, once per process: `max_runup`'s span of hour bars,
/// then, under `minute_lows_above`, the last window of minute bars, which
/// seeds the watch. Each read is followed by `SEED_GAP`: the exchange's
/// limit is per IP, shared with every bot behind the NAT.
#[derive(Default)]
pub struct StartReads {
    /// The symbols of the read under way still to do.
    left: Option<VecDeque<String>>,
}

impl StartReads {
    /// Reads on for about `limit`, at least one symbol, over `symbols` as
    /// they stand when a read begins. A symbol too slow to read counts as
    /// failed. Returns whether any read was still to do on entry: nothing
    /// may open on snapshots or an account older than the reads.
    pub async fn step(
        &mut self,
        market: &BybitPublic,
        desk: &mut SpikeDesk,
        spec: &SpikeEntry,
        symbols: &[String],
        now: impl Fn() -> Ms,
        limit: Duration,
    ) -> bool {
        let began = Instant::now();
        let slow = limit.max(SYMBOL_LIMIT);
        let hours = !desk.runup.is_read();
        let minutes = spec.minute_lows_above.is_some() && !desk.watch.is_seeded();
        if hours {
            if let Some(r) = spec.max_runup {
                let left = self.left.get_or_insert_with(|| symbols.to_vec().into());
                while let Some(s) = left.pop_front() {
                    let one = std::slice::from_ref(&s);
                    let read = add_runup_hours(market, desk, one, now(), r.span(), SEED_GAP);
                    if timeout(slow, read).await.is_err() {
                        tracing::warn!("hour bars {s}: too slow");
                    }
                    if began.elapsed() >= limit {
                        return true;
                    }
                }
                self.left = None;
                tracing::info!(
                    symbols = symbols.len(),
                    days = r.days,
                    "spike watch read the run-up span of hour bars"
                );
            }
            desk.runup.mark_read();
        }
        if minutes {
            let left = self.left.get_or_insert_with(|| symbols.to_vec().into());
            while let Some(s) = left.pop_front() {
                let one = std::slice::from_ref(&s);
                let read = add_minute_lows(market, desk, spec, one, now(), SEED_GAP);
                if timeout(slow, read).await.is_err() {
                    tracing::warn!("minute bars {s}: too slow");
                }
                if began.elapsed() >= limit {
                    return true;
                }
            }
            self.left = None;
            desk.watch.seed();
            tracing::info!(
                symbols = symbols.len(),
                "spike watch read the last window of minute bars"
            );
        }
        hours || minutes
    }
}

/// Under `minute_lows_above`, the minute bars of the symbols that far above
/// their low, read once a minute each and at most as many as one
/// `check_seconds` leaves time for: symbols a jump could open (listed,
/// not held, passing the rules) first, then the highest above their low.
pub async fn read_near_jumps(
    market: &BybitPublic,
    desk: &mut SpikeDesk,
    spec: &SpikeEntry,
    tickers: &BTreeMap<String, Ticker>,
    is_listed: &dyn Fn(&str) -> bool,
    held: &BTreeSet<String>,
    now: Ms,
) {
    let Some(above) = spec.minute_lows_above else {
        return;
    };
    let every = Ms::from(spec.check_seconds) * 1000;
    let span = Ms::from(spec.window_seconds) * 1000;
    let last = (now - SETTLE_MS).div_euclid(MINUTE_MS) * MINUTE_MS - MINUTE_MS;
    let minute = now.div_euclid(MINUTE_MS) * MINUTE_MS;
    let mut want: Vec<(bool, f64, String)> = tickers
        .iter()
        .filter(|(s, k)| {
            is_listed(s)
                && desk.watch.bars_through(s).is_none_or(|b| b < last)
                && desk
                    .watch
                    .low(s, now, span)
                    .is_some_and(|l| k.price >= l * (1.0 + above))
        })
        .map(|(s, k)| {
            let open = !held.contains(s.as_str())
                && refusal(
                    spec,
                    k,
                    desk.watch.high(s).unwrap_or(k.price).max(k.price),
                    spec.max_runup
                        .and_then(|r| desk.runup.low_before(s, minute, r.span())),
                    desk.facts.get(s.as_str()),
                )
                .is_none();
            let ratio = k.price / desk.watch.low(s, now, span).unwrap_or(k.price);
            (open, ratio, s.clone())
        })
        .collect();
    want.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.total_cmp(&a.1)));
    let fit = (every / REQUEST_GAP.as_millis() as Ms)
        .saturating_sub(2)
        .max(1) as usize;
    if want.len() > fit {
        tracing::info!(
            wanted = want.len(),
            read = fit,
            "spike minute bars deferred"
        );
    }
    let want: Vec<String> = want.into_iter().take(fit).map(|(_, _, s)| s).collect();
    add_minute_lows(market, desk, spec, &want, now, Duration::ZERO).await;
}

/// A jump on a symbol without hour bars (it passed the table only after the
/// start, or its read failed) has them read before it comes due, where
/// `max_runup` judges it again; so does each of `deferred` before its
/// release.
pub async fn read_late_runup(
    market: &BybitPublic,
    desk: &mut SpikeDesk,
    spec: &SpikeEntry,
    deferred: &[String],
    now: Ms,
) {
    let Some(r) = spec.max_runup else {
        return;
    };
    let late: BTreeSet<String> = desk
        .pending
        .iter()
        .map(|p| &p.symbol)
        .chain(deferred)
        .filter(|s| !desk.runup.has_hours(s))
        .cloned()
        .collect();
    let late: Vec<String> = late.into_iter().collect();
    add_runup_hours(market, desk, &late, now, r.span(), Duration::ZERO).await;
}

/// Under `squeeze_guard`, the open-interest boundaries a pending jump's
/// rises lacked at its trigger (after a start, or a 5-minute bucket without a
/// snapshot), read once from the exchange's 5-minute history, asked from 5
/// minutes before the first to 5 minutes after the last so that neither
/// bound of the request decides whether a boundary row comes back: only
/// rows stamped exactly at a missing boundary count. A failed or slow read
/// leaves them missing, and the jump never waits for it; a round that runs
/// past `OI_ROUND_LIMIT` leaves the rest for the next round.
pub async fn read_oi_history(market: &BybitPublic, desk: &mut SpikeDesk, spec: &SpikeEntry) {
    if spec.squeeze_guard.is_none() {
        return;
    }
    let began = Instant::now();
    let mut first = true;
    for (s, missing) in desk.ask_oi_history() {
        let Some(left) = OI_ROUND_LIMIT
            .checked_sub(began.elapsed())
            .filter(|l| *l >= OI_READ_MIN)
        else {
            desk.unask_oi_history(&s);
            continue;
        };
        let (Some(&from), Some(&to)) = (missing.first(), missing.last()) else {
            continue;
        };
        let pad = 5 * MINUTE_MS;
        let read = market.open_interest(&s, from - pad, to + pad);
        let had_round = std::mem::replace(&mut first, false);
        match timeout(left.min(SYMBOL_LIMIT), read).await {
            Ok(Ok(rows)) => {
                let rows: Vec<(Ms, f64)> = rows
                    .into_iter()
                    .filter(|r| missing.contains(&r.0))
                    .collect();
                tracing::info!(symbol = %s, asked = missing.len(), got = rows.len(), "open-interest history");
                desk.squeeze.fill_oi(&s, &rows);
            }
            Ok(Err(e)) => tracing::warn!("open-interest history {s}: {e}"),
            // A read after another had only part of the round: it goes
            // back for the next round. The first read had the whole round.
            Err(_) if !had_round => desk.unask_oi_history(&s),
            Err(_) => tracing::warn!("open-interest history {s}: too slow"),
        }
    }
}

/// Gives the watch the completed one-minute bars of its window for
/// `symbols`; a symbol whose fetch fails keeps what the watch already holds.
async fn add_minute_lows(
    market: &BybitPublic,
    desk: &mut SpikeDesk,
    spec: &SpikeEntry,
    symbols: &[String],
    now: Ms,
    gap: Duration,
) {
    let from = (now - Ms::from(spec.window_seconds) * 1000).div_euclid(MINUTE_MS) * MINUTE_MS;
    let runup = spec.max_runup.is_some();
    for s in symbols {
        match market
            .klines(s, Interval::Minute, from, now - SETTLE_MS)
            .await
        {
            Ok(bars) => {
                let lows: Vec<(Ms, f64)> = bars.iter().map(|c| (c.ts, c.low)).collect();
                desk.watch.add_bars(s, &lows);
                if runup {
                    for &(ts, low) in &lows {
                        desk.runup.add(s, ts, low);
                    }
                }
            }
            Err(e) => tracing::warn!("minute bars {s}: {e}"),
        }
        if !gap.is_zero() {
            tokio::time::sleep(gap).await;
        }
    }
}

/// Gives `max_runup` the hour bars of the `span` before `now` for
/// `symbols`, the one still in progress included, each read followed by
/// `gap`; a symbol whose fetch fails keeps only its snapshots.
async fn add_runup_hours(
    market: &BybitPublic,
    desk: &mut SpikeDesk,
    symbols: &[String],
    now: Ms,
    span: Ms,
    gap: Duration,
) {
    let from = (now - span).div_euclid(HOUR_MS) * HOUR_MS;
    for s in symbols {
        match market.klines(s, Interval::Hour, from, now + HOUR_MS).await {
            Ok(bars) => {
                for c in bars {
                    if c.ts + HOUR_MS <= now {
                        desk.runup.add_hour(s, c.ts, c.low);
                    } else {
                        desk.runup.add(s, c.ts, c.low);
                    }
                }
                desk.runup.mark_hours(s);
            }
            Err(e) => tracing::warn!("hour bars {s}: {e}"),
        }
        if !gap.is_zero() {
            tokio::time::sleep(gap).await;
        }
    }
}
