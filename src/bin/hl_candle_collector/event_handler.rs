use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use aws_lambda_events::event::eventbridge::EventBridgeEvent;
use lambda_runtime::{Error, LambdaEvent, tracing};

use pbtb_rust::domain::configtemplate::ConfigTemplateRepository;
use pbtb_rust::domain::exchange::Exchange;

use crate::AppState;
use crate::days::{approved_coins, reachable_days, ymd};
use crate::hyperliquid;
use crate::turnover::{self, TurnoverError, midnight_days, midnight_row};

/// Ends a turnover attempt that S3 leaves hanging, so the candles still get
/// most of the function's 600 s. An attempt takes seconds.
const TURNOVER_TIMEOUT: Duration = Duration::from_secs(60);

fn wall_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) async fn function_handler(
    event: LambdaEvent<EventBridgeEvent>,
    state: Arc<AppState>,
) -> Result<(), Error> {
    let payload = event.payload;

    // Only the daily schedule triggers a run; the deploy pipeline's smoke test
    // returns here, before any S3 or Hyperliquid call.
    if payload.detail_type != "Scheduled Event" {
        tracing::info!(
            "Ignore event: source={:?}, detail-type={:?}",
            payload.source,
            payload.detail_type
        );
        return Ok(());
    }

    run_jobs(&state, wall_ms()).await
}

/// The turnover table for the UTC day of `now_ms`, then the candles. Neither
/// job's failure stops the other, and the error names every job that failed.
async fn run_jobs(state: &AppState, now_ms: i64) -> Result<(), Error> {
    let mut turnover = write_turnover(state, now_ms).await;
    let candles = collect_candles(state).await;
    // The recorder flushes the newest row about five minutes before the
    // schedule fires, and a late flush lands while the candles are collected.
    if let Err(e) = &turnover
        && e.newest_row_missing()
    {
        tracing::warn!("turnover table is tried once more: {e}");
        turnover = write_turnover(state, now_ms).await;
    }

    match (turnover, candles) {
        (Ok(()), candles) => candles,
        (Err(t), Ok(())) => Err(Error::from(format!("turnover table failed: {t}"))),
        (Err(t), Err(c)) => Err(Error::from(format!("turnover table failed: {t}; {c}"))),
    }
}

/// One bounded attempt at the turnover table.
async fn write_turnover(state: &AppState, now_ms: i64) -> Result<(), TurnoverError> {
    tokio::time::timeout(TURNOVER_TIMEOUT, turnover_table(state, now_ms))
        .await
        .unwrap_or_else(|_| {
            Err(TurnoverError::Fault(anyhow!(
                "no end after {} s",
                TURNOVER_TIMEOUT.as_secs()
            )))
        })
}

/// Read the window's midnight rows and store the table made from them. A day
/// whose object is absent or unreadable is left out of the medians; a failed
/// S3 call ends the attempt, since the day may well be there.
async fn turnover_table(state: &AppState, now_ms: i64) -> Result<(), TurnoverError> {
    let days = midnight_days(now_ms);
    let newest = *days.end();
    let mut rows = BTreeMap::new();
    for day in days {
        let Some(object) = state.turnover.first_tickers(day).await? else {
            tracing::warn!("no tickers object on {}", ymd(day));
            continue;
        };
        match midnight_row(&object, day) {
            Ok(row) => {
                rows.insert(day, row);
            }
            Err(e) => tracing::warn!("no midnight row on {}: {e:#}", ymd(day)),
        }
    }

    let table = turnover::table(&rows, now_ms, wall_ms())?;
    state.turnover.put_table(&table).await?;
    tracing::info!(
        asof = %table.asof,
        rows = rows.len(),
        symbols = table.symbols.len(),
        with_t14 = table.symbols.values().filter(|s| s.t14.is_some()).count(),
        "turnover table written"
    );
    if !rows.contains_key(&newest) {
        return Err(TurnoverError::NewestRowMissing { day: ymd(newest) });
    }
    Ok(())
}

/// Store every candle day still in reach that is not stored yet.
async fn collect_candles(state: &AppState) -> Result<(), Error> {
    // Wall clock rather than the schedule's fire time: an EventBridge retry
    // lands later, and the reach is measured from when the requests go out.
    let now_ms = wall_ms();
    let days = reachable_days(now_ms);

    let coins = hyperliquid_coins(state)
        .await
        .map_err(|e| Error::from(format!("Failed to read the templates: {e:#}")))?;

    let (mut stored, mut failed) = (0u32, Vec::new());
    for coin in &coins {
        match collect_coin(state, coin, days.clone()).await {
            Ok(n) => stored += n,
            Err(e) => {
                tracing::warn!(coin = %coin, "failed to collect candles: {e:#}");
                failed.push(coin.as_str());
            }
        }
    }

    tracing::info!(
        coins = coins.len(),
        stored,
        failed = failed.len(),
        "candle run done for {}..={}",
        ymd(*days.start()),
        ymd(*days.end())
    );
    if !failed.is_empty() {
        // The days stay in reach for a few more runs, and the next one fetches
        // whatever this one could not.
        return Err(Error::from(format!(
            "candle collection failed for {}",
            failed.join(", ")
        )));
    }
    Ok(())
}

/// Every coin a Hyperliquid template in `predefined/` approves.
async fn hyperliquid_coins(state: &AppState) -> Result<BTreeSet<String>> {
    let mut coins = BTreeSet::new();
    for name in state.templates.list().await? {
        let template = state.templates.get(&name).await?;
        match template.exchange() {
            Ok(Exchange::Hyperliquid) => coins.extend(approved_coins(&template.config_data)),
            Ok(_) => {}
            Err(e) => tracing::warn!(template = %name, "skipping template: {e}"),
        }
    }
    Ok(coins)
}

/// Store every reachable day of `coin` not stored yet; the number stored.
async fn collect_coin(
    state: &AppState,
    coin: &str,
    days: std::ops::RangeInclusive<i64>,
) -> Result<u32> {
    let first = *days.start();
    let mut stored = 0;
    for day in days {
        if state.store.has_day(coin, day).await? {
            continue;
        }
        // Reported once: the next run finds this day stored.
        if day == first
            && !state.store.has_day(coin, day - 1).await?
            && state.store.has_any(coin).await?
        {
            tracing::error!(
                tags.coin = %coin,
                "no 1m candles of {coin} before {}: that day is past Hyperliquid's reach, so the gap is permanent",
                ymd(day)
            );
        }
        let rows =
            hyperliquid::day_candles(&state.http, &state.configs.hyperliquid, coin, day).await;
        tokio::time::sleep(Duration::from_millis(
            state.configs.candles.request_interval_ms,
        ))
        .await;
        let rows = rows?;
        // A coin Hyperliquid does not list (delisted, or misspelt in a
        // template) answers a whole past day with no rows. The empty day is
        // stored all the same, so it reads as held and the gap alert above
        // does not fire again on every later run.
        if rows.is_empty() {
            tracing::warn!(coin = %coin, "no candles for {}", ymd(day));
        } else if rows.len() < 1_440 {
            tracing::info!(coin = %coin, rows = rows.len(), "minutes without trades on {}", ymd(day));
        }
        state.store.put_day(coin, day, &rows).await?;
        stored += 1;
    }
    Ok(stored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
    use serde_json::{Value, json};
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::config::HlCandleCollectorConfig;
    use crate::days::DAY_MS;
    use crate::store::{CandleStore, TurnoverStore, tickers_prefix};
    use pbtb_rust::infra::S3TemplateRepository;

    /// 2026-12-30.
    const TODAY: i64 = 20_817;
    const NOW: i64 = TODAY * DAY_MS + 15 * 60_000;
    const TABLE_PATH: &str = "/market/derived/bybit/turnover_14d.json";

    fn state(server: &MockServer) -> AppState {
        let configs: HlCandleCollectorConfig = serde_json::from_value(json!({
            "s3": {"endpoint_url": server.uri(), "region": "us-east-1", "bucket_name": "configs"},
            "candles": {"bucket_name": "market"},
        }))
        .unwrap();
        let client = aws_sdk_s3::Client::from_conf(
            aws_sdk_s3::Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .region(Region::new("us-east-1"))
                .credentials_provider(Credentials::new("id", "secret", None, None, "test"))
                .endpoint_url(server.uri())
                .force_path_style(true)
                .build(),
        );
        AppState {
            templates: S3TemplateRepository::new(client.clone(), "configs".into()),
            store: CandleStore::new(client.clone(), &configs.candles),
            turnover: TurnoverStore::new(client, "market", &configs.turnover),
            http: reqwest::Client::new(),
            configs,
        }
    }

    fn listing(key: Option<&str>) -> ResponseTemplate {
        let contents = key.map_or(String::new(), |k| {
            format!("<Contents><Key>{k}</Key></Contents>")
        });
        ResponseTemplate::new(200).set_body_raw(
            format!("<ListBucketResult>{contents}</ListBucketResult>"),
            "application/xml",
        )
    }

    /// Serve a midnight row for `day`, its listing empty the first
    /// `empty_listings` times.
    async fn serve_day(server: &MockServer, day: i64, empty_listings: u64) {
        let prefix = tickers_prefix("live/bybit/tickers", day);
        let list = || {
            Mock::given(method("GET"))
                .and(path("/market/"))
                .and(query_param("prefix", prefix.as_str()))
        };
        if empty_listings > 0 {
            list()
                .respond_with(listing(None))
                .up_to_n_times(empty_listings)
                .mount(server)
                .await;
        }
        let t = day * DAY_MS + 3_000;
        let key = format!("{prefix}000003_{t}.jsonl.gz");
        list().respond_with(listing(Some(&key))).mount(server).await;

        let line = json!({"t": t, "d": {"list": [{"symbol": "AUSDT", "turnover24h": "5"}]}});
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        writeln!(enc, "{line}").unwrap();
        Mock::given(method("GET"))
            // The SDK percent-encodes `=` in an object path.
            .and(path(format!("/market/{}", key.replace('=', "%3D"))))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(enc.finish().unwrap()))
            .mount(server)
            .await;
    }

    /// The templates listing: empty, so the candle job has no coin to collect,
    /// or refused, so it fails.
    async fn serve_templates(server: &MockServer, allowed: bool) {
        let response = if allowed {
            listing(None)
        } else {
            ResponseTemplate::new(403)
        };
        Mock::given(method("GET"))
            .and(path("/configs/"))
            .respond_with(response)
            .mount(server)
            .await;
    }

    async fn accept_table(server: &MockServer) {
        Mock::given(method("PUT"))
            .and(path(TABLE_PATH))
            .respond_with(ResponseTemplate::new(200))
            .mount(server)
            .await;
    }

    async fn requests(server: &MockServer, verb: &str, at: &str) -> Vec<wiremock::Request> {
        let mut all = server.received_requests().await.unwrap();
        all.retain(|r| r.method.as_str() == verb && r.url.path() == at);
        all
    }

    /// The `asof` of every table written, oldest first.
    async fn written(server: &MockServer) -> Vec<String> {
        requests(server, "PUT", TABLE_PATH)
            .await
            .iter()
            .map(|r| {
                let body = String::from_utf8_lossy(&r.body);
                // The SDK may frame the body in checksum chunks.
                let json = &body[body.find('{').unwrap()..=body.rfind('}').unwrap()];
                let table: Value = serde_json::from_str(json).unwrap();
                table["asof"].as_str().unwrap().to_string()
            })
            .collect()
    }

    #[tokio::test]
    async fn a_late_newest_row_is_found_after_the_candles() {
        let server = MockServer::start().await;
        for day in midnight_days(NOW) {
            serve_day(&server, day, u64::from(day == TODAY)).await;
        }
        serve_templates(&server, true).await;
        accept_table(&server).await;

        run_jobs(&state(&server), NOW).await.unwrap();
        assert_eq!(written(&server).await, ["2026-12-28", "2026-12-29"]);
    }

    #[tokio::test]
    async fn a_missing_newest_row_fails_the_run_with_the_table_written() {
        let server = MockServer::start().await;
        for day in midnight_days(NOW) {
            serve_day(&server, day, if day == TODAY { 9 } else { 0 }).await;
        }
        serve_templates(&server, true).await;
        accept_table(&server).await;

        let err = run_jobs(&state(&server), NOW).await.unwrap_err();
        assert!(err.to_string().contains("2026-12-30"), "{err}");
        assert_eq!(written(&server).await, ["2026-12-28", "2026-12-28"]);
    }

    #[tokio::test]
    async fn each_job_runs_when_the_other_fails() {
        // Turnover fails (its listings are refused), candles have nothing to do.
        let server = MockServer::start().await;
        serve_templates(&server, true).await;
        Mock::given(path("/market/"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let err = run_jobs(&state(&server), NOW)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.starts_with("turnover table failed"), "{err}");
        assert!(!err.contains("templates"), "{err}");
        assert_eq!(requests(&server, "GET", "/configs/").await.len(), 1);
        assert!(written(&server).await.is_empty());

        // Candles fail, the table is written and the error is theirs alone.
        let server = MockServer::start().await;
        for day in midnight_days(NOW) {
            serve_day(&server, day, 0).await;
        }
        serve_templates(&server, false).await;
        accept_table(&server).await;
        let err = run_jobs(&state(&server), NOW)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.starts_with("Failed to read the templates"), "{err}");
        assert_eq!(written(&server).await, ["2026-12-29"]);

        // Both fail and both are named.
        let server = MockServer::start().await;
        serve_templates(&server, false).await;
        let err = run_jobs(&state(&server), NOW)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("turnover table failed"), "{err}");
        assert!(err.contains("Failed to read the templates"), "{err}");
    }
}
