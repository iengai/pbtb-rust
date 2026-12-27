//! The daily market check: Bitcoin's close against its 200-day average, kept
//! for the console's alerts.
//!
//! It rides on the five-minute job rather than the daily one, so a check that
//! failed is made up within minutes; once a day's is stored the later runs
//! only read it back.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use lambda_runtime::tracing;
use serde::Deserialize;

use pbtb_rust::domain::markettrend::{DAY_SECS, DailyClose, MarketTrend, MarketTrendRepository};
use pbtb_rust::infra::S3MarketTrendStore;

use crate::{AppState, wall_ms};

/// How long a check may take: the trades this job is for wait behind it.
const TIMEOUT: Duration = Duration::from_secs(15);

const DAY_MS: i64 = DAY_SECS * 1000;

/// Check the last finished day unless it is stored already. A failure is only
/// logged here: the console shows a check that stays overdue.
pub async fn refresh(state: &AppState) {
    match tokio::time::timeout(TIMEOUT, check(state)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!("the market check failed: {e:#}"),
        Err(_) => tracing::warn!("the market check timed out"),
    }
}

async fn check(state: &AppState) -> Result<()> {
    let chart = &state.configs.chart;
    let store = S3MarketTrendStore::new(
        state.s3.clone(),
        chart.bucket_name.clone(),
        &chart.key_prefix,
    );
    let today = wall_ms() / DAY_MS;
    // An unreadable object is written anew.
    let stored = store.latest().await.unwrap_or_else(|e| {
        tracing::warn!("the stored market check could not be read: {e:#}");
        None
    });
    if stored.is_some_and(|t| t.last_day == today - 1) {
        return Ok(());
    }
    let closes = fetch_closes(state, today).await?;
    let trend = MarketTrend::of(&closes)?;
    if trend.last_day != today - 1 {
        bail!("the last finished day is not served yet");
    }
    store.put(&trend).await?;
    tracing::info!(
        last_day = trend.last_day,
        close = trend.close,
        average = trend.average,
        spells = ?trend.spells,
        "market check stored"
    );
    Ok(())
}

#[derive(Deserialize)]
struct Klines {
    #[serde(rename = "retCode")]
    ret_code: i64,
    result: KlineList,
}

#[derive(Deserialize)]
struct KlineList {
    /// `[start ms, open, high, low, close, volume, turnover]`, newest first.
    #[serde(default)]
    list: Vec<Vec<String>>,
}

async fn fetch_closes(state: &AppState, today: i64) -> Result<Vec<DailyClose>> {
    let url = format!(
        "{}/v5/market/kline?category=linear&symbol=BTCUSDT&interval=D&limit=1000",
        state.configs.bybit.base_url.trim_end_matches('/')
    );
    let body = state
        .http
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .context("fetch daily candles")?
        .text()
        .await
        .context("read daily candles")?;
    parse_closes(&body, today)
}

/// The closes of the days before `today`, oldest first; today's candle is
/// still moving.
fn parse_closes(body: &str, today: i64) -> Result<Vec<DailyClose>> {
    let klines: Klines = serde_json::from_str(body).context("parse daily candles")?;
    if klines.ret_code != 0 {
        bail!("bybit retCode {}", klines.ret_code);
    }
    let mut closes = Vec::with_capacity(klines.result.list.len());
    for row in klines.result.list.iter().rev() {
        let (Some(start), Some(close)) = (row.first(), row.get(4)) else {
            bail!("a daily candle is too short");
        };
        let day = start.parse::<i64>().context("a candle's start")? / DAY_MS;
        if day < today {
            closes.push(DailyClose {
                day,
                close: close.parse().context("a candle's close")?,
            });
        }
    }
    Ok(closes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closes_come_oldest_first_without_the_running_day() {
        let row = |day: i64, close: &str| {
            format!(r#"["{}","1","3","0.5","{close}","9","9"]"#, day * DAY_MS)
        };
        let body = format!(
            r#"{{"retCode":0,"retMsg":"OK","result":{{"list":[{},{},{}]}}}}"#,
            row(12, "7"),
            row(11, "46400.5"),
            row(10, "2")
        );
        let closes = parse_closes(&body, 12).unwrap();
        let read: Vec<_> = closes.iter().map(|c| (c.day, c.close)).collect();
        assert_eq!(read, [(10, 2.0), (11, 46400.5)]);
    }

    #[test]
    fn a_refusal_is_an_error() {
        assert!(parse_closes(r#"{"retCode":10006,"result":{}}"#, 1).is_err());
    }
}
