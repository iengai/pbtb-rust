//! Helpers that turn command-line inputs into data: times and bars.

use std::collections::BTreeMap;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use engine_core::domain::market::{Candle, DAY_MS, Instrument, Ms};
use engine_core::ports::HourlySource;

/// Wall-clock time.
pub fn now_ms() -> Ms {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as Ms)
}

/// `now`, epoch ms, or `YYYY-MM-DD` at 00:00 UTC.
pub fn parse_time(s: &str) -> Result<Ms> {
    if s == "now" {
        return Ok(now_ms());
    }
    if let Ok(ms) = s.parse::<Ms>() {
        return Ok(ms);
    }
    let p: Vec<i64> = s
        .split('-')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .with_context(|| format!("bad date {s}"))?;
    let [y, m, d] = p[..] else {
        bail!("bad date {s}")
    };
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let month_days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if !(1..=12).contains(&m) || !(1..=month_days[(m - 1) as usize]).contains(&d) {
        bail!("bad date {s}");
    }
    Ok(days_from_civil(y, m, d) * DAY_MS)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Every symbol's bars in `[lo, end)`, read on a few threads.
pub fn load_bars(
    src: &dyn HourlySource,
    instruments: &[Instrument],
    lo: Ms,
    end: Ms,
) -> Result<BTreeMap<String, Vec<Candle>>> {
    let workers = thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(1, 8);
    let chunks: Vec<&[Instrument]> = instruments
        .chunks(instruments.len().div_ceil(workers).max(1))
        .collect();
    type Part = Result<Vec<(String, Vec<Candle>)>>;
    let parts: Vec<Part> = thread::scope(|s| {
        let hs: Vec<_> = chunks
            .into_iter()
            .map(|c| {
                s.spawn(move || {
                    let mut out = Vec::new();
                    for i in c {
                        let mut b = src.bars(&i.symbol)?;
                        b.retain(|x| x.ts >= lo && x.ts < end);
                        if !b.is_empty() {
                            out.push((i.symbol.clone(), b));
                        }
                    }
                    Ok(out)
                })
            })
            .collect();
        hs.into_iter()
            .map(|h| h.join().expect("loader thread"))
            .collect()
    });
    let mut bars = BTreeMap::new();
    for p in parts {
        bars.extend(p?);
    }
    Ok(bars)
}
