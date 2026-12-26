//! pb-runner entry point.
//!
//! Container contract (docs/CONTRACT.md): `pb-runner <config.json>`, with
//! `api-keys.json` in the working directory, exactly like
//! `python src/main.py configs/<BOT_ID>.json` today, so pbtb-rust only needs
//! a new task-definition family per engine line.
//!
//! Modes: `--check-only` validates the config and exits; without `--live`
//! the loop runs the full planning cycle against the account with a
//! read-only key and logs the orders it would place (dry run / shadow run).
//!
//! Lifecycle mirrors passivbot's `main()` (passivbot.py:22675-22736): the
//! bot runs until its hourly error budget trips (`RestartBotException`),
//! then it is torn down, the process sleeps the 60 s cooldown and starts a
//! fresh bot in-process; restarts in the last 24 h are counted and the
//! process exits (code 30) once they exceed `live.max_n_restarts_per_day`.

use pb_runner::{config, startup};

use anyhow::{Context, Result};
use clap::Parser;
use std::path::PathBuf;

/// Engine line compiled in
#[cfg(feature = "engine-v8")]
pub const ENGINE_MAJOR: u32 = 8;
#[cfg(all(feature = "engine-v7", not(feature = "engine-v8")))]
pub const ENGINE_MAJOR: u32 = 7;
#[cfg(feature = "engine-v9")]
pub const ENGINE_MAJOR: u32 = 9;

/// Exit code when the in-process restart budget is exhausted (Python's
/// `main()` leaves its loop with exit 0 there; 30 makes the reason visible
/// in ECS / CloudWatch).
pub const EXIT_RESTARTS_EXCEEDED: i32 = 30;
/// Exit code when a paper account was liquidated; it is never relaunched.
pub const EXIT_PAPER_LIQUIDATED: i32 = 32;
/// `cooldown_secs = 60` (passivbot.py:22688).
pub const RESTART_COOLDOWN_S: u64 = 60;

#[derive(Parser, Debug)]
#[command(version, about)]
struct Args {
    /// passivbot live config (JSON) of the engine line this binary targets.
    /// Optional when BUCKET/USER_ID/BOT_ID are set (the config is downloaded).
    config: Option<PathBuf>,
    /// Validate the config and exit without connecting to the exchange.
    #[arg(long)]
    check_only: bool,
    /// Send orders. Without this flag the loop only plans and logs (dry run),
    /// except on a paper account (API key `paper`), which always sends.
    #[arg(long)]
    live: bool,
    /// Run a single planning cycle and exit (with --dry-run).
    #[arg(long)]
    once: bool,
    /// `api-keys.json` (passivbot format), default: next to the working directory.
    #[arg(long, default_value = "api-keys.json")]
    api_keys: PathBuf,
}

#[cfg(feature = "engine-v8")]
use pb_runner::cycle_log::{idle_key, position_rows, positions_summary};

#[tokio::main]
async fn main() -> Result<()> {
    // No ANSI: CloudWatch renders none of it and the escape codes added ~15
    // bytes per field to every line.
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    // The task definition points at a MOVING tag (`v810`), so the image a
    // container ran cannot be read back off the task definition or the ECS
    // console -- the tag has usually moved on by the time anyone asks. This
    // line is the only record of which build is running, so it is logged
    // before anything that can fail. `PB_RUNNER_BUILD` is baked in by
    // docker/Dockerfile from the workflow's `GIT_SHA`.
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        engine_line = ENGINE_MAJOR,
        build = std::env::var("PB_RUNNER_BUILD")
            .as_deref()
            .unwrap_or("unknown"),
        "pb-runner starting"
    );
    let mut args = Args::parse();
    // Container contract: fetch config + keys from S3 when BUCKET/USER_ID/BOT_ID are set.
    match startup::s3_inputs_from_env() {
        Ok(None) => {}
        Ok(Some(inputs)) => match startup::download(&inputs).await {
            Ok(d) => {
                args.config = Some(d.config);
                args.api_keys = d.api_keys;
            }
            Err((code, e)) => {
                tracing::error!(error = %e, exit = code, "startup download failed");
                std::process::exit(code);
            }
        },
        Err(code) => {
            tracing::error!(
                exit = code,
                "BUCKET, USER_ID and BOT_ID must be set together"
            );
            std::process::exit(code);
        }
    }
    let config_path = args
        .config
        .clone()
        .ok_or_else(|| anyhow::anyhow!("config path required (or set BUCKET/USER_ID/BOT_ID)"))?;
    let text = std::fs::read_to_string(&config_path)
        .with_context(|| format!("reading {}", config_path.display()))?;
    let cfg = config::LiveConfig::parse(&text, ENGINE_MAJOR)?;
    #[cfg(feature = "engine-v9")]
    {
        let v9 = pb_runner::v9::bot_params::ConfigV9::new(cfg.raw.clone())?;
        tracing::info!(
            engine_line = cfg.engine_major,
            strategy_kind = %v9.strategy_kind_name,
            "config accepted"
        );
        if args.check_only {
            tracing::info!("check-only: config valid, exiting");
            return Ok(());
        }
        return run_v9(&args, v9).await;
    }
    #[cfg(not(feature = "engine-v9"))]
    tracing::info!(
        engine_line = cfg.engine_major,
        exchange = %cfg.exchange,
        strategy_kind = %cfg.strategy_kind,
        approved_coins_long = cfg.approved_coins_long.len(),
        "config accepted"
    );
    #[cfg(not(feature = "engine-v9"))]
    if args.check_only {
        tracing::info!("check-only: config valid, exiting");
        return Ok(());
    }
    #[cfg(feature = "engine-v8")]
    {
        run_live(&args, &text).await
    }
    #[cfg(not(any(feature = "engine-v8", feature = "engine-v9")))]
    {
        anyhow::bail!("this binary was built without an engine")
    }
}

/// Why one bot lifetime ended.
#[cfg(any(feature = "engine-v8", feature = "engine-v9"))]
enum BotExit {
    /// `--once` completed or ctrl-c: leave the process.
    Stop,
    /// Error budget tripped (`RestartBotException`) or startup failed: the
    /// outer loop restarts after the cooldown.
    Restart(String),
}

#[cfg(feature = "engine-v8")]
async fn run_live(args: &Args, config_text: &str) -> Result<()> {
    let raw: serde_json::Value = serde_json::from_str(config_text)?;
    let user = raw
        .pointer("/live/user")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("live.user missing"))?
        .to_string();
    let recv_window_ms = raw
        .pointer("/live/recv_window_ms")
        .and_then(serde_json::Value::as_u64);
    let (client, tap) = connect(args, &user, recv_window_ms, &raw).await?;
    let paper = tap.is_some();
    let max_restarts = raw
        .pointer("/live/max_n_restarts_per_day")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(10) as usize;
    let mut restarts: Vec<u64> = Vec::new();
    loop {
        let exit = run_bot(args, raw.clone(), client.clone(), paper).await;
        match exit {
            BotExit::Stop => return Ok(()),
            BotExit::Restart(reason) => {
                tracing::warn!(reason = %reason, "restarting bot...");
            }
        }
        // passivbot.py:22711-22736: 60 s countdown, then count the restart
        // against the last 24 h and stop when the cap is exceeded.
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(RESTART_COOLDOWN_S)) => {}
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("shutdown requested during restart cooldown");
                return Ok(());
            }
        }
        let now = pb_runner::live::now_ms();
        restarts.push(now);
        restarts.retain(|t| *t > now.saturating_sub(24 * 60 * 60 * 1000));
        if restarts.len() > max_restarts {
            tracing::error!(
                restarts = restarts.len(),
                max_restarts,
                exit = EXIT_RESTARTS_EXCEEDED,
                "n restarts exceeded last 24h; exiting"
            );
            std::process::exit(EXIT_RESTARTS_EXCEEDED);
        }
    }
}

/// One bot lifetime (`setup_bot` + `start_bot`): fresh runner state, fresh
/// error budget, warmup, then the execution loop until it asks for a restart.
#[cfg(feature = "engine-v8")]
async fn run_bot(
    args: &Args,
    raw: serde_json::Value,
    client: std::sync::Arc<dyn pb_exchange_bybit::ExchangeClient>,
    paper: bool,
) -> BotExit {
    use pb_runner::bot_params::ConfigView;
    use pb_runner::exchange_config::ExchangeConfigurator;
    use pb_runner::execute::Executor;
    use pb_runner::live::LiveRunner;

    let view = match ConfigView::new(raw) {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "config view");
            return BotExit::Restart(format!("config: {e:#}"));
        }
    };
    // `live.time_in_force` from the resolved config (template default
    // `good_till_cancelled`, config/schema.py:446): PostOnly only when the
    // config says `post_only` (exchanges/bybit.py:545-549).
    let post_only = view
        .live("time_in_force")
        .and_then(serde_json::Value::as_str)
        .map(|s| s == "post_only")
        .unwrap_or(false);
    let mut exchange_config = ExchangeConfigurator::from_config(&view);
    let mut runner = match LiveRunner::new(view, client.clone()) {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "runner init");
            return BotExit::Restart(format!("init: {e:#}"));
        }
    };
    let symbols = match runner.warmup().await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "warmup failed");
            return BotExit::Restart(format!("warmup: {e:#}"));
        }
    };
    // A paper account always trades: its orders reach no exchange.
    let dry_run = !args.live && !paper;
    tracing::info!(?symbols, dry_run, post_only, "warmup complete");
    if !dry_run {
        if let Err(e) = runner.configure_exchange().await {
            tracing::error!(error = %e, "exchange configuration failed");
            return BotExit::Restart(format!("configure: {e:#}"));
        }
    }
    exchange_config.set_markets(runner.markets().values());
    let mut markets_seen_ms = runner.markets_loaded_ms();
    let mut executor = Executor::new(client.clone(), post_only, exchange_config);
    // Per-cycle log volume policy (crates/runner/src/cycle_log.rs): idle
    // cycles roll up into a heartbeat, an unchanged idle payload is not
    // repeated every cycle.
    let mut cycle_log = pb_runner::cycle_log::CyclePolicy::new();
    loop {
        let t0 = std::time::Instant::now();
        let now = pb_runner::live::now_ms();
        let recent = executor.recent_executions(now).to_vec();
        let planned = runner.plan(&recent).await;
        // Non-fatal failures Python charges to the budget (hourly reload,
        // symbols with exposure dropped from the cycle).
        for _ in 0..runner.take_budget_errors() {
            if let Err(e) = executor.note_error(now) {
                return BotExit::Restart(e.to_string());
            }
        }
        if runner.markets_loaded_ms() != markets_seen_ms {
            markets_seen_ms = runner.markets_loaded_ms();
            executor
                .exchange_config_mut()
                .set_markets(runner.markets().values());
        }
        match planned {
            Ok(cycle) => {
                let p = &cycle.plan;
                let deferred = p.deferred_by_barrier
                    + p.deferred_recent
                    + p.deferred_churn
                    + p.deferred_capacity;
                let skipped = p.skipped_market_snapshot + p.skipped_market_distance;
                let warnings = cycle.output.diagnostics.warnings.len();
                // A cycle that did nothing but match the resting orders is
                // idle: it goes to DEBUG and into the heartbeat. Anything
                // actionable keeps the per-cycle INFO line.
                let active = !p.cancels.is_empty()
                    || !p.creates.is_empty()
                    || deferred > 0
                    || skipped > 0
                    || !cycle.skipped_symbols.is_empty()
                    || warnings > 0;
                let ms = t0.elapsed().as_millis();
                macro_rules! planned_line {
                    ($lvl:ident) => {
                        tracing::$lvl!(
                            cycle = runner.cycles,
                            ms,
                            ideal = cycle.planned.len(),
                            cancels = p.cancels.len(),
                            creates = p.creates.len(),
                            matched = p.matched_exact + p.matched_tolerance,
                            deferred,
                            skipped,
                            skipped_symbols = cycle.skipped_symbols.len(),
                            warnings,
                            "planned"
                        )
                    };
                }
                if active {
                    planned_line!(info);
                } else {
                    planned_line!(debug);
                }
                if let Some(hb) = cycle_log.record_cycle(std::time::Instant::now(), ms, active) {
                    // mem_mb is the per-task memory source for `bot-status
                    // --memory` (crates/runner/src/mem.rs); -1 = not readable.
                    let mem_mb = pb_runner::mem::container_memory_mb()
                        .map_or(-1, |m| i64::try_from(m).unwrap_or(i64::MAX));
                    tracing::info!(
                        cycle = runner.cycles,
                        cycles = hb.cycles,
                        active = hb.active,
                        ms_max = hb.ms_max,
                        ms_mean = hb.ms_mean,
                        ideal = cycle.planned.len(),
                        matched = p.matched_exact + p.matched_tolerance,
                        mem_mb,
                        "heartbeat"
                    );
                }
                // The count alone cannot be acted on: a bot that plans nothing
                // looks identical to a bot with nothing to do. Name the engine's
                // warnings and the per-symbol activity so an idle cycle is
                // diagnosable from the log alone.
                if warnings > 0 {
                    tracing::warn!(
                        warnings = ?cycle.output.diagnostics.warnings,
                        "engine warnings"
                    );
                }
                if cycle.planned.is_empty() {
                    // The payload is only written when it differs from the
                    // last one written (or every IDLE_PAYLOAD_REMINDER): the
                    // same line every second for a bot with nothing to do was
                    // two thirds of the task group's CloudWatch bytes.
                    //
                    // The de-duplication key holds only state-like fields:
                    // `balance_raw` (carries unrealised PnL) and
                    // `effective_min_cost` follow the price and differ every
                    // cycle, so comparing the full line never suppressed
                    // anything (seen 2026-12-02: six consecutive lines, same
                    // balance/positions/states, balance_raw differing in the
                    // 4th decimal). The WARN line itself still carries them.
                    let balance = cycle.input.get("balance");
                    let balance_raw = cycle.input.get("balance_raw");
                    let rows = position_rows(&cycle.input);
                    let positions = positions_summary(&rows);
                    let states = &cycle.output.diagnostics.symbol_states;
                    let loss_gate_blocks = &cycle.output.diagnostics.loss_gate_blocks;
                    let key = idle_key(balance, &rows, states, loss_gate_blocks);
                    match cycle_log.no_ideal_orders(std::time::Instant::now(), key) {
                        pb_runner::cycle_log::IdleVerdict::Full => tracing::warn!(
                            cycle = runner.cycles,
                            ?balance,
                            ?balance_raw,
                            %positions,
                            ?states,
                            ?loss_gate_blocks,
                            "no ideal orders this cycle"
                        ),
                        pb_runner::cycle_log::IdleVerdict::Suppressed => {
                            tracing::debug!(
                                cycle = runner.cycles,
                                "no ideal orders this cycle (unchanged)"
                            )
                        }
                    }
                } else if let Some(empty_cycles) = cycle_log.ideal_orders_resumed() {
                    tracing::info!(
                        cycle = runner.cycles,
                        empty_cycles,
                        ideal = cycle.planned.len(),
                        "ideal orders resumed"
                    );
                }
                // A count of deferrals is not diagnosable: it says the plan
                // wanted something it did not send and never says what. That
                // gap is what made the abot shadow's standing `deferred=1`
                // unreadable -- a dry run cannot perform its own cancels, so
                // the cancel-first barrier holds the replacement forever and
                // the log repeats without ever naming the order. Python logs
                // the same thing (`cancel-first barrier deferred N`).
                for (o, why) in &p.deferred_orders {
                    tracing::info!(symbol = %o.symbol, side = ?o.side, pside = ?o.pside, qty = o.qty, price = o.price, order_type = %o.pb_order_type, reason = why, "deferred");
                }
                if dry_run {
                    for o in &p.cancels {
                        tracing::info!(symbol = %o.symbol, side = ?o.side, pside = ?o.pside, qty = o.qty, price = o.price, order_type = %o.pb_order_type, "dry-run cancel");
                    }
                    for o in &p.creates {
                        tracing::info!(symbol = %o.symbol, side = ?o.side, pside = ?o.pside, qty = o.qty, price = o.price, order_type = %o.pb_order_type, limit = o.limit, "dry-run create");
                    }
                } else {
                    match executor.execute(p, now).await {
                        Ok(r) => {
                            runner.note_write_failures(&r.write_failures, now);
                            // An all-zero wave says nothing the heartbeat
                            // does not; it stays at DEBUG.
                            macro_rules! wave_line {
                                ($lvl:ident) => {
                                    tracing::$lvl!(
                                        cycle = runner.cycles,
                                        cancels_ok = r.cancels_ok,
                                        creates_ok = r.creates_ok,
                                        failures = r.failures,
                                        skipped_dirty = r.skipped_dirty,
                                        skipped_pending_config = r.skipped_pending_config,
                                        "wave done"
                                    )
                                };
                            }
                            if active
                                || r.cancels_ok != 0
                                || r.creates_ok != 0
                                || r.failures != 0
                                || r.skipped_dirty != 0
                                || r.skipped_pending_config != 0
                            {
                                wave_line!(info);
                            } else {
                                wave_line!(debug);
                            }
                        }
                        Err(e) => {
                            tracing::error!(error = %e, "restart requested");
                            return BotExit::Restart(e.to_string());
                        }
                    }
                }
            }
            Err(e) => {
                // run_execution_loop (passivbot.py:6657-6760): a rate limit
                // backs off 5 s, any other exception 1 s
                // (`_handle_execution_loop_failure`); both charge the same
                // error budget as write failures.
                let rate_limited = e.chain().any(|c| {
                    matches!(
                        c.downcast_ref::<pb_exchange_bybit::ExchangeError>(),
                        Some(pb_exchange_bybit::ExchangeError::RateLimited { .. })
                    )
                });
                tracing::error!(error = %e, rate_limited, "[error] operation=run_execution_loop action=record_error_restart_backoff cycle=abandoned");
                if let Err(e) = executor.note_error(now) {
                    tracing::error!(error = %e, "restart requested");
                    return BotExit::Restart(e.to_string());
                }
                if !args.once {
                    let backoff = if rate_limited { 5.0 } else { 1.0 };
                    tokio::time::sleep(std::time::Duration::from_secs_f64(backoff)).await;
                }
            }
        }
        if args.once {
            return BotExit::Stop;
        }
        tokio::select! {
            _ = tokio::time::sleep(runner.sleep_between_cycles()) => {}
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("shutdown requested");
                return BotExit::Stop;
            }
        }
    }
}

/// Line 9: the bot lifetime loop with passivbot's restart budget around
/// [`run_bot_v9`].
#[cfg(feature = "engine-v9")]
async fn run_v9(args: &Args, cfg: pb_runner::v9::bot_params::ConfigV9) -> Result<()> {
    use pb_runner::startup::now_ms;

    let user = cfg
        .live_value("user")?
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("live.account.user missing"))?
        .to_string();
    let recv_window_ms = cfg
        .live_value("recv_window_ms")
        .ok()
        .and_then(serde_json::Value::as_u64);
    let (client, tap) = connect(args, &user, recv_window_ms, cfg.config()).await?;
    let max_restarts = cfg
        .live_value("max_n_restarts_per_day")
        .ok()
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(10) as usize;
    let watchdog = pb_runner::watchdog::PlanWatchdog::from_env();
    let mut restarts: Vec<u64> = Vec::new();
    loop {
        match run_bot_v9(
            args,
            cfg.clone(),
            client.clone(),
            tap.clone(),
            watchdog.as_ref(),
        )
        .await
        {
            BotExit::Stop => return Ok(()),
            BotExit::Restart(reason) => tracing::warn!(reason = %reason, "restarting bot..."),
        }
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(RESTART_COOLDOWN_S)) => {}
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("shutdown requested during restart cooldown");
                return Ok(());
            }
        }
        let now = now_ms();
        restarts.push(now);
        restarts.retain(|t| *t > now.saturating_sub(24 * 60 * 60 * 1000));
        if restarts.len() > max_restarts {
            tracing::error!(
                restarts = restarts.len(),
                max_restarts,
                exit = EXIT_RESTARTS_EXCEEDED,
                "n restarts exceeded last 24h; exiting"
            );
            std::process::exit(EXIT_RESTARTS_EXCEEDED);
        }
    }
}

/// The exchange client of `user`'s key, and whether it is a paper account:
/// the key `paper` trades a simulated account over Bybit's public data, any
/// other key is the bot's own.
#[cfg(any(feature = "engine-v8", feature = "engine-v9"))]
async fn connect(
    args: &Args,
    user: &str,
    recv_window_ms: Option<u64>,
    config: &serde_json::Value,
) -> Result<(
    std::sync::Arc<dyn pb_exchange_bybit::ExchangeClient>,
    Option<pb_runner::paper::MinuteTap>,
)> {
    use pb_exchange_bybit::bybit::{BybitClient, BybitConfig};
    use std::sync::Arc;

    let key = startup::load_api_key(&args.api_keys, user)?;
    anyhow::ensure!(
        key.exchange == "bybit",
        "only bybit is supported (got {})",
        key.exchange
    );
    let paper = pb_runner::paper::is_paper_key(&key.key)
        .then(|| pb_runner::paper::starting_balance(&key.secret));
    // `live.recv_window_ms` is what the Python bot hands ccxt
    // (`options.recvWindow`); when absent, the client default (5 s) applies.
    let mut bybit_cfg = BybitConfig::mainnet(key.key, key.secret);
    if let Some(ms) = recv_window_ms {
        bybit_cfg.recv_window_ms = ms;
    }
    // The broker code is an environment override, not a config key: the
    // config objects in S3 are the SAME objects the Python bots read, and a
    // pb-runner-only field in them would be a field passivbot has to tolerate.
    // passivbot overrides its own registry by env too
    // (`PASSIVBOT_BROKER_CODES_PATH`). Empty value = send no `Referer`, which
    // costs the sub-minimum-notional waiver (D25/D26).
    if let Ok(id) = std::env::var("PB_RUNNER_BROKER_ID") {
        bybit_cfg.broker_id = id;
    }
    tracing::info!(
        broker_id = %if bybit_cfg.broker_id.is_empty() { "<none>" } else { &bybit_cfg.broker_id },
        "[config] broker attribution"
    );
    let bybit = Arc::new(BybitClient::new(bybit_cfg)?);
    Ok(match paper {
        None => (bybit, None),
        Some(balance) => {
            let (exchange, tap) = paper_exchange(config, bybit, balance).await?;
            (exchange, Some(tap))
        }
    })
}

/// End the task: a liquidated account has nothing left to trade with.
#[cfg(any(feature = "engine-v8", feature = "engine-v9"))]
fn exit_liquidated() {
    tracing::error!(
        exit = EXIT_PAPER_LIQUIDATED,
        "[paper] the account was liquidated; move its paper_state_rs.json away to start a new one"
    );
    std::process::exit(EXIT_PAPER_LIQUIDATED);
}

/// A paper account (API key `paper`, secret = start balance) over Bybit's
/// public data. On ECS it is kept at `<user_id>/<bot_id>/paper_state_rs.json`
/// in the bot bucket, beside the config; a local run keeps it in memory.
#[cfg(any(feature = "engine-v8", feature = "engine-v9"))]
async fn paper_exchange(
    config: &serde_json::Value,
    public: std::sync::Arc<pb_exchange_bybit::bybit::BybitClient>,
    balance: f64,
) -> Result<(
    std::sync::Arc<dyn pb_exchange_bybit::ExchangeClient>,
    pb_runner::paper::MinuteTap,
)> {
    use pb_runner::paper::{MemoryStore, PaperExchange, PaperStore, S3Store};
    use std::sync::Arc;

    let store: Arc<dyn PaperStore> = match pb_runner::startup::s3_inputs_from_env() {
        Ok(Some(inputs)) => {
            let shared = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
            let key = format!("{}/{}/paper_state_rs.json", inputs.user_id, inputs.bot_id);
            tracing::info!(bucket = %inputs.bucket, %key, "[paper] account store");
            Arc::new(S3Store::new(
                aws_sdk_s3::Client::new(&shared),
                inputs.bucket,
                key,
            ))
        }
        _ => {
            tracing::warn!("[paper] no BUCKET/USER_ID/BOT_ID: the account is not saved");
            Arc::new(MemoryStore::default())
        }
    };
    let buffer = config
        .pointer("/backtest/limit_order_fill_buffer_fraction")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.0);
    let exchange = PaperExchange::open(
        public.clone(),
        public,
        store,
        balance,
        buffer,
        Arc::new(pb_runner::startup::now_ms),
    )
    .await
    .context("paper account")?
    .on_liquidated(exit_liquidated);
    if exchange.state().await.liquidated_ms.is_some() {
        exit_liquidated();
    }
    tracing::info!(
        balance,
        buffer,
        "[paper] trading a simulated account on live market data"
    );
    let tap = exchange.minute_tap();
    Ok((Arc::new(exchange), tap))
}

/// One line-9 bot lifetime: warmup, hedge mode (live), then plan every
/// cycle and, with `--live` or on a paper account, send the plan. A dry
/// run logs the plan and sends nothing, so its account never moves and its
/// churn gate sees no attempts.
#[cfg(feature = "engine-v9")]
async fn run_bot_v9(
    args: &Args,
    cfg: pb_runner::v9::bot_params::ConfigV9,
    client: std::sync::Arc<dyn pb_exchange_bybit::ExchangeClient>,
    paper: Option<pb_runner::paper::MinuteTap>,
    watchdog: Option<&pb_runner::watchdog::PlanWatchdog>,
) -> BotExit {
    use pb_runner::startup::now_ms;
    use pb_runner::v9::live::{executor, release_after_execute, LiveRunner9};
    use std::sync::Arc;

    // A paper account always trades: its orders reach no exchange.
    let dry_run = !args.live && paper.is_none();
    let delay = cfg
        .live_value("execution_delay_seconds")
        .ok()
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(2.0)
        .max(0.5);
    let mut exec = executor(&cfg, client.clone());
    // A dry run never sets hedge mode, so it plans as the account would be
    // once the live bot has set it.
    let mut runner = match LiveRunner9::new(cfg, client, Arc::new(now_ms), true) {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "runner init");
            return BotExit::Restart(format!("init: {e:#}"));
        }
    };
    if runner
        .config()
        .live_value("enable_forager_ws_candles")
        .ok()
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true)
    {
        runner.set_candle_feed(pb_exchange_bybit::bybit::ws::KlineFeed::spawn(
            pb_exchange_bybit::bybit::ws::MAINNET_PUBLIC_LINEAR,
        ));
    }
    if let Some(dir) = std::env::var_os("PB_SHARED_CLOSES").filter(|d| !d.is_empty()) {
        runner.share_closes(dir.into());
    }
    if let Some(tap) = paper {
        runner.set_paper_tap(tap);
    }
    if let Err(e) = runner.warmup().await {
        tracing::error!(error = %format!("{e:#}"), "warmup failed");
        return BotExit::Restart(format!("warmup: {e:#}"));
    }
    if !dry_run {
        if let Err(e) = runner.configure_exchange().await {
            tracing::error!(error = %format!("{e:#}"), "exchange configuration failed");
            return BotExit::Restart(format!("configure: {e:#}"));
        }
    }
    tracing::info!(dry_run, "line 9 warmup complete");
    let mut cycle_log = pb_runner::cycle_log::CyclePolicy::new();
    let mut last_plan: Option<String> = None;
    loop {
        let t0 = std::time::Instant::now();
        let now = now_ms();
        exec.exchange_config_mut()
            .set_markets(runner.markets().values());
        let recent = exec.recent_executions(now).to_vec();
        let planned = runner.plan().await;
        for _ in 0..runner.take_budget_errors() {
            if let Err(e) = exec.note_error(now) {
                return BotExit::Restart(e.to_string());
            }
        }
        let planned = match planned {
            Ok(cycle) => runner
                .plan_orders(&cycle, &recent)
                .await
                .map(|p| (cycle, p)),
            Err(e) => Err(e),
        };
        match planned {
            Ok((cycle, plan)) => {
                let ms = t0.elapsed().as_millis();
                let signature = format!(
                    "{:?}",
                    (&plan.creates, &plan.cancels, &plan.deferred_orders)
                );
                let active = !plan.cancels.is_empty() || !plan.creates.is_empty();
                if active || last_plan.as_deref() != Some(signature.as_str()) {
                    tracing::info!(
                        cycle = runner.cycles,
                        ms,
                        symbols = cycle.symbols.len(),
                        ideal = cycle.orders.len(),
                        open = cycle.open_orders.len(),
                        matched_exact = plan.matched_exact,
                        matched_tolerance = plan.matched_tolerance,
                        creates = plan.creates.len(),
                        cancels = plan.cancels.len(),
                        deferred = plan.deferred_orders.len(),
                        warnings = cycle.output.diagnostics.warnings.len(),
                        "planned"
                    );
                    for (o, why) in &plan.deferred_orders {
                        tracing::info!(symbol = %o.symbol, side = ?o.side, pside = ?o.pside, qty = o.qty, price = o.price, order_type = %o.pb_order_type, reason = why, "deferred");
                    }
                    for ((pside, symbol), reason) in &cycle.hsl_overrides {
                        tracing::warn!(%symbol, pside, reason, "hsl mode override");
                    }
                    if !cycle.output.diagnostics.warnings.is_empty() {
                        tracing::warn!(warnings = ?cycle.output.diagnostics.warnings, "engine warnings");
                    }
                    last_plan = Some(signature);
                } else {
                    tracing::debug!(cycle = runner.cycles, ms, "planned (unchanged)");
                }
                if let Some(hb) = cycle_log.record_cycle(std::time::Instant::now(), ms, active) {
                    let mem_mb = pb_runner::mem::container_memory_mb()
                        .map_or(-1, |m| i64::try_from(m).unwrap_or(i64::MAX));
                    tracing::info!(
                        cycle = runner.cycles,
                        cycles = hb.cycles,
                        active = hb.active,
                        ms_max = hb.ms_max,
                        ms_mean = hb.ms_mean,
                        ideal = cycle.orders.len(),
                        mem_mb,
                        hsl = ?runner.hsl_cache_totals(),
                        "heartbeat"
                    );
                }
                if dry_run || !active {
                    if let Some(dog) = watchdog {
                        dog.accepted();
                    }
                }
                if dry_run {
                    for o in &plan.cancels {
                        tracing::info!(symbol = %o.symbol, side = ?o.side, pside = ?o.pside, qty = o.qty, price = o.price, order_type = %o.pb_order_type, "dry-run cancel");
                    }
                    for o in &plan.creates {
                        tracing::info!(symbol = %o.symbol, side = ?o.side, pside = ?o.pside, qty = o.qty, price = o.price, order_type = %o.pb_order_type, limit = o.limit, "dry-run create");
                    }
                } else if active {
                    match exec.execute(&plan, now).await {
                        Ok(r) => {
                            runner.record_wave(&cycle, &r);
                            if let Some(dog) = watchdog {
                                dog.accepted();
                            }
                            tracing::info!(
                                cycle = runner.cycles,
                                cancels_ok = r.cancels_ok,
                                creates_ok = r.creates_ok,
                                failures = r.failures,
                                skipped_dirty = r.skipped_dirty,
                                skipped_pending_config = r.skipped_pending_config,
                                "wave done"
                            );
                            if let Some(release) =
                                release_after_execute(&plan, &r, runner.max_cancels_per_batch())
                            {
                                tracing::info!(
                                    cancels = release.cancels.len(),
                                    "[order] releasing cancels postponed by close-first"
                                );
                                match exec.execute(&release, now).await {
                                    Ok(r) => runner.record_wave(&cycle, &r),
                                    Err(e) => {
                                        tracing::error!(error = %e, "restart requested");
                                        return BotExit::Restart(e.to_string());
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            tracing::error!(error = %e, "restart requested");
                            return BotExit::Restart(e.to_string());
                        }
                    }
                }
            }
            Err(e) => {
                // run_execution_loop: a rate limit backs off 5 s, anything
                // else 1 s; both charge the write error budget.
                let rate_limited = e.chain().any(|c| {
                    matches!(
                        c.downcast_ref::<pb_exchange_bybit::ExchangeError>(),
                        Some(pb_exchange_bybit::ExchangeError::RateLimited { .. })
                    )
                });
                tracing::error!(error = %format!("{e:#}"), rate_limited, "[error] operation=run_execution_loop action=record_error_restart_backoff cycle=abandoned");
                if let Err(e) = exec.note_error(now) {
                    tracing::error!(error = %e, "restart requested");
                    return BotExit::Restart(e.to_string());
                }
                if !args.once {
                    let backoff = if rate_limited { 5.0 } else { 1.0 };
                    tokio::time::sleep(std::time::Duration::from_secs_f64(backoff)).await;
                }
            }
        }
        pb_runner::mem::release_free_memory();
        if args.once {
            return BotExit::Stop;
        }
        runner.top_up_shared_closes().await;
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs_f64(delay)) => {}
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("shutdown requested");
                return BotExit::Stop;
            }
        }
    }
}
