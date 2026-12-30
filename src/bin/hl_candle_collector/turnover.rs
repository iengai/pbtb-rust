//! The table of each Bybit linear contract's median daily turnover: which
//! recorded rows count, what they are worth and what the table says. Pure, so
//! the rules are tested without a network.
//!
//! `turnover24h` covers the 24 hours before a row, so the first row after a
//! UTC midnight (the midnight row of that day) holds the turnover of the whole
//! UTC day that ended there.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::ops::RangeInclusive;

use anyhow::{Context, Result, ensure};
use flate2::read::MultiGzDecoder;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::days::{DAY_MS, ymd};

/// How many UTC days the median spans.
pub const WINDOW_DAYS: usize = 14;

/// The fewest days a symbol needs for a median, and the fewest midnight rows
/// the table is written from.
pub const MIN_DAYS: usize = 7;

/// How far past midnight a row still counts as the midnight row.
const MIDNIGHT_REACH_MS: i64 = 10 * 60_000;

/// The symbols of one midnight row; `None` where the row lists the symbol
/// without a usable turnover.
pub type MidnightRow = BTreeMap<String, Option<f64>>;

/// Why a run ends in an error. `NewestRowMissing` still leaves a table written.
#[derive(Debug, thiserror::Error)]
pub enum TurnoverError {
    #[error(
        "only {found} of {WINDOW_DAYS} midnight rows found, {MIN_DAYS} needed: no table written"
    )]
    TooFewRows { found: usize, newest_missing: bool },
    #[error("no midnight row of {day}: the table was written without the latest day")]
    NewestRowMissing { day: String },
    #[error("{0:#}")]
    Fault(#[from] anyhow::Error),
}

impl TurnoverError {
    /// Whether the newest midnight row was absent, which a later attempt can
    /// find: the recorder flushes it about ten minutes after midnight.
    pub fn newest_row_missing(&self) -> bool {
        match self {
            Self::TooFewRows { newest_missing, .. } => *newest_missing,
            Self::NewestRowMissing { .. } => true,
            Self::Fault(_) => false,
        }
    }
}

/// The days (since the epoch) whose midnight rows a run at `now_ms` reads,
/// today's included. Each row holds the turnover of the day before it.
pub fn midnight_days(now_ms: i64) -> RangeInclusive<i64> {
    let today = now_ms.div_euclid(DAY_MS);
    today - (WINDOW_DAYS as i64 - 1)..=today
}

/// The midnight row of `day`, from the gzip bytes of the day's first object.
/// An error says why the object holds none.
pub fn midnight_row(gz: &[u8], day: i64) -> Result<MidnightRow> {
    let line: Line = serde_json::from_slice(&first_line(gz)?).context("parse the first line")?;
    ensure!(
        is_midnight(line.t, day),
        "its first row is at {}, outside the ten minutes after midnight",
        line.t
    );
    Ok(line
        .d
        .list
        .into_iter()
        .map(|e| (e.symbol, turnover(&e.turnover24h)))
        .collect())
}

/// The table at `now_ms` from the midnight rows found, keyed by their day.
pub fn table(
    rows: &BTreeMap<i64, MidnightRow>,
    now_ms: i64,
    updated_ms: i64,
) -> Result<TurnoverTable, TurnoverError> {
    let newest = match rows.last_key_value() {
        Some((&day, _)) if rows.len() >= MIN_DAYS => day,
        _ => {
            return Err(TurnoverError::TooFewRows {
                found: rows.len(),
                newest_missing: !rows.contains_key(midnight_days(now_ms).end()),
            });
        }
    };

    let mut values: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for (symbol, value) in rows.values().flatten() {
        values.entry(symbol).or_default().extend(*value);
    }
    Ok(TurnoverTable {
        asof: ymd(newest - 1),
        asof_ms: newest * DAY_MS,
        updated_ms,
        window_days: WINDOW_DAYS,
        min_days: MIN_DAYS,
        symbols: values
            .into_iter()
            .map(|(symbol, values)| (symbol.to_string(), SymbolTurnover::of(values)))
            .collect(),
    })
}

/// The stored object. Its field names are the stored format documented in
/// `docs/data-model.md` § S3 (market data).
#[derive(Debug, Serialize)]
pub struct TurnoverTable {
    /// The last UTC day whose turnover is in the table.
    pub asof: String,
    /// The end of day `asof`.
    pub asof_ms: i64,
    pub updated_ms: i64,
    pub window_days: usize,
    pub min_days: usize,
    pub symbols: BTreeMap<String, SymbolTurnover>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct SymbolTurnover {
    /// Median daily turnover; `None` under `MIN_DAYS` values.
    pub t14: Option<f64>,
    /// How many days of the window have a value.
    pub days: usize,
}

impl SymbolTurnover {
    fn of(values: Vec<f64>) -> Self {
        let days = values.len();
        Self {
            t14: (days >= MIN_DAYS).then(|| median(values)).flatten(),
            days,
        }
    }
}

/// One recorded line, reduced to the fields the table needs.
#[derive(Deserialize)]
struct Line {
    t: i64,
    d: Tickers,
}

#[derive(Deserialize)]
struct Tickers {
    list: Vec<Ticker>,
}

#[derive(Deserialize)]
struct Ticker {
    symbol: String,
    /// Any JSON value, so one malformed entry costs its own day only and not
    /// the whole row.
    #[serde(default)]
    turnover24h: Value,
}

/// The first line of a gzip file, decoding no further than its buffer needs.
fn first_line(gz: &[u8]) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    BufReader::new(MultiGzDecoder::new(gz))
        .read_until(b'\n', &mut line)
        .context("decode the first line")?;
    Ok(line)
}

fn is_midnight(t_ms: i64, day: i64) -> bool {
    let midnight = day * DAY_MS;
    (midnight..midnight + MIDNIGHT_REACH_MS).contains(&t_ms)
}

/// A turnover as Bybit serves it, a decimal string; `None` for anything that
/// is not a finite amount of at least zero.
fn turnover(value: &Value) -> Option<f64> {
    let v: f64 = value.as_str()?.parse().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v)
}

/// The middle value, or the mean of the two middle ones; `None` when empty.
fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    let upper = *values.get(mid)?;
    if values.len() % 2 == 1 {
        return Some(upper);
    }
    Some((values[mid - 1] + upper) / 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use serde_json::json;
    use std::io::Write;

    /// 2026-12-30.
    const TODAY: i64 = 20_817;
    const NOW: i64 = TODAY * DAY_MS + 15 * 60_000;

    fn gz(text: &str) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(text.as_bytes()).unwrap();
        enc.finish().unwrap()
    }

    fn entries(list: &[(&str, Option<f64>)]) -> MidnightRow {
        list.iter().map(|(s, v)| (s.to_string(), *v)).collect()
    }

    /// `n` rows ending at `last`, listing `AUSDT` at 1, 2, 3, …
    fn rows(last: i64, n: i64) -> BTreeMap<i64, MidnightRow> {
        (1..=n)
            .map(|i| (last - n + i, entries(&[("AUSDT", Some(i as f64))])))
            .collect()
    }

    #[test]
    fn a_run_reads_fourteen_midnights_ending_today() {
        assert_eq!(ymd(TODAY), "2026-12-30");
        let days = midnight_days(NOW);
        assert_eq!(days.clone().count(), WINDOW_DAYS);
        assert_eq!(ymd(*days.start()), "2026-12-17");
        assert_eq!(*days.end(), TODAY);
        assert_eq!(midnight_days(TODAY * DAY_MS), days);
        assert_eq!(*midnight_days(TODAY * DAY_MS - 1).end(), TODAY - 1);
    }

    #[test]
    fn a_midnight_row_is_within_ten_minutes_after_midnight() {
        let midnight = TODAY * DAY_MS;
        assert!(is_midnight(midnight, TODAY));
        assert!(is_midnight(midnight + 3_000, TODAY));
        assert!(is_midnight(midnight + 599_999, TODAY));
        assert!(!is_midnight(midnight + 600_000, TODAY));
        assert!(!is_midnight(midnight - 1, TODAY));
    }

    #[test]
    fn a_turnover_is_a_finite_decimal_string_of_at_least_zero() {
        assert_eq!(turnover(&json!("12.5")), Some(12.5));
        assert_eq!(turnover(&json!("0")), Some(0.0));
        for bad in [
            json!(""),
            json!("abc"),
            json!("NaN"),
            json!("inf"),
            json!("-1"),
            Value::Null,
        ] {
            assert_eq!(turnover(&bad), None, "{bad}");
        }
    }

    #[test]
    fn a_row_keeps_every_symbol_and_reads_only_the_first_line() {
        let first = json!({"t": TODAY * DAY_MS + 3_000, "d": {"category": "linear", "list": [
            {"symbol": "AUSDT", "lastPrice": "1", "turnover24h": "10.5"},
            {"symbol": "BPERP", "turnover24h": ""},
            {"symbol": "CUSDT-25JUN27"},
        ]}});
        let row = midnight_row(&gz(&format!("{first}\nnot json\n")), TODAY).unwrap();
        assert_eq!(
            row,
            entries(&[
                ("AUSDT", Some(10.5)),
                ("BPERP", None),
                ("CUSDT-25JUN27", None)
            ])
        );
    }

    #[test]
    fn an_object_without_a_midnight_row_says_why() {
        let late = json!({"t": TODAY * DAY_MS + 600_000, "d": {"list": []}});
        let err = midnight_row(&gz(&late.to_string()), TODAY).unwrap_err();
        assert!(err.to_string().contains("outside"), "{err:#}");
        assert!(midnight_row(&gz(""), TODAY).is_err());
        assert!(midnight_row(b"not gzip", TODAY).is_err());
    }

    #[test]
    fn the_first_line_is_found_across_gzip_members() {
        assert_eq!(first_line(&gz("one\ntwo\nthree\n")).unwrap(), b"one\n");
        let members = [gz("on"), gz("e\ntwo\n")].concat();
        assert_eq!(first_line(&members).unwrap(), b"one\n");
    }

    #[test]
    fn the_median_of_an_even_count_is_the_mean_of_the_middle_two() {
        assert_eq!(median(vec![9.0, 1.0, 4.0]), Some(4.0));
        assert_eq!(median(vec![9.0, 1.0, 4.0, 2.0]), Some(3.0));
        assert_eq!(median(vec![]), None);
    }

    #[test]
    fn a_symbol_needs_seven_days_for_a_median() {
        let mut rows = rows(TODAY, 14);
        for (i, day) in (TODAY - 6..=TODAY).enumerate() {
            let row = rows.get_mut(&day).unwrap();
            row.insert("SEVENUSDT".into(), Some(i as f64));
            row.insert("SIXUSDT".into(), (i > 0).then_some(5.0));
        }
        rows.get_mut(&TODAY)
            .unwrap()
            .insert("NONEUSDT".into(), None);

        let symbols = table(&rows, NOW, NOW).unwrap().symbols;
        let of = |t14, days| SymbolTurnover { t14, days };
        assert_eq!(symbols["AUSDT"], of(Some(7.5), 14));
        assert_eq!(symbols["SEVENUSDT"], of(Some(3.0), 7));
        assert_eq!(symbols["SIXUSDT"], of(None, 6));
        assert_eq!(symbols["NONEUSDT"], of(None, 0));
    }

    #[test]
    fn asof_is_the_day_before_the_newest_row_found() {
        let full = table(&rows(TODAY, 14), NOW, NOW).unwrap();
        assert_eq!(full.asof, "2026-12-29");
        assert_eq!(full.asof_ms, TODAY * DAY_MS);

        let late = table(&rows(TODAY - 1, 13), NOW, NOW).unwrap();
        assert_eq!(late.asof, "2026-12-28");
        assert_eq!(late.asof_ms, (TODAY - 1) * DAY_MS);
    }

    #[test]
    fn fewer_than_seven_rows_make_no_table() {
        assert!(table(&rows(TODAY, 7), NOW, NOW).is_ok());

        let err = table(&rows(TODAY, 6), NOW, NOW).unwrap_err();
        assert!(err.to_string().contains("only 6 of 14"), "{err}");
        assert!(!err.newest_row_missing());

        let err = table(&rows(TODAY - 1, 6), NOW, NOW).unwrap_err();
        assert!(err.newest_row_missing());
        assert!(table(&BTreeMap::new(), NOW, NOW).is_err());
    }

    #[test]
    fn the_table_serializes_under_its_documented_names() {
        let mut rows = rows(TODAY, 14);
        rows.get_mut(&TODAY)
            .unwrap()
            .insert("NEWUSDT".into(), Some(2.0));
        let table = table(&rows, NOW, NOW + 5).unwrap();
        assert_eq!(
            serde_json::to_string(&table).unwrap(),
            format!(
                "{{\"asof\":\"2026-12-29\",\"asof_ms\":1798588800000,\"updated_ms\":{},\
                 \"window_days\":14,\"min_days\":7,\"symbols\":{{\
                 \"AUSDT\":{{\"t14\":7.5,\"days\":14}},\
                 \"NEWUSDT\":{{\"t14\":null,\"days\":1}}}}}}",
                NOW + 5
            )
        );
    }
}
