//! `pbtb-lab`: factor-research tools over the engine's 1h store.
//!
//! `labels` writes the TM-lite label panel (spec: the factor lab's
//! `specs/tm_lite_v1.md`) with the tradable-pool rank, the bear-day flag and
//! the research split of every coin-day.

mod calendar;
mod panel;
mod tm;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use engine_data::{InstrumentMeta, NpyDir};
use rayon::prelude::*;
use serde_json::{Value, json};

use crate::panel::{DAY_MS, Series};

#[derive(Parser)]
#[command(name = "pbtb-lab", about = "Factor-research tools")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Write the TM-lite label panel.
    Labels {
        /// The 1h store (`<SYMBOL>.npy`).
        #[arg(long)]
        store: PathBuf,
        #[arg(long)]
        instruments: PathBuf,
        /// passivbot v9 config whose `bot.long` is labelled.
        #[arg(long)]
        config: PathBuf,
        /// Scale from the 1h short-span log range to the 1m log range.
        #[arg(long, default_value_t = 0.16)]
        kappa: f64,
        /// `date,close` CSV of BTC daily closes before the store starts, so
        /// the 200-day SMA is warm from the first day.
        #[arg(long)]
        btc_warmup: Option<PathBuf>,
        #[arg(long, default_value = "2021-11-01")]
        start: String,
        /// Last start day; default: the last day with a full horizon.
        #[arg(long)]
        end: Option<String>,
        /// Only these symbols (comma separated), for checks.
        #[arg(long)]
        symbols: Option<String>,
        #[arg(long)]
        out: PathBuf,
    },
}

fn parse_day(s: &str) -> Result<i64> {
    let p: Vec<i64> = s
        .split('-')
        .map(|x| x.parse::<i64>())
        .collect::<Result<_, _>>()
        .with_context(|| format!("bad date {s}"))?;
    if p.len() != 3 {
        bail!("bad date {s}");
    }
    let (y, m, d) = (p[0], p[1], p[2]);
    // Civil date to days since 1970-01-01 (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Ok((era * 146_097 + doe - 719_468) * DAY_MS)
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Labels {
            store,
            instruments,
            config,
            kappa,
            btc_warmup,
            start,
            end,
            symbols,
            out,
        } => labels(
            store,
            instruments,
            config,
            kappa,
            btc_warmup,
            &start,
            end.as_deref(),
            symbols,
            out,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn labels(
    store: PathBuf,
    instruments: PathBuf,
    config: PathBuf,
    kappa: f64,
    btc_warmup: Option<PathBuf>,
    start: &str,
    end: Option<&str>,
    symbols: Option<String>,
    out: PathBuf,
) -> Result<()> {
    let t0 = Instant::now();
    let cfg_text = fs::read_to_string(&config)?;
    let cfg: Value = serde_json::from_str(&cfg_text)?;
    let params = tm::Params::from_v9_config(&cfg, kappa)?;
    let meta = InstrumentMeta::load(&instruments)?;
    let dir = NpyDir::new(&store, meta.clone());
    let stored = dir.stored()?;
    let mut syms: Vec<String> = meta
        .usdt_perps()
        .into_iter()
        .filter(|s| stored.contains(s))
        .collect();
    if let Some(only) = &symbols {
        let only: Vec<&str> = only.split(',').collect();
        syms.retain(|s| only.contains(&s.as_str()));
    }
    let series: Vec<Series> = syms
        .par_iter()
        .map(|s| -> Result<Series> {
            let rows = dir.rows(s)?;
            Ok(Series::from_rows(
                s,
                &rows,
                meta.launch_ms(s),
                meta.delivery_ms(s),
            ))
        })
        .collect::<Result<_>>()?;
    eprintln!(
        "loaded {} series in {:.1}s",
        series.len(),
        t0.elapsed().as_secs_f64()
    );

    let last_ts = series
        .iter()
        .filter_map(|s| s.ts.last().copied())
        .max()
        .context("no data")?;
    let first_day = parse_day(start)?;
    let last_day = match end {
        Some(e) => parse_day(e)?,
        None => (last_ts + 3_600_000).div_euclid(DAY_MS) * DAY_MS - 7 * DAY_MS,
    };

    let bear = bear_calendar(&dir, btc_warmup.as_ref())?;
    let rows = panel::build(&series, &params, first_day, last_day);
    let ranks = panel::pool_ranks(&rows);
    eprintln!("{} rows in {:.1}s", rows.len(), t0.elapsed().as_secs_f64());
    let counts = panel::write(&out, &rows, &ranks, &bear)?;

    let n_bear = bear.values().filter(|&&b| b).count();
    let meta_out = json!({
        "spec": "tm_lite_v1",
        "config": config.display().to_string(),
        "config_fnv64": fnv(&cfg_text),
        "kappa": kappa,
        "w": params.w,
        "maker_fee": params.maker_fee,
        "taker_fee": params.taker_fee,
        "horizon_bars": panel::HORIZON,
        "pool_size": panel::POOL_SIZE,
        "first_day": start,
        "last_day_ms": last_day,
        "symbols": series.len(),
        "rows_per_year": counts,
        "bear_days": n_bear,
        "calendar_days": bear.len(),
        "code_version": env!("CARGO_PKG_VERSION"),
    });
    fs::write(
        out.join("meta.json"),
        serde_json::to_string_pretty(&meta_out)?,
    )?;
    println!("{}", serde_json::to_string_pretty(&meta_out)?);
    Ok(())
}

/// BTC daily closes: the store's BTCUSDT (close of the 23:00 bar), with the
/// warm-up CSV filling days before it.
fn bear_calendar(dir: &NpyDir, warmup: Option<&PathBuf>) -> Result<BTreeMap<i64, bool>> {
    let mut closes: BTreeMap<i64, f64> = BTreeMap::new();
    if let Some(p) = warmup {
        for line in fs::read_to_string(p)?.lines().skip(1) {
            let mut it = line.split(',');
            if let (Some(d), Some(c)) = (it.next(), it.next()) {
                closes.insert(parse_day(d.trim())?, c.trim().parse()?);
            }
        }
    }
    for r in dir.rows("BTCUSDT")? {
        let ts = r[0] as i64;
        if ts.rem_euclid(DAY_MS) == 23 * 3_600_000 {
            closes.insert(ts - 23 * 3_600_000, r[4]);
        }
    }
    Ok(calendar::bear_days(&closes))
}

fn fnv(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(parse_day("1970-01-01").unwrap(), 0);
        assert_eq!(parse_day("2024-07-01").unwrap(), 1_719_792_000_000);
        assert_eq!(parse_day("2026-12-16").unwrap(), 1_797_379_200_000);
    }
}
