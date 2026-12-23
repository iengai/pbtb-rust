//! Line-9 planning-loop parity check (PLAN L9.3a). The runner's v9 planning
//! loop (`v9::live::LiveRunner9`) runs against the mock exchange through the
//! scenario a Python v9 fake-exchange run recorded, and each step's engine
//! input and output are compared with the recording of the same scenario
//! minute.
//!
//! By default the runner does not execute: after each step the harness replays the
//! Python bot's own `create_order` / `cancel_order` requests of that minute
//! (`remote_calls.json`), so the account evolves exactly as it did in the
//! recorded run and every later step is compared on the same state. See
//! `--execute` below for the alternative.
//!
//! Each cycle's order plan (`LiveRunner9::plan_orders`) is compared with the
//! requests the Python bot sent in that cycle: the creates by symbol, sides,
//! reduce-only flag, order type, quantity and price, the cancels by order id.
//!
//! With `--execute` the runner sends its own plan through its executor
//! instead of replaying the Python requests (one runner cycle where the
//! Python bot wrote, and at the end of each minute), and each minute's
//! writes are compared with the Python bot's.
//!
//!     pb-mockrun9 --config <run>/config.json --scenario <run>/scenario.json \
//!         --recordings <run>/recordings --calls <artifacts>/remote_calls.json

use anyhow::{anyhow, bail, Context, Result};
use clap::Parser;
use pb_exchange_bybit::{ExchangeClient, NewOrder, OrderType, PositionSide, Side};
use pb_runner::jsonexact::parse_exact;
use pb_runner::mock_exchange::{MockExchange, Scenario};
use pb_runner::reconcile::{pb_order_type_from_custom_id, OrderRec, RecentExecution};
use pb_runner::v9::bot_params::ConfigV9;
use pb_runner::v9::live::{executor, LiveRunner9};
use pb_runner::v9::replay::{diff, path_class};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Parser, Debug)]
struct Args {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    scenario: PathBuf,
    /// Recorder output: `<wall-ms>_<hash>.in.json` / `.out.json` pairs.
    #[arg(long)]
    recordings: PathBuf,
    /// The fake run's `remote_calls.json`.
    #[arg(long)]
    calls: PathBuf,
    #[arg(long, default_value_t = 0)]
    max_steps: usize,
    #[arg(long)]
    verbose: bool,
    /// Execute the runner's own plan instead of replaying the Python requests.
    #[arg(long)]
    execute: bool,
    /// Advance the runner's wall clock by this many ms on every read within
    /// a scenario minute, as a live clock moves while a cycle fetches; 0
    /// freezes it at the minute, as the fake exchange does.
    #[arg(long, default_value_t = 0)]
    wall_tick_ms: u64,
    /// Rebuild HSL scope owners after this many ms (default: `hsl::RECYCLE_AFTER_MS`).
    #[arg(long)]
    hsl_recycle_ms: Option<i64>,
}

/// `(path, message)` per mismatching leaf.
type Mismatches = Vec<(String, String)>;

fn read_json(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
    parse_exact(&text).with_context(|| path.display().to_string())
}

/// The recorded engine calls per scenario minute: (input, output).
fn recordings(dir: &Path) -> Result<BTreeMap<u64, Vec<(Value, Value)>>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().ends_with(".in.json"))
        .collect();
    files.sort();
    let mut out: BTreeMap<u64, Vec<(Value, Value)>> = BTreeMap::new();
    for path in files {
        let input = read_json(&path)?;
        let ts = input
            .get("timestamp_ms")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("{}: no timestamp_ms", path.display()))?;
        let out_path = PathBuf::from(path.to_string_lossy().replace(".in.json", ".out.json"));
        let output = read_json(&out_path)?;
        out.entry(ts).or_default().push((input, output));
    }
    Ok(out)
}

fn str_field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("remote call without {key}: {v}"))
}

/// Replay the Python bot's order requests of one scenario minute.
async fn replay_requests(mock: &MockExchange, calls: &[Value]) -> Result<(usize, usize)> {
    let (mut created, mut cancelled) = (0, 0);
    for c in calls {
        match str_field(c, "method")? {
            "create_order" => {
                let o = NewOrder {
                    client_id: str_field(c, "client_order_id")?.to_string(),
                    symbol: str_field(c, "symbol")?.to_string(),
                    side: if str_field(c, "side")? == "buy" {
                        Side::Buy
                    } else {
                        Side::Sell
                    },
                    pside: if str_field(c, "position_side")? == "long" {
                        PositionSide::Long
                    } else {
                        PositionSide::Short
                    },
                    qty: c["amount"].as_f64().ok_or_else(|| anyhow!("amount"))?,
                    price: c["price"].as_f64().unwrap_or(0.0),
                    reduce_only: c["reduce_only"].as_bool().unwrap_or(false),
                    post_only: false,
                    order_type: if str_field(c, "order_type")? == "market" {
                        OrderType::Market
                    } else {
                        OrderType::Limit
                    },
                };
                for r in mock.create_orders(&[o]).await {
                    r.map_err(|e| anyhow!("replayed create refused: {e}"))?;
                }
                created += 1;
            }
            "cancel_order" => {
                let id = c
                    .get("order_id")
                    .or_else(|| c.get("id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("cancel without order_id: {c}"))?;
                let symbol = str_field(c, "symbol")?;
                for r in mock
                    .cancel_orders(&[(id.to_string(), symbol.to_string())])
                    .await
                {
                    r.map_err(|e| anyhow!("replayed cancel refused: {e}"))?;
                }
                cancelled += 1;
            }
            _ => {}
        }
    }
    Ok((created, cancelled))
}

/// A create as compared: symbol, side, position side, reduce-only, order
/// type, quantity and price in Python's `repr` (`market` for a market
/// order: the fake exchange logs its fill price there, and Bybit ignores it).
type CreateKey = (String, String, String, bool, String, String, String);

fn repr(x: f64) -> String {
    pb_runner::pyjson::float_repr(x).unwrap_or_else(|_| format!("{x}"))
}

fn side_str(s: Side) -> &'static str {
    match s {
        Side::Buy => "buy",
        Side::Sell => "sell",
    }
}

fn pside_str(p: PositionSide) -> &'static str {
    match p {
        PositionSide::Long => "long",
        PositionSide::Short => "short",
    }
}

fn planned_create(o: &OrderRec) -> CreateKey {
    (
        o.symbol.clone(),
        side_str(o.side).into(),
        pside_str(o.pside).into(),
        o.reduce_only,
        o.pb_order_type.clone(),
        repr(o.qty),
        if o.limit {
            repr(o.price)
        } else {
            "market".into()
        },
    )
}

fn requested_creates(calls: &[Value]) -> Vec<CreateKey> {
    calls
        .iter()
        .filter(|c| c["method"] == "create_order")
        .map(|c| {
            (
                c["symbol"].as_str().unwrap_or("").to_string(),
                c["side"].as_str().unwrap_or("").to_string(),
                c["position_side"].as_str().unwrap_or("").to_string(),
                c["reduce_only"].as_bool().unwrap_or(false),
                pb_order_type_from_custom_id(c["client_order_id"].as_str()),
                repr(c["amount"].as_f64().unwrap_or(0.0)),
                if c["order_type"] == "market" {
                    "market".into()
                } else {
                    repr(c["price"].as_f64().unwrap_or(0.0))
                },
            )
        })
        .collect()
}

fn requested_cancels(calls: &[Value]) -> Vec<String> {
    calls
        .iter()
        .filter(|c| c["method"] == "cancel_order")
        .filter_map(|c| c.get("order_id").or_else(|| c.get("id")))
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let args = Args::parse();
    let cfg = ConfigV9::new(read_json(&args.config)?)?;
    let mock = Arc::new(MockExchange::new(Scenario::load(&args.scenario)?)?);
    let recs = recordings(&args.recordings)?;
    if recs.is_empty() {
        bail!("{}: no *.in.json recordings", args.recordings.display());
    }
    let mut calls: BTreeMap<u64, Vec<Value>> = BTreeMap::new();
    // The Python candle cache's 1h history per symbol: the earliest `since`
    // fetched so far (the fold window starts there until it is full).
    let mut h1_fetches: BTreeMap<String, Vec<(u64, u64)>> = BTreeMap::new();
    for c in read_json(&args.calls)?
        .as_array()
        .ok_or_else(|| anyhow!("remote_calls.json is not a list"))?
    {
        let Some(ts) = c.get("timestamp").and_then(Value::as_u64) else {
            continue;
        };
        if c["method"] == "fetch_ohlcv" && c["timeframe"] == "1h" {
            if let (Some(sym), Some(since)) = (c["symbol"].as_str(), c["since"].as_u64()) {
                h1_fetches
                    .entry(sym.to_string())
                    .or_default()
                    .push((ts, since));
            }
        }
        calls.entry(ts).or_default().push(c.clone());
    }
    let m = mock.clone();
    let tick = args.wall_tick_ms;
    let reads = std::sync::Mutex::new((0u64, 0u64));
    let wall = move || {
        let bar = m.now_ms();
        let mut r = reads.lock().unwrap_or_else(|e| e.into_inner());
        if r.0 != bar {
            *r = (bar, 0);
        }
        let t = bar + r.1 * tick;
        r.1 += 1;
        t
    };
    let mut runner = LiveRunner9::new(cfg, mock.clone(), Arc::new(wall), false)?;
    let m = mock.clone();
    runner.set_monotonic_clock(Arc::new(move || m.now_ms() as f64 / 1000.0));
    if let Some(ms) = args.hsl_recycle_ms {
        runner.set_hsl_recycle_after_ms(ms);
    }
    runner.warmup().await?;
    let mut recent: Vec<RecentExecution> = Vec::new();
    let mut exec = executor(runner.config(), mock.clone());
    let mut minute_lines: Vec<String> = Vec::new();
    let (mut minutes_cmp, mut minutes_same) = (0usize, 0usize);
    let mut order_lines: Vec<String> = Vec::new();
    let (mut order_cycles, mut order_same) = (0usize, 0usize);
    let last_rec = *recs.keys().next_back().expect("nonempty");
    let mut by_class: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let (mut steps, mut compared, mut bad, mut leaves) = (0usize, 0usize, 0usize, 0usize);
    loop {
        let now = mock.now_ms();
        for (sym, fetches) in &h1_fetches {
            if let Some(start) = fetches
                .iter()
                .filter(|(t, _)| *t <= now)
                .map(|(_, s)| *s)
                .min()
            {
                runner.pin_h1_start(sym, start);
            }
        }
        // Python ran one cycle per `fetch_balance` of the minute, each planning
        // on the state its predecessors' order requests left. Replay them the
        // same way: plan, then apply that cycle's requests.
        let minute_calls = calls.get(&now).cloned().unwrap_or_default();
        let mut cycles: Vec<Vec<Value>> = Vec::new();
        let mut rs_writes: Vec<String> = Vec::new();
        let mut py_writes: Vec<String> = Vec::new();
        for c in minute_calls {
            if c["method"] == "fetch_balance" || cycles.is_empty() {
                cycles.push(Vec::new());
            }
            cycles.last_mut().expect("nonempty").push(c);
        }
        if cycles.is_empty() {
            cycles.push(Vec::new());
        }
        let wanted = recs.get(&now).map(Vec::as_slice).unwrap_or(&[]);
        let mut matched = vec![false; wanted.len()];
        let mut best_misses: Option<Mismatches> = None;
        for cycle_calls in &cycles {
            let cycle = runner
                .plan()
                .await
                .with_context(|| format!("step at {now}"))?;
            let got_out = serde_json::to_value(&cycle.output)?;
            let mut best: Option<(usize, Mismatches, usize)> = None;
            for (k, (want_in, want_out)) in wanted.iter().enumerate() {
                let mut misses = Vec::new();
                let mut n = 0;
                diff("", want_in, &cycle.input, &mut misses, &mut n);
                diff(
                    "/out/orders",
                    &want_out["orders"],
                    &got_out["orders"],
                    &mut misses,
                    &mut n,
                );
                if best.as_ref().is_none_or(|b| misses.len() < b.1.len()) {
                    best = Some((k, misses, n));
                }
            }
            if let Some((k, misses, n)) = best {
                if misses.is_empty() {
                    matched[k] = true;
                    leaves += n;
                } else if best_misses.as_ref().is_none_or(|b| misses.len() < b.len()) {
                    best_misses = Some(misses);
                }
            }
            // Most of Python's cycles are confirming account reads after a
            // write and plan nothing. Compare the cycles that wrote, and the
            // minute's last cycle, which must want no further write.
            let wrote = cycle_calls
                .iter()
                .any(|c| c["method"] == "create_order" || c["method"] == "cancel_order");
            let last_cycle = std::ptr::eq(cycle_calls, cycles.last().expect("nonempty"));
            if !wrote && !last_cycle {
                if !args.execute {
                    let (created, _) = replay_requests(&mock, cycle_calls).await?;
                    runner.record_sent_creates(created);
                }
                continue;
            }
            if args.execute {
                exec.exchange_config_mut()
                    .set_markets(runner.markets().values());
                let recent_now = exec.recent_executions(now).to_vec();
                let plan = runner.plan_orders(&cycle, &recent_now).await?;
                for o in &plan.cancels {
                    rs_writes.push(format!("cancel {}", o.id.as_deref().unwrap_or("?")));
                }
                for o in &plan.creates {
                    rs_writes.push(format!("create {:?}", planned_create(o)));
                }
                let report = exec
                    .execute(&plan, now)
                    .await
                    .map_err(|e| anyhow!("executor: {e}"))?;
                runner.record_wave(&cycle, &report);
                if let Some(release) = pb_runner::v9::live::release_after_execute(
                    &plan,
                    &report,
                    runner.max_cancels_per_batch(),
                ) {
                    for o in &release.cancels {
                        rs_writes.push(format!("cancel {}", o.id.as_deref().unwrap_or("?")));
                    }
                    let report = exec
                        .execute(&release, now)
                        .await
                        .map_err(|e| anyhow!("executor: {e}"))?;
                    runner.record_wave(&cycle, &report);
                }
                for c in requested_creates(cycle_calls) {
                    py_writes.push(format!("create {c:?}"));
                }
                for x in requested_cancels(cycle_calls) {
                    py_writes.push(format!("cancel {x}"));
                }
                continue;
            }
            let plan = runner.plan_orders(&cycle, &recent).await?;
            let mut want_c = requested_creates(cycle_calls);
            let mut got_c: Vec<CreateKey> = plan.creates.iter().map(planned_create).collect();
            let mut want_x = requested_cancels(cycle_calls);
            let mut got_x: Vec<String> = plan.cancels.iter().filter_map(|o| o.id.clone()).collect();
            want_c.sort();
            got_c.sort();
            want_x.sort();
            got_x.sort();
            order_cycles += 1;
            if want_c == got_c && want_x == got_x {
                order_same += 1;
            } else {
                order_lines.push(format!(
                    "{now} creates want={want_c:?} got={got_c:?} cancels want={want_x:?} got={got_x:?} deferred={:?}",
                    plan.deferred_orders
                        .iter()
                        .map(|(o, why)| format!("{} {} {}@{} {why}", o.symbol, o.pb_order_type, o.qty, o.price))
                        .collect::<Vec<_>>()
                ));
            }
            for o in plan
                .creates
                .iter()
                .filter(|o| want_c.contains(&planned_create(o)))
            {
                recent.push(RecentExecution {
                    order: o.clone(),
                    timestamp_ms: now,
                    margin_rejected: false,
                });
            }
            recent.retain(|r| r.is_live(now));
            let (created, _) = replay_requests(&mock, cycle_calls).await?;
            runner.record_sent_creates(created);
        }
        if args.execute && (!rs_writes.is_empty() || !py_writes.is_empty()) {
            minutes_cmp += 1;
            if rs_writes == py_writes {
                minutes_same += 1;
            } else {
                minute_lines.push(format!("{now} python={py_writes:?} runner={rs_writes:?}"));
            }
        }
        if !wanted.is_empty() {
            compared += wanted.len();
            let unmatched = matched.iter().filter(|m| !**m).count();
            if unmatched > 0 {
                bad += unmatched;
                for (p, msg) in best_misses.unwrap_or_default() {
                    by_class
                        .entry(path_class(&p))
                        .or_default()
                        .push(format!("{now} {p}: {msg}"));
                }
            }
        }
        steps += 1;
        if now >= last_rec || (args.max_steps > 0 && steps >= args.max_steps) || !mock.advance() {
            break;
        }
    }
    for (class, lines) in &by_class {
        println!("MISMATCH {class}: {}", lines.len());
        let n = if args.verbose { lines.len() } else { 3 };
        for l in lines.iter().take(n) {
            println!("    {l}");
        }
    }
    println!("ORDER PLAN mismatching cycles: {}", order_lines.len());
    let n = if args.verbose { order_lines.len() } else { 5 };
    for l in order_lines.iter().take(n) {
        println!("    {l}");
    }
    println!(
        "steps={steps} compared={compared} values={leaves} ok={} mismatching={bad}",
        compared - bad
    );
    println!("order plans: cycles={order_cycles} same={order_same}");
    if args.execute {
        println!("WRITE minutes differing: {}", minute_lines.len());
        let n = if args.verbose { minute_lines.len() } else { 5 };
        for l in minute_lines.iter().take(n) {
            println!("    {l}");
        }
        println!("executed: minutes with writes={minutes_cmp} same={minutes_same}");
    }
    if bad > 0 {
        std::process::exit(1);
    }
    Ok(())
}
