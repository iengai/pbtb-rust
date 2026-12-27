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

use engine_recorder::dedup::Recent;
use engine_recorder::depth::{self, Hot};
use engine_recorder::health::{self, UPLOAD_GRACE_MS};
use engine_recorder::sink::{self, Batch, MINUTE_MS, Ms, Sinks};
use engine_recorder::store::{DirPut, Put, S3Put};
use engine_recorder::{bybit, dataset, hl};
use futures::StreamExt;
use futures::future::{FutureExt, join_all};
use tokio::sync::watch;

type Shared = Arc<Mutex<Sinks>>;

const FLUSH_EVERY: Ms = 10 * MINUTE_MS;
const POSITIONS_EVERY: Ms = 5 * MINUTE_MS;
const DAILY: Ms = 24 * 60 * MINUTE_MS;
const RETRY: Ms = 5 * MINUTE_MS;
/// Liquidation topics per WebSocket connection; Bybit caps one connection's
/// subscription arguments by length.
const TOPICS_PER_CONNECTION: usize = 300;
/// Connections per topic group, each subscribed to the whole group.
const LIQUIDATION_REPLICAS: usize = 2;
/// Liquidation messages remembered to drop the twin connection's copy; far
/// more than arrive while one copy can lag the other.
const LIQUIDATION_SEEN: usize = 20_000;
/// Leaderboard rows kept per ranking, and accounts whose positions are
/// polled.
const LEADERBOARD_KEEP: usize = 1_000;
const TRACKED: usize = 200;
const TRACK_MIN_VALUE: f64 = 10_000.0;
/// Between two position requests: 200 accounts in under three minutes, far
/// below Hyperliquid's per-IP weight limit.
const POSITION_GAP: Duration = Duration::from_millis(700);
/// Whole-market depth summaries, and whole books of the hot symbols.
const DEPTH_EVERY: Ms = 2 * MINUTE_MS;
const BOOKS_EVERY: Ms = 10_000;
/// Between two order book requests of one loop. The sweep asks for about 9
/// a second and the hot books for at most 2 on average: about a tenth of
/// Bybit's 600 per 5 s per IP, which the live bots share.
const BOOK_GAP: Duration = Duration::from_millis(110);
/// Order book requests of one loop in flight, so a slow answer does not
/// stretch the round; `BOOK_GAP` still spaces their starts.
const BOOKS_IN_FLIGHT: usize = 4;
/// No order book request for this long after Bybit reports a rate limit;
/// its IP ban lasts at least ten minutes.
const LIMIT_PAUSE: Ms = 15 * MINUTE_MS;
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

/// One connection of one topic group, reconnected on its own whenever it
/// fails; each drop is recorded as a gap of that connection (the group's
/// other replica may have covered it).
async fn liquidation_connection(
    shared: Shared,
    seen: Arc<Mutex<Recent>>,
    topics: Vec<String>,
    group: usize,
    replica: usize,
) {
    let mut failures = 0u32;
    loop {
        let mut last_data: Option<Ms> = None;
        let opened = now_ms();
        let err = bybit::stream(bybit::WS, &topics, |text| {
            last_data = Some(now_ms());
            let new = seen
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .first(&bybit::message_key(text));
            if new {
                record(&shared, dataset::BYBIT_LIQUIDATION, text);
            }
        })
        .await
        .err()
        .map_or_else(|| "ended".to_owned(), |e| format!("{e:#}"));
        tracing::warn!(error = %err, group, replica, "bybit liquidation connection dropped");
        let gap = serde_json::json!({
            "dataset": dataset::BYBIT_LIQUIDATION,
            "last_data": last_data,
            "error": err,
            "group": group,
            "replica": replica,
        });
        record(&shared, dataset::GAPS, &gap.to_string());
        if now_ms() - opened > RETRY {
            failures = 0;
        }
        tokio::time::sleep(Duration::from_millis(health::backoff_ms(failures) as u64)).await;
        failures += 1;
    }
}

/// Keeps every perpetual's liquidation topic subscribed on
/// `LIQUIDATION_REPLICAS` connections per topic group, so one dropped
/// connection loses nothing while its twin stays up; a message both
/// deliver is recorded once. A changed instrument list resubscribes all.
async fn liquidation_loop(shared: Shared, mut perps: watch::Receiver<Vec<String>>) {
    let seen = Arc::new(Mutex::new(Recent::new(LIQUIDATION_SEEN)));
    loop {
        let topics = bybit::liquidation_topics(&perps.borrow_and_update());
        if topics.is_empty() {
            if perps.changed().await.is_err() {
                return;
            }
            continue;
        }
        let conns = topics
            .chunks(TOPICS_PER_CONNECTION)
            .enumerate()
            .flat_map(|(group, chunk)| {
                (0..LIQUIDATION_REPLICAS).map(move |replica| (group, replica, chunk.to_vec()))
            })
            .map(|(group, replica, chunk)| {
                liquidation_connection(shared.clone(), seen.clone(), chunk, group, replica)
                    .boxed_local()
            });
        tracing::info!(
            topics = topics.len(),
            replicas = LIQUIDATION_REPLICAS,
            "bybit liquidation stream"
        );
        tokio::select! {
            // Connections run until the instrument list changes.
            _ = join_all(conns) => return,
            changed = perps.changed() => {
                if changed.is_err() {
                    return;
                }
                tracing::info!("bybit instrument list changed; resubscribing");
                let gap = serde_json::json!({
                    "dataset": dataset::BYBIT_LIQUIDATION,
                    "last_data": null,
                    "error": "resubscribe",
                });
                record(&shared, dataset::GAPS, &gap.to_string());
            }
        }
    }
}

fn set_hot(tx: &watch::Sender<Vec<String>>, list: Vec<String>) {
    tx.send_if_modified(|cur| {
        let same = cur.len() == list.len() && cur.iter().all(|s| list.contains(s));
        if !same {
            tracing::info!(symbols = list.join(","), "hot symbols");
        }
        *cur = list;
        !same
    });
}

/// Until when the order book loops stay quiet.
type Pause = Arc<Mutex<Ms>>;

fn paused(pause: &Pause) -> bool {
    now_ms() < *pause.lock().unwrap_or_else(|e| e.into_inner())
}

/// Starts the pause, with a gap row, if `err` is a rate limit.
fn note_limit(shared: &Shared, pause: &Pause, err: &anyhow::Error) {
    if !err.is::<bybit::RateLimited>() || paused(pause) {
        return;
    }
    let until = now_ms() + LIMIT_PAUSE;
    *pause.lock().unwrap_or_else(|e| e.into_inner()) = until;
    tracing::error!(error = %err, until, "bybit rate limit; order books paused");
    let gap = serde_json::json!({
        "dataset": dataset::BYBIT_DEPTH,
        "last_data": null,
        "error": err.to_string(),
        "until": until,
    });
    record(shared, dataset::GAPS, &gap.to_string());
}

/// Asks for each symbol's book, `BOOK_GAP` apart, and hands it to `keep`.
/// Skips what is left once the order books are paused. Returns how long the
/// round took.
async fn books_round(
    http: &reqwest::Client,
    shared: &Shared,
    pause: &Pause,
    symbols: &[String],
    levels: usize,
    keep: impl Fn(&str) -> anyhow::Result<()>,
) -> Ms {
    let started = now_ms();
    let mut gap = tokio::time::interval(BOOK_GAP);
    gap.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let requests = futures::stream::unfold((gap, symbols.iter()), |(mut gap, mut left)| async {
        let symbol = left.next()?;
        gap.tick().await;
        (!paused(pause)).then_some((symbol, (gap, left)))
    })
    .map(|symbol| async move { (symbol, bybit::orderbook(http, symbol, levels).await) });
    let mut answers = std::pin::pin!(requests.buffer_unordered(BOOKS_IN_FLIGHT));
    let mut failed = 0usize;
    let mut last_error = String::new();
    while let Some((symbol, answer)) = answers.next().await {
        if let Err(e) = answer.and_then(|raw| keep(&raw)) {
            note_limit(shared, pause, &e);
            failed += 1;
            last_error = format!("{symbol}: {e:#}");
        }
    }
    if failed > 0 {
        tracing::warn!(
            failed,
            of = symbols.len(),
            last_error,
            "bybit order book round"
        );
    }
    now_ms() - started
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

    let (hot_tx, hot_rx) = watch::channel(Vec::<String>::new());
    let pause: Pause = Arc::default();

    let tickers = {
        let (http, shared, pause) = (http.clone(), shared.clone(), pause.clone());
        let perps = perps_rx.clone();
        let hot = Arc::new(Mutex::new(Hot::default()));
        let hot_tx = Arc::new(hot_tx);
        every(MINUTE_MS, 3_000, move || {
            let (http, shared, pause) = (http.clone(), shared.clone(), pause.clone());
            let (perps, hot, hot_tx) = (perps.clone(), hot.clone(), hot_tx.clone());
            async move {
                match bybit::tickers(&http).await {
                    Ok(raw) => {
                        record(&shared, dataset::BYBIT_TICKERS, &raw);
                        let list = hot.lock().unwrap_or_else(|e| e.into_inner()).update(
                            now_ms(),
                            &raw,
                            &perps.borrow(),
                        );
                        match list {
                            Ok(list) => set_hot(&hot_tx, list),
                            Err(e) => tracing::warn!(error = %e, "hot symbols"),
                        }
                    }
                    Err(e) => {
                        note_limit(&shared, &pause, &e);
                        tracing::warn!(error = %e, "bybit tickers");
                    }
                }
            }
        })
    };
    let summaries = {
        let (http, shared, pause) = (http.clone(), shared.clone(), pause.clone());
        let perps = perps_rx.clone();
        every(DEPTH_EVERY, 5_000, move || {
            let (http, shared, pause) = (http.clone(), shared.clone(), pause.clone());
            let symbols = perps.borrow().clone();
            async move {
                let took = books_round(&http, &shared, &pause, &symbols, depth::LEVELS, |raw| {
                    if let Some(line) = depth::summary(raw)? {
                        record(&shared, dataset::BYBIT_DEPTH, &line);
                    }
                    Ok(())
                })
                .await;
                if took >= DEPTH_EVERY {
                    tracing::warn!(
                        took_ms = took,
                        "depth sweep overran; the next one is skipped"
                    );
                } else {
                    tracing::info!(took_ms = took, "depth sweep");
                }
            }
        })
    };
    let books = {
        let (http, shared, pause) = (http.clone(), shared.clone(), pause.clone());
        every(BOOKS_EVERY, 0, move || {
            let (http, shared, pause) = (http.clone(), shared.clone(), pause.clone());
            let symbols = hot_rx.borrow().clone();
            let levels = depth::hot_levels(now_ms(), BOOKS_EVERY);
            async move {
                books_round(&http, &shared, &pause, &symbols, levels, |raw| {
                    record(&shared, dataset::BYBIT_ORDERBOOK, raw);
                    Ok(())
                })
                .await;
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
            summaries,
            books,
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
                *pause.lock().unwrap_or_else(|e| e.into_inner()),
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
