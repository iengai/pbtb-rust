//! The trade list, the holdings and the return curve of every real Bybit
//! account, refreshed every few minutes for the console, and the public curves
//! of those on the showcase. A curve is rebuilt after new fills or funding
//! settlements and once a day has closed.
//!
//! The API function cannot read it from Bybit itself: the keys are bound to
//! the NAT's address, which only this in-VPC function leaves through. Each run
//! reads what is new since the last one. An account's first runs walk the
//! history Bybit still serves a month at a time; a run that has used its time
//! stops between months and the next carries on.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result};
use lambda_runtime::tracing;

use pbtb_rust::domain::Bot;
use pbtb_rust::domain::exchange::Exchange;
use pbtb_rust::domain::showcase::is_published;
use pbtb_rust::infra::livefillstore::{LiveFillIndex, LiveFillRow, S3LiveFillStore};

use crate::archive::Month;
use crate::event_handler::{Operators, publish, refresh_curve};
use crate::{AppState, bybit, open_pnl, s3_writer, showcase, wall_ms};

/// The `detail.job` of the rule's event.
pub const JOB: &str = "live-fills";

const DAY_MS: i64 = 86_400_000;

/// How far behind the last read the next one starts, for entries Bybit lists
/// late.
const OVERLAP_MS: i64 = 3_600_000;

/// How long a run may start new reads for. With the busiest month's read on
/// top it still ends before the rule fires again, so two runs do not write the
/// same account at once.
const BUDGET_MS: i64 = 120_000;

/// How long one account's holdings may take: an exchange that stops answering
/// must not cost the others theirs, nor any account its trades.
const HOLDINGS_TIMEOUT: Duration = Duration::from_secs(14);

/// The part of it the waiting orders may take.
const ORDERS_TIMEOUT: Duration = Duration::from_secs(4);

/// How long one account's curve may take, so that a run started just inside its
/// budget still ends before the rule fires again. A first curve, over the whole
/// history, may need longer and is left to the daily run.
const CURVE_TIMEOUT: Duration = Duration::from_secs(90);

/// How long the public curves may take, for the same reason. They read the
/// project's own store alone.
const SHOWCASE_TIMEOUT: Duration = Duration::from_secs(45);

/// Whether an event is this job's.
pub fn is_fills_event(detail: &serde_json::Value) -> bool {
    detail.get("job").and_then(|j| j.as_str()) == Some(JOB)
}

/// Where an account's next read starts.
fn resume_from(index: &LiveFillIndex, horizon_ms: i64) -> i64 {
    (index.through_ms - OVERLAP_MS).max(horizon_ms)
}

fn by_month(rows: Vec<LiveFillRow>) -> BTreeMap<String, Vec<LiveFillRow>> {
    let mut months: BTreeMap<String, Vec<LiveFillRow>> = BTreeMap::new();
    for row in rows {
        months
            .entry(Month::from_ms(row.ts_ms).label())
            .or_default()
            .push(row);
    }
    months
}

pub(crate) fn store(state: &AppState) -> S3LiveFillStore {
    S3LiveFillStore::new(
        state.s3.clone(),
        state.configs.chart.bucket_name.clone(),
        state.configs.chart.key_prefix.clone(),
    )
}

/// Bring every real Bybit account's trade list and holdings up to date,
/// and the showcase with them.
pub async fn run(state: &AppState) -> Result<()> {
    let started_ms = wall_ms();
    let store = store(state);
    let bots = state.bots.find_all().await.context("list bots")?;
    let (mut added, mut failed) = (0, 0u32);

    let mut accounts = Vec::new();
    for bot in bots
        .iter()
        .filter(|b| b.exchange == Exchange::Bybit && !b.is_paper())
    {
        match store.index(&bot.user_id, &bot.id).await {
            Ok(index) => accounts.push((bot, index.unwrap_or_default())),
            Err(e) => {
                failed += 1;
                tracing::warn!(bot_id = %bot.id, "reading the recorded trades failed: {e:#}");
            }
        }
    }
    // Accounts already up to date first: a new one's long history must not
    // hold back the rest.
    accounts.sort_by_key(|(_, index)| std::cmp::Reverse(index.through_ms));

    // Before the trades: a long first history must not leave them stale.
    for (bot, _) in &accounts {
        if wall_ms() >= started_ms + BUDGET_MS {
            break;
        }
        let read = tokio::time::timeout(HOLDINGS_TIMEOUT, record_account(state, &store, bot));
        if let Err(e) = read.await.context("timed out").flatten() {
            failed += 1;
            tracing::warn!(bot_id = %bot.id, "reading the account's holdings failed: {e:#}");
        }
    }

    let (mut traded, mut idle) = (Vec::new(), Vec::new());
    for (bot, index) in &mut accounts {
        match refresh(state, &store, bot, index, started_ms + BUDGET_MS).await {
            Ok(0) => idle.push(*bot),
            Ok(n) => {
                added += n;
                traded.push(*bot);
            }
            Err(e) => {
                failed += 1;
                tracing::warn!(bot_id = %bot.id, "refreshing the trades failed: {e:#}");
            }
        }
    }

    // Accounts with new rows, fills or funding settlements, then the others a
    // day has closed on since their curve was built. A deposit alone, a
    // re-funding included, waits for the next of either or the daily run, as
    // does an account the time left out.
    let mut curves = 0;
    let due = traded.into_iter().map(|bot| (bot, true));
    for (bot, traded) in due.chain(idle.into_iter().map(|bot| (bot, false))) {
        if wall_ms() >= started_ms + BUDGET_MS {
            break;
        }
        if !traded {
            match day_closed(state, bot).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    failed += 1;
                    tracing::warn!(bot_id = %bot.id, "reading the curve's state failed: {e:#}");
                    continue;
                }
            }
        }
        let recorded = tokio::time::timeout(CURVE_TIMEOUT, record_curve(state, bot));
        match recorded.await.context("timed out").flatten() {
            Ok(recorded) => curves += usize::from(recorded),
            Err(e) => {
                failed += 1;
                tracing::warn!(bot_id = %bot.id, "refreshing the return curve failed: {e:#}");
            }
        }
    }

    let shown = tokio::time::timeout(SHOWCASE_TIMEOUT, refresh_showcase(state, &store, &bots));
    let shown = match shown.await.context("timed out").flatten() {
        Ok(shown) => shown,
        Err(e) => {
            failed += 1;
            tracing::warn!("refreshing the showcase failed: {e:#}");
            0
        }
    };
    tracing::info!(
        accounts = accounts.len(),
        added,
        curves,
        shown,
        failed,
        "live trades refreshed"
    );
    Ok(())
}

/// Read the account's balance, open positions and waiting orders. A failed
/// read leaves the last ones, which carry their own time; one of the orders
/// alone costs only them.
async fn record_account(state: &AppState, store: &S3LiveFillStore, bot: &Bot) -> Result<()> {
    let Some(creds) = state
        .api_keys
        .get(&bot.user_id, &bot.id)
        .await
        .context("read api keys")?
    else {
        return Ok(());
    };
    let (http, cfg) = (&state.http, &state.configs.bybit);
    let mut account = bybit::fetch_account(http, cfg, &creds.key, &creds.secret).await?;
    let orders = tokio::time::timeout(
        ORDERS_TIMEOUT,
        bybit::fetch_orders(http, cfg, &creds.key, &creds.secret),
    );
    account.orders = match orders.await.context("timed out").flatten() {
        Ok(orders) => Some(orders),
        Err(e) => {
            tracing::warn!(bot_id = %bot.id, "reading the waiting orders failed: {e:#}");
            None
        }
    };
    store
        .put_account(&bot.user_id, &bot.id, &account)
        .await
        .context("record the account")
}

/// Publish the shown real Bybit accounts as they are now. The daily run covers
/// the rest: hidden bots, and exchanges this job does not read.
async fn refresh_showcase(state: &AppState, store: &S3LiveFillStore, bots: &[Bot]) -> Result<u32> {
    let mut operators = Operators::default();
    let (mut built, mut failed) = (Vec::new(), 0u32);
    for bot in bots
        .iter()
        .filter(|b| b.exchange == Exchange::Bybit && b.on_showcase())
    {
        if !is_published(bot, operators.is_operator(state, &bot.user_id).await?) {
            continue;
        }
        // One bot's fault leaves its last curve on the page.
        match showcase::collect(state, store, bot, wall_ms()).await {
            Ok(series) => built.extend(series),
            Err(e) => {
                failed += 1;
                tracing::warn!(bot_id = %bot.id, "building the public curve failed: {e:#}");
            }
        }
    }
    let (written, _) = publish(state, &built, &mut operators).await?;
    anyhow::ensure!(failed == 0, "{failed} public curves could not be built");
    Ok(written as u32)
}

/// Whether a day has closed that the stored curve has no open PnL looked up for.
async fn day_closed(state: &AppState, bot: &Bot) -> Result<bool> {
    let chart = &state.configs.chart;
    let stored = s3_writer::read_state(&state.s3, chart, &bot.user_id, &bot.id).await?;
    Ok(stored.is_some_and(|s| open_pnl::pending(&s.days, wall_ms())))
}

/// `false` for a bot without stored keys, whose account cannot be read.
async fn record_curve(state: &AppState, bot: &Bot) -> Result<bool> {
    let Some(creds) = state
        .api_keys
        .get(&bot.user_id, &bot.id)
        .await
        .context("read api keys")?
    else {
        return Ok(false);
    };
    match refresh_curve(state, bot, &creds, wall_ms()).await? {
        Some(e) => Err(e),
        None => Ok(true),
    }
}

async fn refresh(
    state: &AppState,
    store: &S3LiveFillStore,
    bot: &Bot,
    index: &mut LiveFillIndex,
    stop_ms: i64,
) -> Result<usize> {
    let cfg = &state.configs.bybit;
    let now_ms = wall_ms();
    let mut from_ms = resume_from(index, now_ms - cfg.backfill_days * DAY_MS);
    if now_ms >= stop_ms {
        return Ok(0);
    }
    let Some(creds) = state
        .api_keys
        .get(&bot.user_id, &bot.id)
        .await
        .context("read api keys")?
    else {
        return Ok(0);
    };
    let query = format!(
        "accountType=UNIFIED&category=linear&currency={}&limit=50",
        cfg.settle_coin
    );
    let mut added = 0;
    while from_ms < now_ms && wall_ms() < stop_ms {
        let to_ms = Month::from_ms(from_ms).next().start_ms().min(now_ms);
        let raw = bybit::fetch_raw_rows(
            &state.http,
            cfg,
            &creds.key,
            &creds.secret,
            "/v5/account/transaction-log",
            &query,
            from_ms,
            to_ms,
        )
        .await
        .context("fetch transaction log")?;
        let mut rows = Vec::new();
        // Newest first within a window, so the reverse has the rows of one
        // millisecond in the order they happened.
        for r in raw.iter().rev() {
            // One entry of an unknown shape costs that entry, not the list.
            match bybit::live_fill(r.get()) {
                Ok(row) => rows.extend(row),
                Err(e) => tracing::warn!(bot_id = %bot.id, "a trade was left out: {e:#}"),
            }
        }
        added += store
            .record(&bot.user_id, &bot.id, index, by_month(rows), to_ms)
            .await
            .context("record trades")?;
        from_ms = to_ms;
    }
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_fills_job_is_recognised() {
        assert!(is_fills_event(&json!({"job": "live-fills"})));
        assert!(!is_fills_event(&json!({"job": "raw-archive"})));
        assert!(!is_fills_event(&json!({})));
    }

    #[test]
    fn a_new_account_starts_at_the_horizon_and_a_known_one_a_little_back() {
        let horizon = 10 * DAY_MS;
        let index = |through_ms| LiveFillIndex {
            through_ms,
            ..Default::default()
        };
        assert_eq!(resume_from(&index(0), horizon), horizon);
        assert_eq!(
            resume_from(&index(20 * DAY_MS), horizon),
            20 * DAY_MS - OVERLAP_MS
        );
    }
}
