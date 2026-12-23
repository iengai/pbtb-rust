//! The loop of a bot on a real Bybit account: read the exchange, walk the
//! minutes that closed, decide, place. Any failed step is left for the next
//! pass, which starts from what the exchange says.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use engine_core::domain::market::{Candle, HOUR_MS, MINUTE_MS, Ms};
use engine_live::bybit::{BASE_URL, BybitPublic, Interval};
use engine_live::envelope::{BotConfig, RealMoney};
use engine_live::live::{LiveTrader, StartError};
use engine_live::memory;
use engine_live::store::{self, ObjectStore};
use pb_exchange_bybit::bybit::{BybitClient, BybitConfig};
use pb_exchange_bybit::{ExchangeClient, ExchangeError};

use crate::{
    EXIT_BAD_CONFIG, EXIT_CANNOT_START, EXIT_KEY_REFUSED, EXIT_WIPED_OUT, HourSink, fail,
    feed_hours, now_ms, record,
};

/// The pause between two passes: how long a filled add waits for its new
/// take-profit.
const PASS: Duration = Duration::from_secs(3);
/// The pause after a market order, whose fill decides what rests.
const AFTER_MARKET: Duration = Duration::from_millis(500);
/// A minute is read this long after it closes, so the exchange has it.
const SETTLE_MS: Ms = 2_000;
/// The longest one symbol's candles may take.
const READ_LIMIT: Duration = Duration::from_secs(5);
/// The most history walked for a held position's best price after downtime.
const CATCH_UP_MS: Ms = 48 * HOUR_MS;
/// Refusals of the key in a row before giving up.
const KEY_REFUSALS: u32 = 5;

impl HourSink for LiveTrader {
    fn symbols(&self) -> Vec<String> {
        self.watched().into_iter().collect()
    }
    fn last_bar(&self, symbol: &str) -> Option<Ms> {
        self.last_bar.get(symbol).copied()
    }
    fn feed(&mut self, symbol: &str, bar: &Candle) {
        self.on_hour_bar(symbol, bar);
    }
}

async fn save(store: &dyn ObjectStore, trader: &LiveTrader) {
    if let Err(e) = store::save_live_state(store, &trader.state).await {
        tracing::error!("saving the live state: {e}");
    }
}

pub async fn run(
    cfg: BotConfig,
    terms: RealMoney,
    key: String,
    secret: String,
    store: Arc<dyn ObjectStore>,
) -> ! {
    let store = store.as_ref();
    let market = BybitPublic::new(BASE_URL).unwrap_or_else(|e| fail(EXIT_BAD_CONFIG, e));
    let client: Arc<dyn ExchangeClient> = match BybitClient::new(BybitConfig::mainnet(key, secret))
    {
        Ok(c) => Arc::new(c),
        Err(e) => fail(EXIT_CANNOT_START, e),
    };
    let mut trader = start(&cfg, terms, &client, store).await;
    tracing::warn!(
        balance = trader.state.account.balance,
        starting_balance = trader.state.starting_balance,
        positions = trader.state.account.positions.len(),
        leverage = terms.leverage,
        "trading a REAL account"
    );
    save(store, &trader).await;

    let warmup = i64::from(cfg.paper.warmup_hours) * HOUR_MS;
    let mut fed_to = 0;
    let mut refusals = 0;
    loop {
        let pause = match pass(&market, &mut trader, store, warmup, &mut fed_to).await {
            Ok(pause) => {
                refusals = 0;
                pause
            }
            Err(ExchangeError::Auth(e)) => {
                refusals += 1;
                tracing::error!(refusals, "the exchange refuses the key: {e}");
                if refusals >= KEY_REFUSALS {
                    fail(
                        EXIT_KEY_REFUSED,
                        "the exchange keeps refusing the key; positions and orders stay as they are",
                    );
                }
                PASS
            }
            Err(e) => {
                tracing::warn!("pass: {e}; trying again");
                // A refused timestamp is a clock that drifted.
                if let Err(e) = client.sync_time().await {
                    tracing::warn!("exchange time: {e}");
                }
                PASS
            }
        };
        if trader.wiped_out() {
            save(store, &trader).await;
            fail(EXIT_WIPED_OUT, "the account is wiped out");
        }
        tokio::time::sleep(pause).await;
    }
}

async fn start(
    cfg: &BotConfig,
    terms: RealMoney,
    client: &Arc<dyn ExchangeClient>,
    store: &dyn ObjectStore,
) -> LiveTrader {
    let saved = match store::load_live_state(store).await {
        Ok(s) => s,
        Err(e) => fail(
            EXIT_CANNOT_START,
            format!("the saved live state is unreadable: {e}"),
        ),
    };
    let holding = saved
        .as_ref()
        .is_some_and(|s| !s.account.positions.is_empty());
    let mut delay = Duration::from_secs(1);
    for attempt in 1.. {
        let started = LiveTrader::start(
            cfg.strategy.clone(),
            client.clone(),
            saved.clone(),
            terms.leverage,
            now_ms(),
        )
        .await;
        match started {
            Ok(t) => return t,
            Err(StartError::Exchange(ExchangeError::Auth(e))) => fail(EXIT_KEY_REFUSED, e),
            // Giving up would leave a held position to itself.
            Err(StartError::Exchange(e)) if attempt < 8 || holding => {
                tracing::warn!(attempt, "starting: {e}; retrying");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(60));
            }
            Err(e) => fail(EXIT_CANNOT_START, e),
        }
    }
    unreachable!("the last attempt exits")
}

/// One pass; returns how long to wait for the next.
async fn pass(
    market: &BybitPublic,
    trader: &mut LiveTrader,
    store: &dyn ObjectStore,
    warmup: Ms,
    fed_to: &mut Ms,
) -> Result<Duration, ExchangeError> {
    let fills = trader.sync(now_ms()).await?;
    if !fills.is_empty() {
        // The account first: a fill logged but not saved would be logged again.
        save(store, trader).await;
        record(store, store::LIVE_FILLS_LOG, &fills).await;
    }

    let closed = (now_ms() - SETTLE_MS).div_euclid(MINUTE_MS) * MINUTE_MS;
    // Before the minutes, whose closes are the newer prices.
    let hour = closed.div_euclid(HOUR_MS) * HOUR_MS;
    if hour > *fed_to {
        feed_hours(market, trader, hour - warmup, hour).await;
        *fed_to = hour;
        heartbeat(trader);
    }
    let minute = closed > trader.state.observed_to_ms;
    if minute {
        let from = trader.state.observed_to_ms.max(closed - CATCH_UP_MS);
        // Without the candles the orders still follow the fills.
        if let Some(bars) = window(market, trader.watched(), from, closed).await {
            trader.observe(&bars, closed);
            if let Some((from, symbols)) = trader.missing_closes()
                && let Some(bars) = window(market, symbols, from, closed).await
            {
                trader.fill_closes(&bars);
            }
        }
    }
    if !trader.settled() {
        tracing::info!("the exchange has yet to explain a position or an order; waiting");
    }
    let sent = trader.act(now_ms()).await?;
    if minute {
        save(store, trader).await;
    }
    Ok(if sent { AFTER_MARKET } else { PASS })
}

/// The `[from, to)` 1m bars of `symbols`, or `None` if one cannot be read
/// now. It does not retry: the next pass does, and orders must not wait.
async fn window(
    market: &BybitPublic,
    symbols: BTreeSet<String>,
    from: Ms,
    to: Ms,
) -> Option<BTreeMap<String, Vec<Candle>>> {
    let mut out = BTreeMap::new();
    for s in symbols {
        let bars = tokio::time::timeout(READ_LIMIT, market.klines(&s, Interval::Minute, from, to));
        match bars.await {
            Ok(Ok(b)) => {
                out.insert(s, b);
            }
            Ok(Err(e)) => {
                tracing::warn!(symbol = %s, "1m bars: {e}");
                return None;
            }
            Err(_) => {
                tracing::warn!(symbol = %s, "1m bars: too slow");
                return None;
            }
        }
    }
    Some(out)
}

fn heartbeat(trader: &LiveTrader) {
    let account = &trader.state.account;
    let (rss_mib, peak_rss_mib) = memory::resident_mib().unzip();
    tracing::info!(
        real_money = true,
        equity = account.equity(|s| trader.prices.get(s).copied()),
        balance = account.balance,
        starting_balance = trader.state.starting_balance,
        positions = account.positions.len(),
        mem_mb = memory::container_mb(),
        rss_mib,
        peak_rss_mib,
        "[heartbeat]"
    );
}
