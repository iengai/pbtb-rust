//! `pbtb-engine`: the pbtb1 engine line's container.
//!
//! Container contract (pbtb-rust `runner/docs/CONTRACT.md` §2, shared with
//! the passivbot images): ECS sets `BUCKET`, `USER_ID` and `BOT_ID`; the bot's
//! config is `s3://$BUCKET/$USER_ID/$BOT_ID/$BOT_ID.json` and its keys
//! `.../api-keys.json`. Exit codes: 10 env incomplete, 20 / 21 config / keys
//! download failed, 22 an empty file, 23 a config this build cannot run,
//! 24 a real exchange key under a config without `live.real_money`, 25 the
//! exchange refuses the key, 26 a live bot cannot start (its strategy or its
//! account), 30 the account is wiped out. The platform relaunches none of
//! these exits, so each leaves the bot stopped.
//!
//! Without the three variables it runs locally:
//! `pbtb-engine <config.json> <api-keys.json>`, keeping nothing.

mod live_loop;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use engine_core::domain::market::{Candle, HOUR_MS, Instrument, MINUTE_MS, Ms};
use engine_core::domain::spike::{refusal, static_refusal};
use engine_core::domain::strategy::SpikeEntry;
use engine_core::ports::{Fill, PortError};
use engine_live::bybit::{BASE_URL, BybitPublic, Interval, REQUEST_GAP};
use engine_live::envelope::{self, Mode};
use engine_live::memory;
use engine_live::paper::PaperTrader;
use engine_live::store::{self, MemoryStore, ObjectStore, PaperState, S3Store};
use futures::{StreamExt, stream};

const EXIT_MISSING_ENV: i32 = 10;
const EXIT_CONFIG_DOWNLOAD_FAILED: i32 = 20;
const EXIT_KEYS_DOWNLOAD_FAILED: i32 = 21;
const EXIT_EMPTY_FILE: i32 = 22;
const EXIT_BAD_CONFIG: i32 = 23;
const EXIT_LIVE_KEY: i32 = 24;
const EXIT_KEY_REFUSED: i32 = 25;
const EXIT_CANNOT_START: i32 = 26;
const EXIT_WIPED_OUT: i32 = 30;

/// Concurrent public requests: well under Bybit's per-IP limit, which the
/// NAT's one address shares with every other bot.
const FETCH_CONCURRENCY: usize = 6;
/// A bar is fetched this long after it closes, so the exchange has it.
const SETTLE_MS: Ms = 5_000;
/// Wait after each answer of the start's minute-bar reads, so they come at
/// least this far apart.
const SEED_GAP: Duration = Duration::from_millis(250);
/// How long past an hour the decision waits for that hour's 1m window.
const MATCH_DEADLINE_MS: Ms = 10 * MINUTE_MS;

fn now_ms() -> Ms {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as Ms)
        .unwrap_or_default()
}

fn fail(code: i32, msg: impl std::fmt::Display) -> ! {
    tracing::error!(exit = code, "{msg}");
    std::process::exit(code)
}

struct Inputs {
    config: String,
    keys: String,
    store: Arc<dyn ObjectStore>,
}

async fn inputs() -> Inputs {
    let env: Vec<Option<String>> = ["BUCKET", "USER_ID", "BOT_ID"]
        .iter()
        .map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .collect();
    match env.as_slice() {
        [Some(bucket), Some(user), Some(bot)] => {
            let aws = aws_config::load_from_env().await;
            let s3 = S3Store::new(
                aws_sdk_s3::Client::new(&aws),
                bucket.clone(),
                format!("{user}/{bot}/"),
            );
            let config = match s3.get(&format!("{bot}.json")).await {
                Ok(Some(t)) if !t.trim().is_empty() => t,
                Ok(Some(_)) => fail(EXIT_EMPTY_FILE, "the config file is empty"),
                Ok(None) => fail(EXIT_CONFIG_DOWNLOAD_FAILED, "the config file is missing"),
                Err(e) => fail(EXIT_CONFIG_DOWNLOAD_FAILED, format!("config download: {e}")),
            };
            let keys = match s3.get("api-keys.json").await {
                Ok(Some(t)) if !t.trim().is_empty() => t,
                Ok(Some(_)) => fail(EXIT_EMPTY_FILE, "api-keys.json is empty"),
                Ok(None) => fail(EXIT_KEYS_DOWNLOAD_FAILED, "api-keys.json is missing"),
                Err(e) => fail(EXIT_KEYS_DOWNLOAD_FAILED, format!("keys download: {e}")),
            };
            tracing::info!(%bucket, %user, %bot, "inputs from S3");
            Inputs {
                config,
                keys,
                store: Arc::new(s3),
            }
        }
        [None, None, None] => {
            let args: Vec<String> = std::env::args().skip(1).collect();
            let [config, keys] = args.as_slice() else {
                fail(
                    EXIT_MISSING_ENV,
                    "set BUCKET, USER_ID and BOT_ID, or pass <config.json> <api-keys.json>",
                )
            };
            let read = |p: &str| {
                std::fs::read_to_string(p)
                    .unwrap_or_else(|e| fail(EXIT_MISSING_ENV, format!("{p}: {e}")))
            };
            tracing::warn!("no BUCKET/USER_ID/BOT_ID: local run, the account is not saved");
            Inputs {
                config: read(config),
                keys: read(keys),
                store: Arc::new(MemoryStore::default()),
            }
        }
        _ => fail(
            EXIT_MISSING_ENV,
            "BUCKET, USER_ID and BOT_ID must be set together",
        ),
    }
}

/// Retries a transient failure with backoff; a permanent one returns at once.
async fn retry<T, F, Fut>(what: &str, mut f: F) -> Result<T, PortError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, PortError>>,
{
    let mut delay = Duration::from_secs(1);
    for attempt in 1..=5 {
        match f().await {
            Ok(v) => return Ok(v),
            Err(PortError::Transient(e)) if attempt < 5 => {
                tracing::warn!(attempt, "{what}: {e}; retrying");
                tokio::time::sleep(delay).await;
                delay *= 2;
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("the last attempt returns")
}

/// The instruments the strategy can read or trade, plus any it holds: a
/// strategy that names its symbols never needs the whole market's bars,
/// which keep the hourly step from deciding minutes late.
fn scoped(trader: &PaperTrader, state: &PaperState, list: Vec<Instrument>) -> Vec<Instrument> {
    // Spike entries are not limited to the symbols whose bars are read;
    // only the bars are scoped.
    if trader.cfg.entry.spike.is_some() {
        return list;
    }
    let Some(scope) = trader.cfg.symbol_scope() else {
        return list;
    };
    list.into_iter()
        .filter(|i| scope.contains(&i.symbol) || state.account.positions.contains_key(&i.symbol))
        .collect()
}

/// Who the 1h bars go to.
trait HourSink {
    /// The symbols whose 1h bars it reads.
    fn symbols(&self) -> Vec<String>;
    /// Open time of the last 1h bar fed.
    fn last_bar(&self, symbol: &str) -> Option<Ms>;
    fn feed(&mut self, symbol: &str, bar: &Candle);
}

impl HourSink for PaperTrader {
    /// Every instrument; under `entry.spike` only the scope and the symbols
    /// held, the ones whose exits and stale closes read bars.
    fn symbols(&self) -> Vec<String> {
        let list = self.instruments().iter().map(|i| i.symbol.clone());
        match (&self.cfg.entry.spike, self.cfg.symbol_scope()) {
            (Some(_), Some(scope)) => list
                .filter(|s| scope.contains(s) || self.held.contains(s))
                .collect(),
            _ => list.collect(),
        }
    }
    fn last_bar(&self, symbol: &str) -> Option<Ms> {
        self.last_bar.get(symbol).copied()
    }
    fn feed(&mut self, symbol: &str, bar: &Candle) {
        self.on_hour_bar(symbol, bar);
    }
}

/// Fetches `[from, to)` 1h bars of every instrument and feeds them in time
/// order per symbol. Symbols whose fetch fails are skipped this hour and
/// caught up the next.
async fn feed_hours(market: &BybitPublic, trader: &mut impl HourSink, from: Ms, to: Ms) {
    let symbols = trader.symbols();
    let since: BTreeMap<String, Ms> = symbols
        .iter()
        .map(|s| {
            let next = trader.last_bar(s).map_or(from, |ts| ts + HOUR_MS);
            (s.clone(), next.max(from))
        })
        .collect();
    let mut fetches = stream::iter(symbols)
        .map(|s| {
            let start = since[&s];
            async move {
                let bars = retry(&s, || market.klines(&s, Interval::Hour, start, to)).await;
                (s, bars)
            }
        })
        .buffer_unordered(FETCH_CONCURRENCY);
    let mut failed = 0usize;
    while let Some((s, bars)) = fetches.next().await {
        match bars {
            Ok(bars) => bars.iter().for_each(|b| trader.feed(&s, b)),
            Err(e) => {
                failed += 1;
                tracing::warn!(symbol = %s, "1h bars: {e}");
            }
        }
    }
    if failed > 0 {
        tracing::warn!(failed, "symbols without 1h bars this round");
    }
}

/// One fill per line, the backtest report's `Fill` shape, on stdout and in
/// the day's object in the store.
async fn record(store: &dyn ObjectStore, log: &str, fills: &[Fill]) {
    for f in fills {
        tracing::info!(fill = %serde_json::to_string(f).unwrap_or_default(), "[fill]");
    }
    append_lines(store, log, fills, |f| f.ts).await;
}

/// Appends each row as one JSON line to its UTC day's object of `log`.
async fn append_lines<T: serde::Serialize>(
    store: &dyn ObjectStore,
    log: &str,
    rows: &[T],
    ts: impl Fn(&T) -> Ms,
) {
    let mut by_day: BTreeMap<String, Vec<&T>> = BTreeMap::new();
    for r in rows {
        by_day.entry(store::utc_day(ts(r))).or_default().push(r);
    }
    for r in rows.iter().filter(|_| log == store::SPIKES_LOG) {
        tracing::info!(spike = %serde_json::to_string(r).unwrap_or_default(), "[spike]");
    }
    for (day, day_fills) in by_day {
        let name = store::fills_object(log, &day);
        let mut text = match store.get(&name).await {
            Ok(t) => t.unwrap_or_default(),
            Err(e) => {
                tracing::error!("log {name}: {e}; these rows are only in the task log");
                continue;
            }
        };
        for f in day_fills {
            text.push_str(&serde_json::to_string(f).unwrap_or_default());
            text.push('\n');
        }
        if let Err(e) = store.put(&name, text).await {
            tracing::error!("log {name}: {e}; these rows are only in the task log");
        }
    }
}

/// Pays every held symbol's funding settled after its last paid settlement
/// (or its opening) up to `hour`, at the latest prices. A symbol's cursor
/// moves only to a settlement actually received, so one published late is
/// paid at the next step. A symbol whose history cannot be read is asked
/// again the next hour; after a transient failure (exchange down) the
/// symbols not yet asked wait too, so one outage costs one retry budget.
async fn pay_funding(market: &BybitPublic, trader: &PaperTrader, state: &mut PaperState, hour: Ms) {
    let held: Vec<(String, Ms)> = state
        .account
        .positions
        .iter()
        .map(|(s, p)| (s.clone(), state.funding_from(s, p.opened_ms)))
        .collect();
    let mut due = Vec::new();
    for (s, from) in held {
        if hour <= from {
            continue;
        }
        match retry("funding", || market.funding(&s, from, hour)).await {
            Ok(rates) => due.push((s, rates)),
            Err(e @ PortError::Transient(_)) => {
                tracing::warn!(symbol = %s, "funding: {e}; asking every unpaid symbol again next hour");
                break;
            }
            Err(e) => {
                tracing::warn!(symbol = %s, "funding: {e}; asking again next hour");
            }
        }
    }
    for (s, rates) in &due {
        let Some(&(last, _)) = rates.last() else {
            continue;
        };
        let paid = trader.settle_funding(state, s, rates);
        tracing::info!(symbol = %s, settlements = rates.len(), paid, "funding");
        state.funding_through.insert(s.clone(), last);
    }
    let held = &state.account.positions;
    state.funding_through.retain(|s, _| held.contains_key(s));
}

/// Reloads `entry.spike`'s symbol table; a missing or unreadable one keeps
/// the last loaded.
async fn load_facts(store: &dyn ObjectStore, trader: &mut PaperTrader) {
    if trader.cfg.entry.spike.is_none() {
        return;
    }
    match store::load_symbol_table(store).await {
        Ok(Some(t)) => {
            tracing::info!(symbols = t.symbols.len(), "symbol table");
            trader.desk.facts = t.symbols;
        }
        Ok(None) => {
            tracing::warn!("no symbol table: rules that need a fact fail, except the all-time high")
        }
        Err(e) => tracing::error!("symbol table: {e}; keeping the last one"),
    }
}

/// `entry.spike`: whole-market snapshots every `check_seconds`, on the
/// clock's multiples, until `until`.
async fn watch_spikes(
    market: &BybitPublic,
    store: &dyn ObjectStore,
    trader: &mut PaperTrader,
    state: &mut PaperState,
    until: Ms,
) {
    let Some(every) = trader
        .cfg
        .entry
        .spike
        .as_ref()
        .map(|s| Ms::from(s.check_seconds) * 1000)
    else {
        sleep_until(until).await;
        return;
    };
    let lows_above = trader
        .cfg
        .entry
        .spike
        .as_ref()
        .and_then(|s| s.minute_lows_above);
    loop {
        // The start reads only symbols the table lets open or that are
        // held, at a slower pace: the exchange's limit is per IP, shared
        // with every bot behind the NAT.
        let start_symbols = |trader: &PaperTrader, spec: &SpikeEntry| -> Vec<String> {
            trader
                .listed()
                .filter(|s| {
                    state.account.positions.contains_key(s.as_str())
                        || static_refusal(spec, trader.desk.facts.get(s.as_str())).is_none()
                })
                .cloned()
                .collect()
        };
        if let (Some(spec), false) = (trader.cfg.entry.spike.clone(), trader.desk.runup.is_read()) {
            if let Some(r) = spec.max_runup {
                let symbols = start_symbols(trader, &spec);
                add_runup_hours(market, trader, &symbols, now_ms(), r.span(), SEED_GAP).await;
                tracing::info!(
                    symbols = symbols.len(),
                    days = r.days,
                    "spike watch read the run-up span of hour bars"
                );
            }
            trader.desk.runup.mark_read();
        }
        if let (Some(_), Some(spec), false) = (
            lows_above,
            trader.cfg.entry.spike.clone(),
            trader.desk.watch.is_seeded(),
        ) {
            let symbols = start_symbols(trader, &spec);
            add_minute_lows(market, trader, &symbols, now_ms(), SEED_GAP).await;
            trader.desk.watch.seed();
            tracing::info!(
                symbols = symbols.len(),
                "spike watch read the last window of minute bars"
            );
        }
        let tick = (now_ms().div_euclid(every) + 1) * every;
        if tick >= until {
            sleep_until(until).await;
            return;
        }
        sleep_until(tick).await;
        match market.tickers().await {
            Ok(t) => {
                let now = now_ms();
                if let (Some(above), Some(spec)) = (lows_above, trader.cfg.entry.spike.clone()) {
                    let span = Ms::from(
                        trader
                            .cfg
                            .entry
                            .spike
                            .as_ref()
                            .map_or(0, |s| s.window_seconds),
                    ) * 1000;
                    let last = (now - SETTLE_MS).div_euclid(MINUTE_MS) * MINUTE_MS - MINUTE_MS;
                    // Bars are read only where a lower price between two
                    // snapshots could make the jump, once per minute each.
                    let mut want: Vec<(bool, f64, String)> = t
                        .iter()
                        .filter(|(s, k)| {
                            trader.is_listed(s)
                                && trader.desk.watch.bars_through(s).is_none_or(|b| b < last)
                                && trader
                                    .desk
                                    .watch
                                    .low(s, now, span)
                                    .is_some_and(|l| k.price >= l * (1.0 + above))
                        })
                        .map(|(s, k)| {
                            let open = !state.account.positions.contains_key(s.as_str())
                                && refusal(
                                    &spec,
                                    k,
                                    trader.desk.watch.high(s).unwrap_or(k.price).max(k.price),
                                    spec.max_runup.and_then(|r| {
                                        trader.desk.runup.low_before(
                                            s,
                                            now.div_euclid(MINUTE_MS) * MINUTE_MS,
                                            r.span(),
                                        )
                                    }),
                                    trader.desk.facts.get(s.as_str()),
                                )
                                .is_none();
                            let ratio =
                                k.price / trader.desk.watch.low(s, now, span).unwrap_or(k.price);
                            (open, ratio, s.clone())
                        })
                        .collect();
                    // The reads must end inside one check: symbols a jump could
                    // open (not held, passing the rules) go first, then the
                    // highest above their low; the rest wait for the next snapshot.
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
                    add_minute_lows(market, trader, &want, now, Duration::ZERO).await;
                }
                trader.held = state.account.positions.keys().cloned().collect();
                let fills = trader.on_tickers(state, &t, now);
                if !fills.is_empty() {
                    record(store, store::FILLS_LOG, &fills).await;
                    save(store, state).await;
                }
                let events = std::mem::take(&mut trader.desk.log);
                append_lines(store, store::SPIKES_LOG, &events, |e| e.ts).await;
                // A trigger on a symbol without hour bars (it passed the
                // table only after the start) has them read before it comes
                // due, where `max_runup` judges it again.
                if let Some(r) = trader.cfg.entry.spike.as_ref().and_then(|s| s.max_runup) {
                    let late: Vec<String> = trader
                        .desk
                        .pending
                        .iter()
                        .map(|p| p.symbol.clone())
                        .filter(|s| !trader.desk.runup.has_hours(s))
                        .collect();
                    add_runup_hours(market, trader, &late, now, r.span(), Duration::ZERO).await;
                }
            }
            Err(e) => tracing::warn!("tickers: {e}"),
        }
    }
}

/// Gives the spike watch the completed one-minute bars of its window for
/// `symbols`; a symbol whose fetch fails keeps what the watch already holds.
async fn add_minute_lows(
    market: &BybitPublic,
    trader: &mut PaperTrader,
    symbols: &[String],
    now: Ms,
    gap: Duration,
) {
    let Some(spec) = trader.cfg.entry.spike.as_ref() else {
        return;
    };
    let from = (now - Ms::from(spec.window_seconds) * 1000).div_euclid(MINUTE_MS) * MINUTE_MS;
    let runup = spec.max_runup.is_some();
    for s in symbols {
        match market
            .klines(s, Interval::Minute, from, now - SETTLE_MS)
            .await
        {
            Ok(bars) => {
                let lows: Vec<(Ms, f64)> = bars.iter().map(|c| (c.ts, c.low)).collect();
                trader.desk.watch.add_bars(s, &lows);
                if runup {
                    for &(ts, low) in &lows {
                        trader.desk.runup.add(s, ts, low);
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
    trader: &mut PaperTrader,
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
                        trader.desk.runup.add_hour(s, c.ts, c.low);
                    } else {
                        trader.desk.runup.add(s, c.ts, c.low);
                    }
                }
                trader.desk.runup.mark_hours(s);
            }
            Err(e) => tracing::warn!("hour bars {s}: {e}"),
        }
        if !gap.is_zero() {
            tokio::time::sleep(gap).await;
        }
    }
}

async fn save(store: &dyn ObjectStore, state: &PaperState) {
    if let Err(e) = store::save_state(store, state).await {
        tracing::error!("saving the paper account: {e}");
    }
}

async fn sleep_until(t: Ms) {
    let wait = t - now_ms();
    if wait > 0 {
        tokio::time::sleep(Duration::from_millis(wait as u64)).await;
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        engine = format!("{}{}", envelope::ENGINE_NAME, envelope::ENGINE_MAJOR),
        build = std::env::var("PBTB_ENGINE_BUILD")
            .as_deref()
            .unwrap_or("unknown"),
        "pbtb-engine starting"
    );

    let inputs = inputs().await;
    let cfg = envelope::parse_config(&inputs.config).unwrap_or_else(|e| fail(EXIT_BAD_CONFIG, e));
    let balance = match envelope::parse_mode(&inputs.keys, &cfg.user) {
        Ok(Mode::Paper { balance }) => balance,
        Ok(Mode::Live { key, secret }) => match cfg.real_money {
            Some(terms) => live_loop::run(cfg, terms, key, secret, inputs.store).await,
            None => fail(
                EXIT_LIVE_KEY,
                "a real exchange key, but the config has no live.real_money",
            ),
        },
        Err(e) => fail(EXIT_KEYS_DOWNLOAD_FAILED, e),
    };
    let store = inputs.store.as_ref();
    let mut state = match store::load_state(store).await {
        Ok(Some(mut s)) => {
            if s.funding_since_ms == 0 {
                s.funding_since_ms = now_ms();
            }
            tracing::info!(
                balance = s.account.balance,
                positions = s.account.positions.len(),
                "resuming the paper account"
            );
            s
        }
        Ok(None) => {
            tracing::info!(balance, "new paper account");
            PaperState::new(balance, now_ms())
        }
        Err(e) => fail(
            EXIT_BAD_CONFIG,
            format!("the saved paper account is unreadable: {e}"),
        ),
    };

    let market = BybitPublic::new(BASE_URL).unwrap_or_else(|e| fail(EXIT_BAD_CONFIG, e));
    let warmup = i64::from(cfg.paper.warmup_hours) * HOUR_MS;
    let mut trader = PaperTrader::new(cfg.strategy, cfg.paper);
    trader.held = state.account.positions.keys().cloned().collect();
    load_facts(store, &mut trader).await;

    // Warm up on every 1h bar closed by the current hour.
    let mut hour = now_ms().div_euclid(HOUR_MS) * HOUR_MS;
    let instruments = retry("instruments", || market.instruments())
        .await
        .unwrap_or_else(|e| fail(EXIT_BAD_CONFIG, e));
    trader.set_instruments(scoped(&trader, &state, instruments));
    feed_hours(&market, &mut trader, hour - warmup, hour).await;
    let (rss_mib, peak_rss_mib) = memory::resident_mib().unzip();
    tracing::info!(
        symbols = trader.instruments().len(),
        mem_mb = memory::container_mb(),
        rss_mib,
        peak_rss_mib,
        "warmed up"
    );
    // A restart inside an hour already decided waits for the next one.
    if state.decided_through_ms >= hour - HOUR_MS {
        hour += HOUR_MS;
    }

    let mut matched_to = state.matched_through_ms.div_euclid(MINUTE_MS) * MINUTE_MS + MINUTE_MS;
    loop {
        // Match resting orders on every 1m bar closed since the last pass,
        // never past the next undecided hour: the orders resting through
        // that hour's last minute meet it before the hour's plan replaces
        // them. After downtime this catches up on the old resting set.
        let to = ((now_ms() - SETTLE_MS).div_euclid(MINUTE_MS) * MINUTE_MS).min(hour);
        if to > matched_to {
            if let Some((from, symbols)) = trader.missing_closes(&state, matched_to) {
                tracing::info!(symbols = symbols.len(), "loading intraday closes");
                // Without them the rules that read intraday bars have no
                // value and a sell-off pause holds entries back; the next pass
                // asks again.
                if let Some(bars) = minute_window(&market, symbols, from, matched_to, true).await {
                    trader.fill_closes(&mut state, matched_to, &bars);
                }
            }
            match minute_window(
                &market,
                trader.watched(&state),
                matched_to,
                to,
                now_ms() > hour + MATCH_DEADLINE_MS,
            )
            .await
            {
                Some(bars) => {
                    let fills = trader.on_minute_bars(&mut state, &bars);
                    matched_to = to;
                    state.matched_through_ms = to - MINUTE_MS;
                    record(store, store::FILLS_LOG, &fills).await;
                    save(store, &state).await;
                }
                None => tracing::warn!(from = matched_to, to, "1m window incomplete; retrying"),
            }
        }

        // Decide at each whole hour once its bars have settled and its last
        // minute has been matched.
        if now_ms() >= hour + SETTLE_MS && matched_to >= hour {
            if let Ok(list) = retry("instruments", || market.instruments()).await {
                let list = scoped(&trader, &state, list);
                trader.set_instruments(list);
            }
            load_facts(store, &mut trader).await;
            trader.held = state.account.positions.keys().cloned().collect();
            feed_hours(&market, &mut trader, hour - warmup, hour).await;
            let tickers = retry("tickers", || market.prices())
                .await
                .unwrap_or_default();
            pay_funding(&market, &trader, &mut state, hour).await;
            // A plan made after its hour (a start or restart mid-hour, a held
            // window) rests from the next whole minute: the bars before it
            // were never in front of its orders, and only their own minute
            // decisions run.
            let now = now_ms();
            let placed = (now.div_euclid(MINUTE_MS) + 1) * MINUTE_MS;
            let fills = trader.on_hour(&mut state, hour, &tickers, placed, now);
            record(store, store::FILLS_LOG, &fills).await;
            save(store, &state).await;
            let equity = state.account.equity(|s| trader.prices.get(s).copied());
            let (rss_mib, peak_rss_mib) = memory::resident_mib().unzip();
            tracing::info!(
                hour,
                equity,
                mem_mb = memory::container_mb(),
                rss_mib,
                peak_rss_mib,
                balance = state.account.balance,
                funding_paid = state.funding_paid,
                positions = state.account.positions.len(),
                resting = state.resting.len(),
                "[heartbeat]"
            );
            if equity <= trader.maintenance_margin(&state) {
                fail(
                    EXIT_WIPED_OUT,
                    "the paper account fell to its maintenance margin (liquidated)",
                );
            }
            hour += HOUR_MS;
            continue;
        }

        let next_minute = (now_ms().div_euclid(MINUTE_MS) + 1) * MINUTE_MS + SETTLE_MS;
        let until = next_minute.min(hour + SETTLE_MS);
        watch_spikes(&market, store, &mut trader, &mut state, until).await;
    }
}

/// The `[from, to)` 1m bars of every watched symbol, or `None`
/// while a symbol's fetch keeps failing: a minute matched with one symbol
/// missing would re-plan past it, and its orders would never meet that bar.
/// A symbol the exchange refuses outright has no bars; so does every symbol
/// still failing once `give_up` is set, so the hour's decision is not held
/// forever.
async fn minute_window(
    market: &BybitPublic,
    watched: BTreeSet<String>,
    from: Ms,
    to: Ms,
    give_up: bool,
) -> Option<BTreeMap<String, Vec<Candle>>> {
    let mut out = BTreeMap::new();
    for s in watched {
        match retry(&s, || market.klines(&s, Interval::Minute, from, to)).await {
            Ok(bars) => {
                out.insert(s, bars);
            }
            Err(PortError::Permanent(e)) => tracing::warn!(symbol = %s, "1m bars: {e}"),
            Err(e) if give_up => tracing::error!(symbol = %s, "1m bars: {e}; matched without them"),
            Err(_) => return None,
        }
    }
    Some(out)
}
