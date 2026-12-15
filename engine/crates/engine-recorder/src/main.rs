//! `pbtb-rec`: records live-only market data until stopped.
//!
//! In the container ECS sets `BUCKET` (and optionally `PREFIX`, default
//! `live/`); objects go to `s3://$BUCKET/$PREFIX<dataset>/dt=<day>/...`.
//! By hand: `pbtb-rec <dir>` writes the same keys under `<dir>`.
//!
//! The task never stops on its own while data flows. It exits 1 when a
//! required dataset goes silent or uploads keep failing (`health`), so the
//! ECS service replaces it; SIGTERM flushes what is buffered, then exits 0.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine_recorder::health::{self, UPLOAD_GRACE_MS};
use engine_recorder::sink::{self, Batch, MINUTE_MS, Ms, Sinks};
use engine_recorder::store::{DirPut, Put, S3Put};
use engine_recorder::{bybit, dataset, hl};
use futures::future::{FutureExt, select_all};
use tokio::sync::watch;

type Shared = Arc<Mutex<Sinks>>;

const FLUSH_EVERY: Ms = 10 * MINUTE_MS;
const POSITIONS_EVERY: Ms = 5 * MINUTE_MS;
const DAILY: Ms = 24 * 60 * MINUTE_MS;
const RETRY: Ms = 5 * MINUTE_MS;
/// Liquidation topics per WebSocket connection; Bybit caps one connection's
/// subscription arguments by length.
const TOPICS_PER_CONNECTION: usize = 300;
/// Leaderboard rows kept per ranking, and accounts whose positions are
/// polled.
const LEADERBOARD_KEEP: usize = 1_000;
const TRACKED: usize = 200;
const TRACK_MIN_VALUE: f64 = 10_000.0;
/// Between two position requests: 200 accounts in under three minutes, far
/// below Hyperliquid's per-IP weight limit.
const POSITION_GAP: Duration = Duration::from_millis(700);
/// Buffered objects that failed to upload are dropped beyond this size.
const PENDING_CAP_BYTES: usize = 16 << 20;

fn now_ms() -> Ms {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as Ms)
        .unwrap_or_default()
}

async fn sleep_until_ms(t: Ms) {
    let wait = (t - now_ms()).max(0) as u64;
    tokio::time::sleep(Duration::from_millis(wait)).await;
}

fn record(shared: &Shared, name: &'static str, line: &str) {
    let now = now_ms();
    shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(name, now, &sink::row(now, line));
}

fn record_gap(shared: &Shared, name: &str, last_data: Option<Ms>, error: &str) {
    let gap = serde_json::json!({ "dataset": name, "last_data": last_data, "error": error });
    record(shared, dataset::GAPS, &gap.to_string());
}

/// Runs `f` at `offset` past every multiple of `period`.
async fn every<F, Fut>(period: Ms, offset: Ms, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    loop {
        sleep_until_ms(health::next_tick(now_ms(), period, offset)).await;
        f().await;
    }
}

async fn instruments_loop(
    http: reqwest::Client,
    shared: Shared,
    perps: watch::Sender<Vec<String>>,
) {
    loop {
        let wait = match bybit::instruments(&http).await {
            Ok(list) => {
                for page in &list.pages {
                    record(&shared, dataset::BYBIT_INSTRUMENTS, page);
                }
                tracing::info!(perps = list.perps.len(), "bybit instruments");
                perps.send_if_modified(|cur| {
                    let changed = *cur != list.perps;
                    if changed {
                        *cur = list.perps.clone();
                    }
                    changed
                });
                DAILY
            }
            Err(e) => {
                tracing::warn!(error = %e, "bybit instruments");
                RETRY
            }
        };
        tokio::time::sleep(Duration::from_millis(wait as u64)).await;
    }
}

/// Keeps every perpetual's liquidation topic subscribed, reconnecting all
/// connections when one fails or the instrument list changes.
async fn liquidation_loop(shared: Shared, mut perps: watch::Receiver<Vec<String>>) {
    let mut failures = 0u32;
    loop {
        let topics = bybit::liquidation_topics(&perps.borrow_and_update());
        if topics.is_empty() {
            if perps.changed().await.is_err() {
                return;
            }
            continue;
        }
        let last_data: Arc<Mutex<Option<Ms>>> = Arc::default();
        let conns = topics.chunks(TOPICS_PER_CONNECTION).map(|chunk| {
            let shared = shared.clone();
            let last_data = last_data.clone();
            async move {
                bybit::stream(bybit::WS, chunk, |text| {
                    record(&shared, dataset::BYBIT_LIQUIDATION, text);
                    *last_data.lock().unwrap_or_else(|e| e.into_inner()) = Some(now_ms());
                })
                .await
            }
            .boxed_local()
        });
        let opened = now_ms();
        tracing::info!(topics = topics.len(), "bybit liquidation stream");
        tokio::select! {
            (res, _, _) = select_all(conns) => {
                let err = res.err().map_or_else(|| "ended".to_owned(), |e| format!("{e:#}"));
                let last = *last_data.lock().unwrap_or_else(|e| e.into_inner());
                tracing::warn!(error = %err, "bybit liquidation stream dropped");
                record_gap(&shared, dataset::BYBIT_LIQUIDATION, last, &err);
                if now_ms() - opened > RETRY {
                    failures = 0;
                }
                tokio::time::sleep(Duration::from_millis(health::backoff_ms(failures) as u64)).await;
                failures += 1;
            }
            changed = perps.changed() => {
                if changed.is_err() {
                    return;
                }
                tracing::info!("bybit instrument list changed; resubscribing");
            }
        }
    }
}

async fn leaderboard_loop(
    http: reqwest::Client,
    shared: Shared,
    tracked: watch::Sender<Vec<String>>,
) {
    loop {
        let res = async {
            let body = http
                .get(hl::LEADERBOARD)
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            hl::select(&body, LEADERBOARD_KEEP, TRACKED, TRACK_MIN_VALUE)
        }
        .await;
        let wait = match res {
            Ok(board) => {
                for row in &board.rows {
                    record(&shared, dataset::HL_LEADERBOARD, row);
                }
                tracing::info!(
                    rows = board.rows.len(),
                    tracked = board.tracked.len(),
                    "hl leaderboard"
                );
                tracked.send_replace(board.tracked);
                DAILY
            }
            Err(e) => {
                tracing::warn!(error = %e, "hl leaderboard");
                RETRY
            }
        };
        tokio::time::sleep(Duration::from_millis(wait as u64)).await;
    }
}

async fn positions_round(http: &reqwest::Client, shared: &Shared, users: &[String]) {
    let mut failed = 0usize;
    for user in users {
        match hl::clearinghouse(http, user).await {
            Ok(body) => {
                let line = format!("{{\"user\":\"{user}\",\"state\":{body}}}");
                record(shared, dataset::HL_POSITIONS, &line);
            }
            Err(e) => {
                failed += 1;
                tracing::debug!(error = %e, user, "hl clearinghouseState");
            }
        }
        tokio::time::sleep(POSITION_GAP).await;
    }
    if failed > 0 {
        tracing::warn!(failed, of = users.len(), "hl positions round");
    }
}

/// Uploads what is buffered plus earlier failures. Returns whether every
/// object went up.
async fn flush(
    put: &dyn Put,
    shared: &Shared,
    prefix: &str,
    pending: &mut VecDeque<Batch>,
) -> bool {
    pending.extend(
        shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take(prefix),
    );
    let mut failed = VecDeque::new();
    for batch in pending.drain(..) {
        match put.put(&batch.key, batch.body.clone()).await {
            Ok(()) => tracing::info!(
                dataset = batch.dataset,
                rows = batch.rows,
                bytes = batch.body.len(),
                "uploaded"
            ),
            Err(e) => {
                tracing::warn!(key = batch.key, error = %e, "upload failed");
                failed.push_back(batch);
            }
        }
    }
    let mut bytes: usize = failed.iter().map(|b| b.body.len()).sum();
    while bytes > PENDING_CAP_BYTES {
        let Some(old) = failed.pop_front() else { break };
        bytes -= old.body.len();
        tracing::error!(
            key = old.key,
            rows = old.rows,
            "dropped an object that never uploaded"
        );
    }
    *pending = failed;
    pending.is_empty()
}

async fn run(put: Box<dyn Put>, prefix: String) -> i32 {
    let shared: Shared = Arc::default();
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent("pbtb-rec")
        .build()
        .expect("http client");
    let (perps_tx, perps_rx) = watch::channel(Vec::new());
    let (tracked_tx, tracked_rx) = watch::channel(Vec::<String>::new());

    let tickers = {
        let (http, shared) = (http.clone(), shared.clone());
        every(MINUTE_MS, 3_000, move || {
            let (http, shared) = (http.clone(), shared.clone());
            async move {
                match bybit::tickers(&http).await {
                    Ok(raw) => record(&shared, dataset::BYBIT_TICKERS, &raw),
                    Err(e) => tracing::warn!(error = %e, "bybit tickers"),
                }
            }
        })
    };
    let ctxs = {
        let (http, shared) = (http.clone(), shared.clone());
        every(MINUTE_MS, 8_000, move || {
            let (http, shared) = (http.clone(), shared.clone());
            async move {
                match hl::asset_ctxs(&http).await {
                    Ok(raw) => record(&shared, dataset::HL_ASSET_CTXS, &raw),
                    Err(e) => tracing::warn!(error = %e, "hl metaAndAssetCtxs"),
                }
            }
        })
    };
    let positions = {
        let (http, shared) = (http.clone(), shared.clone());
        every(POSITIONS_EVERY, 15_000, move || {
            let (http, shared) = (http.clone(), shared.clone());
            let users = tracked_rx.borrow().clone();
            async move { positions_round(&http, &shared, &users).await }
        })
    };
    let collectors = async {
        tokio::join!(
            instruments_loop(http.clone(), shared.clone(), perps_tx),
            liquidation_loop(shared.clone(), perps_rx),
            leaderboard_loop(http.clone(), shared.clone(), tracked_tx),
            tickers,
            ctxs,
            positions,
        );
    };

    let started = now_ms();
    let supervisor = async {
        let mut pending = VecDeque::new();
        let mut last_ok = started;
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        loop {
            let tick = health::next_tick(now_ms(), FLUSH_EVERY, 0);
            tokio::select! {
                _ = sleep_until_ms(tick) => {}
                _ = term.recv() => {
                    tracing::info!("SIGTERM: flushing");
                    flush(&*put, &shared, &prefix, &mut pending).await;
                    return 0;
                }
                _ = tokio::signal::ctrl_c() => {
                    flush(&*put, &shared, &prefix, &mut pending).await;
                    return 0;
                }
            }
            if flush(&*put, &shared, &prefix, &mut pending).await {
                last_ok = now_ms();
            }
            let now = now_ms();
            let silent = health::stale(
                &shared.lock().unwrap_or_else(|e| e.into_inner()),
                now,
                started,
            );
            if let Some(name) = silent {
                tracing::error!(
                    dataset = name,
                    "no new rows; exiting so ECS starts a new task"
                );
                return 1;
            }
            if now - last_ok > UPLOAD_GRACE_MS {
                tracing::error!(pending = pending.len(), "uploads keep failing; exiting");
                return 1;
            }
        }
    };

    tokio::select! {
        code = supervisor => code,
        () = collectors => 1,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        build = std::env::var("PBTB_REC_BUILD").unwrap_or_default(),
        "pbtb-rec starting"
    );
    let bucket = std::env::var("BUCKET").ok().filter(|b| !b.is_empty());
    let (put, prefix): (Box<dyn Put>, String) = match (bucket, std::env::args().nth(1)) {
        (Some(bucket), _) => {
            let aws = aws_config::load_from_env().await;
            let prefix = std::env::var("PREFIX").unwrap_or_else(|_| "live/".into());
            (
                Box::new(S3Put {
                    client: aws_sdk_s3::Client::new(&aws),
                    bucket,
                }),
                prefix,
            )
        }
        (None, Some(dir)) => (Box::new(DirPut(PathBuf::from(dir))), String::new()),
        (None, None) => {
            eprintln!("usage: pbtb-rec <dir>   (or set BUCKET to write to S3)");
            std::process::exit(2);
        }
    };
    let code = run(put, prefix).await;
    std::process::exit(code);
}
