//! What `entry.spike`'s desk reads besides the snapshots: the symbol and
//! turnover tables from S3; and from the exchange the start's hour and minute
//! bars, the minute bars of symbols near a jump, the hour bars of a late
//! symbol, and the open-interest boundaries a pending jump lacks. Paper and
//! real accounts read the same way.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use engine_core::domain::market::{HOUR_MS, MINUTE_MS, Ms};
use engine_core::domain::spike::{SymbolFacts, Ticker, refusal, static_refusal};
use engine_core::domain::strategy::SpikeEntry;
use engine_live::bybit::{BybitPublic, Interval, REQUEST_GAP};
use engine_live::spike_desk::SpikeDesk;
use engine_live::store::{self, ObjectStore};
use tokio::time::{error::Elapsed, timeout};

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

/// The longest the turnover table may take to read; past it the read failed.
const TURNOVER_LIMIT: Duration = Duration::from_secs(5);
/// How long the turnover table is still waited for once the symbol table's
/// read has returned.
const TURNOVER_GRACE: Duration = Duration::from_secs(1);

/// The bot's own objects, and the shared market-data bucket when
/// `MARKET_BUCKET` names one.
#[derive(Clone, Copy)]
pub struct Stores<'a> {
    pub bot: &'a dyn ObjectStore,
    pub market: Option<&'a dyn ObjectStore>,
}

/// Reloads the symbol table and the turnover table, both read at once. The
/// turnover read is given up `TURNOVER_LIMIT` after it began or
/// `TURNOVER_GRACE` after the symbol table's read returned, whichever comes
/// first, so it holds the load up by at most that grace. A table that is
/// missing, unreadable or given up keeps the last loaded.
pub async fn load_facts(stores: Stores<'_>, desk: &mut SpikeDesk, spec: &SpikeEntry, now: Ms) {
    let too_slow = |_: Elapsed| Err(anyhow::anyhow!("too slow"));
    let turnover = async {
        let read = store::load_turnover(stores.market?);
        Some(timeout(TURNOVER_LIMIT, read).await.unwrap_or_else(too_slow))
    };
    let facts = store::load_symbol_table(stores.bot);
    tokio::pin!(facts, turnover);
    let (facts, turnover) = tokio::select! {
        f = &mut facts => {
            let late = timeout(TURNOVER_GRACE, turnover).await;
            (f, late.unwrap_or_else(|e| Some(too_slow(e))))
        }
        t = &mut turnover => (facts.await, t),
    };
    match facts {
        Ok(Some(t)) => {
            tracing::info!(symbols = t.symbols.len(), "symbol table");
            desk.facts = t.symbols;
        }
        Ok(None) => {
            tracing::warn!("no symbol table: rules that need a fact fail, except the all-time high")
        }
        Err(e) => tracing::error!("symbol table: {e}; keeping the last one"),
    }
    match turnover {
        None => {}
        Some(Ok(Some(t))) => {
            tracing::info!(symbols = t.symbols.len(), asof = %t.asof, "turnover table");
            desk.turnover = Some(t);
        }
        Some(Ok(None)) => tracing::warn!(
            "turnover table: {} is missing; keeping the last one",
            store::TURNOVER_OBJECT
        ),
        Some(Err(e)) => tracing::error!("turnover table: {e:#}; keeping the last one"),
    }
    match &desk.turnover {
        Some(t) if t.is_stale(now) => tracing::warn!(
            asof = %t.asof,
            age_hours = (now - t.asof_ms) / HOUR_MS,
            "the turnover table is stale; trading on it"
        ),
        None if spec.min_turnover_14d.is_some() => tracing::error!(
            "entry.spike.min_turnover_14d is set and no turnover table is loaded: every new entry is refused as `turnover`"
        ),
        _ => {}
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
                    desk.t14(s),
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

/// Under `squeeze_guard` or `max_oi_rise_240m`, the open-interest boundaries
/// a pending jump's rises lacked at its trigger (after a start, or a 5-minute bucket without a
/// snapshot), read once from the exchange's 5-minute history, asked from 5
/// minutes before the first to 5 minutes after the last so that neither
/// bound of the request decides whether a boundary row comes back: only
/// rows stamped exactly at a missing boundary count. A failed or slow read
/// leaves them missing, and the jump never waits for it; a round that runs
/// past `OI_ROUND_LIMIT` leaves the rest for the next round.
pub async fn read_oi_history(market: &BybitPublic, desk: &mut SpikeDesk, spec: &SpikeEntry) {
    if !spec.judges_oi_rises() {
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

#[cfg(test)]
mod tests {
    use engine_live::store::{MemoryStore, TURNOVER_OBJECT};

    use super::*;

    fn spec(floor: Option<f64>) -> SpikeEntry {
        let mut s: SpikeEntry = serde_json::from_value(serde_json::json!({
            "rise": 0.1, "window_seconds": 600, "check_seconds": 3
        }))
        .unwrap();
        s.min_turnover_14d = floor;
        s
    }

    #[tokio::test]
    async fn a_failed_turnover_reload_keeps_the_last_table_and_the_symbol_table_loads() {
        let (bot, market) = (MemoryStore::default(), MemoryStore::default());
        bot.put(
            store::SYMBOL_TABLE_OBJECT,
            r#"{"symbols":{"A":{"circ_ratio":0.5}}}"#.into(),
        )
        .await
        .unwrap();
        let s = spec(Some(50.0));
        let mut desk = SpikeDesk::default();
        let unset = Stores {
            bot: &bot,
            market: None,
        };
        let set = Stores {
            bot: &bot,
            market: Some(&market),
        };
        for stores in [unset, set] {
            load_facts(stores, &mut desk, &s, 0).await;
            assert_eq!(desk.turnover, None);
            assert_eq!(desk.facts.len(), 1);
        }
        let table = r#"{"asof":"d1","asof_ms":5,"symbols":{"A":{"t14":60.0},"B":{"t14":40.0}}}"#;
        market.put(TURNOVER_OBJECT, table.into()).await.unwrap();
        load_facts(set, &mut desk, &s, 0).await;
        assert_eq!(desk.t14("A"), Some(60.0));
        market.put(TURNOVER_OBJECT, "{".into()).await.unwrap();
        load_facts(set, &mut desk, &s, 0).await;
        assert_eq!(desk.turnover.as_ref().unwrap().asof, "d1");
    }

    /// Answers every read with one body after a wait.
    struct Slow(Duration, String);

    #[async_trait::async_trait]
    impl ObjectStore for Slow {
        async fn get(&self, _: &str) -> anyhow::Result<Option<String>> {
            tokio::time::sleep(self.0).await;
            Ok(Some(self.1.clone()))
        }
        async fn put(&self, _: &str, _: String) -> anyhow::Result<()> {
            unreachable!("the tables are only read")
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_turnover_read_is_given_up_a_grace_past_the_symbol_table_or_at_its_limit() {
        // Milliseconds each read takes, and the load's: (symbol table,
        // turnover table, load, whether the turnover table is taken).
        for (bot, market, took, taken) in [
            (100, 3_600_000, 1_100, false),
            (100, 900, 900, true),
            (3_000, 100, 3_000, true),
            (3_000, 3_600_000, 4_000, false),
            (4_500, 3_600_000, 5_000, false),
            (7_000, 3_600_000, 7_000, false),
            (7_000, 4_900, 7_000, true),
        ] {
            let ms = Duration::from_millis;
            let bot = Slow(ms(bot), r#"{"symbols":{"A":{"crypto":true}}}"#.into());
            let table = r#"{"asof":"d2","asof_ms":5,"symbols":{}}"#;
            let market = Slow(ms(market), table.into());
            let stores = Stores {
                bot: &bot,
                market: Some(&market),
            };
            let mut desk = SpikeDesk {
                turnover: Some(serde_json::from_str(&table.replace("d2", "d1")).unwrap()),
                ..SpikeDesk::default()
            };
            let began = tokio::time::Instant::now();
            load_facts(stores, &mut desk, &spec(None), 0).await;
            let elapsed = began.elapsed();
            assert!(
                elapsed >= ms(took) && elapsed <= ms(took + 5),
                "{elapsed:?}, not {took} ms"
            );
            assert_eq!(desk.facts.len(), 1);
            let asof = if taken { "d2" } else { "d1" };
            assert_eq!(desk.turnover.unwrap().asof, asof);
        }
    }

    #[test]
    fn a_turnover_floor_does_not_change_the_symbols_a_start_reads() {
        let table = |ratio| SymbolFacts {
            circ_ratio: Some(ratio),
            ..SymbolFacts::default()
        };
        let facts = BTreeMap::from([
            ("A".to_string(), table(0.9)),
            ("B".to_string(), table(0.9)),
            ("C".to_string(), table(0.1)),
            ("D".to_string(), table(0.1)),
        ]);
        let listed = ["A", "B", "C", "D"].map(String::from);
        let held = BTreeSet::from(["C".to_string()]);
        for floor in [None, Some(50.0)] {
            let mut s = spec(floor);
            s.min_circulating_ratio = Some(0.7);
            assert_eq!(
                start_symbols(&s, &facts, listed.iter(), &held),
                ["A", "B", "C"]
            );
        }
    }
}
