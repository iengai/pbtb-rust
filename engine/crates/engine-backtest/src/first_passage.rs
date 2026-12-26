//! One fp1 run record (`docs/FIRST_PASSAGE.md` 4.1) from a backtest: one
//! start, one seed, a horizon clipped at the end of the data.

use blake2::Blake2bVar;
use blake2::digest::{Update, VariableOutput};
use engine_core::domain::market::{DAY_MS, MINUTE_MS, Ms};
use engine_core::domain::strategy::StrategyConfig;
use engine_core::ports::{Fill, IntrabarSource};
use engine_core::usecase::first_passage::COLUMNS;

use crate::{BacktestData, BacktestError, Report, SimParams, run_with};

/// Half the width of the first-leg jitter (3.9).
pub const JITTER_HALF_WIDTH: f64 = 5e-4;

/// The days whose close equity a record holds (`eq_d<N>`).
const SNAPSHOT_DAYS: [i64; 5] = [30, 60, 90, 180, 365];

/// The 8-byte BLAKE2b digest of `bytes` (Python's
/// `blake2b(bytes, digest_size=8)`), big-endian.
pub fn blake2b8(bytes: &[u8]) -> u64 {
    let mut h = Blake2bVar::new(8).expect("8 is a valid BLAKE2b size");
    h.update(bytes);
    let mut out = [0u8; 8];
    h.finalize_variable(&mut out)
        .expect("buffer has the digest size");
    u64::from_be_bytes(out)
}

/// The relative change of the first leg's fill price for `seed` (3.9): 0
/// for seed 0, else uniform in ±5 bp from `"{seed}|{symbol}|{key_ms}"`.
pub fn jitter(seed: u64, symbol: &str, key_ms: Ms) -> f64 {
    if seed == 0 {
        return 0.0;
    }
    let u = blake2b8(format!("{seed}|{symbol}|{key_ms}").as_bytes()) as f64 / 2f64.powi(64);
    (2.0 * u - 1.0) * JITTER_HALF_WIDTH
}

/// One run's cells in [`header`] order, and what its meta sums.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub cells: Vec<String>,
    pub runup_checks_without_minutes: u64,
    pub take_profits_after_refused_adds: u64,
    pub fills: Vec<Fill>,
}

/// What a runs file says about every run of it.
#[derive(Clone, Debug)]
pub struct RunLabels {
    pub variant: String,
    pub config_id: String,
    pub coins: String,
    pub sample: String,
    pub horizon_max_days: i64,
    /// The end of the data: no run goes past it.
    pub data_end_ms: Ms,
}

/// The header of a runs file whose horizon is `horizon_max_days`:
/// `eq_d365` only when the horizon reaches it.
pub fn header(horizon_max_days: i64) -> Vec<&'static str> {
    COLUMNS
        .iter()
        .copied()
        .filter(|c| *c != "eq_d365" || horizon_max_days >= 365)
        .chain(["provisional"])
        .collect()
}

/// Runs `cfg` from `start_ms` for `labels.horizon_max_days` (or to the end
/// of the data) with `base`'s simulation parameters and `seed`'s jitter,
/// and returns its record. `base` must set `max_leverage` (3.7).
pub fn run_record(
    cfg: &StrategyConfig,
    data: &BacktestData,
    base: &SimParams,
    labels: &RunLabels,
    start_ms: Ms,
    seed: u64,
    intrabar: Option<&dyn IntrabarSource>,
) -> Result<Record, BacktestError> {
    let Some(leverage) = base.max_leverage else {
        return Err(BacktestError::NoLeverage);
    };
    let horizon_end = start_ms + labels.horizon_max_days * DAY_MS;
    let end = horizon_end.min(labels.data_end_ms);
    let p = SimParams {
        start_ms,
        end_ms: end,
        jitter_seed: seed,
        ..base.clone()
    };
    let r = run_with(cfg, data, &p, intrabar)?;
    let ms = |t: Option<Ms>| t.map_or(String::new(), |t| t.to_string());
    let (end_ms, end_reason) = match r.liquidated_at {
        Some(t) => (t, "liquidated"),
        None => (
            r.equity.last().map_or(start_ms, |e| e.0) - MINUTE_MS,
            if end == horizon_end {
                "horizon"
            } else {
                "data_end"
            },
        ),
    };
    let mut cells: Vec<(&str, String)> = vec![
        ("schema", "fp1".into()),
        ("variant", labels.variant.clone()),
        ("config_id", labels.config_id.clone()),
        ("coins", labels.coins.clone()),
        ("sample", labels.sample.clone()),
        ("leverage", leverage.to_string()),
        ("start_ms", start_ms.to_string()),
        ("seed", seed.to_string()),
        ("end_ms", end_ms.to_string()),
        ("end_reason", end_reason.into()),
        ("t_150_ms", ms(r.t_150)),
        ("t_200_ms", ms(r.t_200)),
        ("t_300_ms", ms(r.t_300)),
        ("t_ruin_ms", ms(r.t_ruin)),
        ("t_liq_ms", ms(r.liquidated_at)),
    ];
    for n in SNAPSHOT_DAYS {
        let day = start_ms + n * DAY_MS;
        let cell = snapshot(&r, day, n <= labels.horizon_max_days);
        cells.push((snapshot_column(n), cell));
    }
    let k = r.killer.as_ref();
    cells.extend([
        (
            "min_eq_pre200",
            r.min_eq_pre200.map_or(String::new(), |v| v.to_string()),
        ),
        ("entries", r.positions_opened.to_string()),
        ("adds", r.adds.to_string()),
        ("closes", r.positions_closed.to_string()),
        ("stops", r.stops.to_string()),
        ("time_exits", r.time_exits.to_string()),
        ("stale_closes", r.stale_closes.to_string()),
        ("refused_margin", r.margin_rejects.to_string()),
        ("skipped_min_qty", r.skipped_min_qty.to_string()),
        ("fees_paid", r.fees.to_string()),
        ("funding_paid", r.funding.to_string()),
        ("killer", k.map_or(String::new(), |k| k.symbol.clone())),
        (
            "killer_entry_ms",
            k.map_or(String::new(), |k| k.entry_ms.to_string()),
        ),
        (
            "killer_loss",
            k.map_or(String::new(), |k| k.loss.to_string()),
        ),
        ("held_hours", r.held_hours.to_string()),
        ("hourly_hours", r.hourly_hours.to_string()),
        ("gap_hours", r.gap_hours.to_string()),
        ("no_funding_positions", r.no_funding_positions.to_string()),
        ("dropped_triggers", r.dropped_triggers.to_string()),
        (
            "provisional",
            u8::from(r.hourly_hours > 0 || r.gap_hours > 0 || r.dropped_triggers > 0).to_string(),
        ),
    ]);
    let cells = header(labels.horizon_max_days)
        .iter()
        .map(|c| {
            cells
                .iter()
                .find(|(k, _)| k == c)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        })
        .collect();
    Ok(Record {
        cells,
        runup_checks_without_minutes: r.runup_checks_without_minutes,
        take_profits_after_refused_adds: r.take_profits_after_refused_adds,
        fills: r.fills,
    })
}

fn snapshot_column(n: i64) -> &'static str {
    match n {
        30 => "eq_d30",
        60 => "eq_d60",
        90 => "eq_d90",
        180 => "eq_d180",
        _ => "eq_d365",
    }
}

/// Close equity of the last minute before `day`: 0 once liquidated, empty
/// when the run ended first or `day` is past the horizon.
fn snapshot(r: &Report, day: Ms, in_horizon: bool) -> String {
    if !in_horizon {
        return String::new();
    }
    if r.liquidated_at.is_some_and(|t| t < day) {
        return "0".into();
    }
    r.equity
        .iter()
        .find(|e| e.0 == day)
        .map_or(String::new(), |e| e.1.to_string())
}

/// A CSV cell: quoted when it holds a comma, quote or line break.
pub fn csv_cell(v: &str) -> String {
    if v.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else {
        v.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_matches_the_python_reference() {
        // hashlib.blake2b(b"1|ENAUSDT|1704067200000", digest_size=8)
        assert_eq!(blake2b8(b"1|ENAUSDT|1704067200000"), 0x6e18ea1d2c824ac2);
        let e = jitter(1, "ENAUSDT", 1704067200000);
        assert!((e - -6.993233478305322e-05).abs() < 1e-18, "{e}");
        let e = jitter(7, "BTCUSDT", 1719792000000);
        assert!((e - 0.0003054869205884716).abs() < 1e-18, "{e}");
        assert_eq!(jitter(0, "BTCUSDT", 1719792000000), 0.0);
    }

    #[test]
    fn header_has_eq_d365_only_for_a_year_long_horizon() {
        assert!(!header(180).contains(&"eq_d365"));
        assert!(header(365).contains(&"eq_d365"));
        assert_eq!(header(180).last(), Some(&"provisional"));
    }
}
