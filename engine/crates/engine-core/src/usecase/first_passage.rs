//! First-passage scoring (`docs/FIRST_PASSAGE.md`): per-run facts in,
//! classes, shares, intervals and comparisons out. This is the only
//! implementation of the class rules.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::Value;

use crate::domain::market::{Candle, DAY_MS, Ms};

/// The record schema this module reads.
pub const SCHEMA: &str = "fp1";
/// Days at which a run's equity is recorded, the horizons a class can be
/// read for.
pub const SNAPSHOT_DAYS: [u32; 5] = [30, 60, 90, 180, 365];
/// Resamples behind every interval.
pub const RESAMPLES: usize = 20_000;
const WEEK_MS: Ms = 7 * DAY_MS;

/// The columns of section 4.1 apart from `provisional` and `data_end_ms`.
/// One absent from a file's header counts as named under
/// `missing_columns` (`eq_d365`: see `Source::parse`), except the required
/// ones, whose absence is an error.
pub const COLUMNS: [&str; 39] = [
    "schema",
    "variant",
    "config_id",
    "coins",
    "sample",
    "leverage",
    "start_ms",
    "seed",
    "end_ms",
    "end_reason",
    "t_150_ms",
    "t_200_ms",
    "t_300_ms",
    "t_ruin_ms",
    "t_liq_ms",
    "eq_d30",
    "eq_d60",
    "eq_d90",
    "eq_d180",
    "eq_d365",
    "min_eq_pre200",
    "entries",
    "adds",
    "closes",
    "stops",
    "time_exits",
    "stale_closes",
    "refused_margin",
    "skipped_min_qty",
    "fees_paid",
    "funding_paid",
    "killer",
    "killer_entry_ms",
    "killer_loss",
    "held_hours",
    "hourly_hours",
    "gap_hours",
    "no_funding_positions",
    "dropped_triggers",
];
/// Text columns of 4.1; every other column holds numbers.
const TEXT_COLUMNS: [&str; 7] = [
    "schema",
    "variant",
    "config_id",
    "coins",
    "sample",
    "end_reason",
    "killer",
];
/// Columns every row fills; `missing_columns` cannot name them.
const REQUIRED_COLUMNS: [&str; 6] = [
    "schema",
    "config_id",
    "coins",
    "start_ms",
    "seed",
    "provisional",
];
/// Columns of 4.1 outside `COLUMNS`, which `missing_columns` may also name.
const OPTIONAL_COLUMNS: [&str; 2] = ["provisional", "data_end_ms"];
/// The meta keys of the pooling guard (section 7).
const GUARD_KEYS: [&str; 8] = [
    "capital",
    "checks",
    "maintenance_margin",
    "fees",
    "funding",
    "slippage",
    "margin_refusal",
    "jitter",
];

/// One row of `runs.csv`: the facts of one simulated account.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Run {
    pub variant: String,
    pub config_id: String,
    pub coins: String,
    pub sample: String,
    pub leverage: Option<f64>,
    pub start_ms: Ms,
    pub seed: u64,
    pub end_ms: Option<Ms>,
    pub end_reason: String,
    pub t_150_ms: Option<Ms>,
    pub t_200_ms: Option<Ms>,
    pub t_300_ms: Option<Ms>,
    pub t_ruin_ms: Option<Ms>,
    pub t_liq_ms: Option<Ms>,
    /// Close equity before day N, by N.
    pub eq: BTreeMap<u32, f64>,
    pub min_eq_pre200: Option<f64>,
    pub entries: Option<u64>,
    pub killer: Option<String>,
    pub killer_entry_ms: Option<Ms>,
    pub killer_loss: Option<f64>,
    pub held_hours: Option<u64>,
    pub hourly_hours: Option<u64>,
    pub provisional: bool,
    /// The run's own end of data, where it differs within a file.
    pub data_end_ms: Option<Ms>,
}

/// What a records file says about how its runs were simulated.
#[derive(Clone, Debug, PartialEq)]
pub struct Meta {
    pub raw: Value,
    pub capital: f64,
    /// The days the runs were simulated for; a longer horizon is not
    /// reported (section 5).
    pub horizon_max_days: u32,
    pub data_end_ms: Ms,
    /// Columns the producer could not fill (`missing_columns`) or the runs
    /// header lacks.
    pub missing: BTreeSet<String>,
}

impl Meta {
    pub fn parse(text: &str) -> Result<Meta, String> {
        let raw: Value = serde_json::from_str(text).map_err(|e| format!("meta: {e}"))?;
        if raw["schema"] != SCHEMA {
            return Err(format!("meta: schema is not {SCHEMA}"));
        }
        let capital = raw["capital"]
            .as_f64()
            .filter(|c| *c > 0.0)
            .ok_or("meta: capital missing")?;
        let horizon_max_days = raw["horizon_max_days"]
            .as_f64()
            .filter(|d| *d > 0.0 && d.fract() == 0.0)
            .ok_or("meta: horizon_max_days missing")? as u32;
        let data_end_ms = raw["data"]["end_ms"]
            .as_i64()
            .ok_or("meta: data.end_ms missing")?;
        let mut missing = BTreeSet::new();
        match &raw["missing_columns"] {
            Value::Null => {}
            Value::Array(names) => {
                for n in names {
                    let name = n
                        .as_str()
                        .filter(|s| COLUMNS.contains(s) || OPTIONAL_COLUMNS.contains(s))
                        .filter(|s| !REQUIRED_COLUMNS.contains(s))
                        .ok_or_else(|| {
                            format!("meta: missing_columns names {n}, not an optional column")
                        })?;
                    missing.insert(name.to_string());
                }
            }
            other => return Err(format!("meta: missing_columns is {other}, not a list")),
        }
        Ok(Meta {
            raw,
            capital,
            horizon_max_days,
            data_end_ms,
            missing,
        })
    }

    /// The keys two files must agree on to share a table (section 7).
    /// `timed_entry = n/a` counts as `after_test`; the jitter of a file
    /// without seeds >= 1 (`seeded`) counts as the jitter of 3.9.
    pub fn pool_key(&self, seeded: bool) -> String {
        let r = &self.raw;
        let mm = &r["maintenance_margin"];
        let mut checks = r["checks"].clone();
        if checks["timed_entry"] == "n/a" {
            checks["timed_entry"] = Value::from("after_test");
        }
        let key = canon(&serde_json::json!([
            r["capital"],
            checks,
            mm["kind"],
            mm["rate"],
            mm["fallback_rate"],
            mm["rates"],
            r["fees"],
            r["funding"],
            r["slippage"],
            r["margin_refusal"],
        ]))
        .to_string();
        let jitter = if seeded {
            canon(&r["jitter"])
        } else {
            canon(&serde_json::json!({
                "kind": "first_leg_price", "half_width": 0.0005, "hash": "blake2b-8"
            }))
        };
        format!("{key}|{jitter}")
    }

    /// Footnotes: undeclared guard keys, non-conforming values, nonzero
    /// slippage, fallback-rate symbols, missing columns, then the file's
    /// notes. `seeded`: the
    /// file has seeds >= 1.
    pub fn footnotes(&self, seeded: bool) -> Vec<String> {
        let r = &self.raw;
        let mut out: Vec<String> = GUARD_KEYS
            .iter()
            .filter(|k| r[**k].is_null())
            .map(|k| format!("{k} not declared"))
            .collect();
        let mut want = |path: &str, v: &Value, ok: &str| {
            // An undeclared top-level key has its own footnote.
            let top = path.split('.').next().unwrap_or(path);
            if r[top].is_null() {
                return;
            }
            if v.as_str() != Some(ok) {
                out.push(format!("{path} = {v}"));
            }
        };
        want("checks.equity", &r["checks"]["equity"], "1m_close");
        want(
            "checks.liquidation",
            &r["checks"]["liquidation"],
            "1m_extreme",
        );
        want("checks.intrabar", &r["checks"]["intrabar"], "adverse_first");
        if r["checks"]["timed_entry"] != "n/a" {
            want(
                "checks.timed_entry",
                &r["checks"]["timed_entry"],
                "after_test",
            );
        }
        want(
            "maintenance_margin.kind",
            &r["maintenance_margin"]["kind"],
            "tiers",
        );
        want("funding", &r["funding"], "history");
        want("margin_refusal", &r["margin_refusal"], "notional_cap");
        if seeded {
            want("jitter.kind", &r["jitter"]["kind"], "first_leg_price");
        }
        if r["maintenance_margin"]["kind"] == "single_tier"
            && r["maintenance_margin"]["rates"].is_null()
        {
            out.push("maintenance_margin.rates not declared".into());
        }
        if r["maintenance_margin"]["kind"] == "flat" {
            out.push(format!("flat rate {}", r["maintenance_margin"]["rate"]));
        }
        if r["slippage"].as_f64().is_some_and(|s| s != 0.0) {
            out.push(format!("slippage = {}", r["slippage"]));
        }
        let fallback = self.fallback_symbols();
        if !fallback.is_empty() {
            let names: Vec<&str> = fallback.iter().map(String::as_str).collect();
            let rate = &r["maintenance_margin"]["fallback_rate"];
            out.push(format!("flat rate {rate} for {}", names.join(", ")));
        }
        if !self.missing.is_empty() {
            let names: Vec<&str> = self.missing.iter().map(String::as_str).collect();
            out.push(format!("missing columns: {}", names.join(", ")));
        }
        for n in r["notes"].as_array().into_iter().flatten() {
            out.push(n.as_str().map_or_else(|| n.to_string(), str::to_string));
        }
        out
    }

    pub fn fallback_symbols(&self) -> BTreeSet<String> {
        self.raw["maintenance_margin"]["fallback_symbols"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(str::to_string))
            .collect()
    }
}

/// `v` with every number as a float, so that 100 and 100.0 compare equal,
/// and without `null` members, which equal absent keys.
fn canon(v: &Value) -> Value {
    match v {
        Value::Number(n) => n.as_f64().map_or(Value::Null, Value::from),
        Value::Array(a) => Value::Array(a.iter().map(canon).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k.clone(), canon(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn opt<T: std::str::FromStr>(cell: &str) -> Result<Option<T>, String> {
    let c = cell.trim();
    if c.is_empty() {
        return Ok(None);
    }
    c.parse().map(Some).map_err(|_| format!("bad value {c:?}"))
}

/// A float cell; `nan` and `inf` are errors.
fn num(cell: &str) -> Result<Option<f64>, String> {
    match opt::<f64>(cell)? {
        Some(v) if !v.is_finite() => Err(format!("not a finite number: {}", cell.trim())),
        v => Ok(v),
    }
}

/// Integer cells written as `123` or `123.0`.
fn opt_int(cell: &str) -> Result<Option<i64>, String> {
    match opt::<f64>(cell)? {
        Some(v) if v.fract() == 0.0 && v.is_finite() => Ok(Some(v as i64)),
        Some(v) => Err(format!("not a whole number: {v}")),
        None => Ok(None),
    }
}

/// Splits one CSV line. Fields may be quoted; a quote inside a quoted field
/// is doubled.
fn split_csv(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// Parses `runs.csv` text, and names the columns of 4.1 its header lacks.
/// Columns outside 4.1 are ignored.
pub fn parse_runs(text: &str) -> Result<(Vec<Run>, BTreeSet<String>), String> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header = split_csv(
        lines
            .next()
            .ok_or("runs: empty file")?
            .trim_start_matches('\u{feff}'),
    );
    let mut col: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, h) in header.iter().enumerate() {
        if col.insert(h.trim(), i).is_some() {
            return Err(format!("runs: column {} named twice", h.trim()));
        }
    }
    for need in REQUIRED_COLUMNS {
        if !col.contains_key(need) {
            return Err(format!("runs: column {need} missing"));
        }
    }
    let absent = COLUMNS
        .iter()
        .filter(|k| !col.contains_key(**k))
        .map(|k| k.to_string())
        .collect();
    let mut out = Vec::new();
    for (n, line) in lines.enumerate() {
        let cells = split_csv(line);
        if cells.len() != header.len() {
            return Err(format!(
                "runs row {}: {} cells, the header has {}",
                n + 2,
                cells.len(),
                header.len()
            ));
        }
        let get = |k: &str| {
            col.get(k)
                .and_then(|&i| cells.get(i))
                .map_or("", |s| s.as_str())
        };
        let at = |e: String| format!("runs row {}: {e}", n + 2);
        if get("schema") != SCHEMA {
            return Err(at(format!("schema is not {SCHEMA}")));
        }
        for k in ["config_id", "coins"] {
            if get(k).trim().is_empty() {
                return Err(at(format!("{k} empty")));
            }
        }
        if get("coins").trim() == POOLED {
            return Err(at(format!("coins {POOLED:?} is reserved")));
        }
        for k in COLUMNS.iter().filter(|k| !TEXT_COLUMNS.contains(k)) {
            num(get(k)).map_err(|e| at(format!("{k}: {e}")))?;
        }
        let mut eq = BTreeMap::new();
        for d in SNAPSHOT_DAYS {
            if let Some(v) = num(get(&format!("eq_d{d}"))).map_err(at)? {
                eq.insert(d, v);
            }
        }
        let start_ms = opt_int(get("start_ms"))
            .map_err(at)?
            .ok_or_else(|| at("start_ms empty".into()))?;
        let seed = opt_int(get("seed"))
            .map_err(at)?
            .ok_or_else(|| at("seed empty".into()))?;
        if seed < 0 {
            return Err(at(format!("negative seed {seed}")));
        }
        let uint = |k: &str| opt_int(get(k)).map(|v| v.map(|v| v.max(0) as u64));
        let provisional = match opt_int(get("provisional")) {
            Ok(Some(0)) => false,
            Ok(Some(1)) => true,
            _ => {
                return Err(at(format!(
                    "provisional is {:?}, not 0 or 1",
                    get("provisional")
                )));
            }
        };
        out.push(Run {
            variant: get("variant").to_string(),
            config_id: get("config_id").to_string(),
            coins: get("coins").to_string(),
            sample: get("sample").to_string(),
            leverage: num(get("leverage")).map_err(at)?,
            start_ms,
            seed: seed as u64,
            end_ms: opt_int(get("end_ms")).map_err(at)?,
            end_reason: get("end_reason").to_string(),
            t_150_ms: opt_int(get("t_150_ms")).map_err(at)?,
            t_200_ms: opt_int(get("t_200_ms")).map_err(at)?,
            t_300_ms: opt_int(get("t_300_ms")).map_err(at)?,
            t_ruin_ms: opt_int(get("t_ruin_ms")).map_err(at)?,
            t_liq_ms: opt_int(get("t_liq_ms")).map_err(at)?,
            eq,
            min_eq_pre200: num(get("min_eq_pre200")).map_err(at)?,
            entries: uint("entries").map_err(at)?,
            killer: Some(get("killer").to_string()).filter(|s| !s.is_empty()),
            killer_entry_ms: opt_int(get("killer_entry_ms")).map_err(at)?,
            killer_loss: num(get("killer_loss")).map_err(at)?,
            held_hours: uint("held_hours").map_err(at)?,
            hourly_hours: uint("hourly_hours").map_err(at)?,
            provisional,
            data_end_ms: opt_int(get("data_end_ms")).map_err(at)?,
        });
    }
    Ok((out, absent))
}

/// The outcome of one run at one horizon (section 6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    Doubled,
    Liquidated,
    Ruined,
    Open,
}

impl Class {
    pub const ALL: [Class; 4] = [
        Class::Doubled,
        Class::Liquidated,
        Class::Ruined,
        Class::Open,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Class::Doubled => "doubled",
            Class::Liquidated => "liquidated",
            Class::Ruined => "ruined",
            Class::Open => "open",
        }
    }
}

/// What a complete run gives at horizon `h` days. `None` where the
/// records cannot tell: `events` is false when `t_200_ms` or `t_liq_ms` is
/// a missing column; `class` is also `None` when neither event happened
/// and the day's equity is missing (ruined or open).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outcome {
    pub events: bool,
    pub class: Option<Class>,
    pub dead: Option<bool>,
    pub dipped: Option<bool>,
    pub ev: Option<f64>,
}

/// The end of the data for `run`: its own `data_end_ms`, else the file's.
pub fn data_end(run: &Run, meta: &Meta) -> Ms {
    run.data_end_ms.unwrap_or(meta.data_end_ms)
}

/// Whether the data cover `h` days from the run's start (section 5).
pub fn complete(run: &Run, h: u32, data_end_ms: Ms) -> bool {
    data_end_ms >= run.start_ms + Ms::from(h) * DAY_MS
}

/// Section 6 for a complete run; `missing` = the file's missing columns.
pub fn outcome(run: &Run, h: u32, capital: f64, missing: &BTreeSet<String>) -> Outcome {
    let t = run.start_ms + Ms::from(h) * DAY_MS;
    let liq_known = !missing.contains("t_liq_ms");
    let events = liq_known && !missing.contains("t_200_ms");
    let liq = run.t_liq_ms.filter(|&l| l < t);
    let doubled = run
        .t_200_ms
        .is_some_and(|d| d < t && run.t_liq_ms.is_none_or(|l| d < l));
    let eq = if liq_known && liq.is_some() {
        Some(0.0)
    } else if missing.contains(&format!("eq_d{h}")) {
        None
    } else {
        run.eq.get(&h).copied()
    };
    let floor = 0.25 * capital;
    let class = if !events {
        None
    } else if doubled {
        Some(Class::Doubled)
    } else if liq.is_some() {
        Some(Class::Liquidated)
    } else {
        eq.map(|e| {
            if e < floor {
                Class::Ruined
            } else {
                Class::Open
            }
        })
    };
    let dead = if !liq_known {
        None
    } else if liq.is_some() {
        Some(true)
    } else {
        eq.map(|e| e < floor)
    };
    let dipped = (!missing.contains("t_ruin_ms") && !missing.contains("t_200_ms")).then(|| {
        run.t_ruin_ms
            .is_some_and(|r| r < t && run.t_200_ms.is_none_or(|d| r < d))
    });
    let ev = match class {
        Some(Class::Doubled) => Some(2.0),
        Some(Class::Liquidated) => Some(0.0),
        _ if events => eq.map(|e| e / capital),
        _ => None,
    };
    Outcome {
        events,
        class,
        dead,
        dipped,
        ev,
    }
}

/// A metric of an outcome as a number, for shares and means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    Doubled,
    Liquidated,
    Ruined,
    Open,
    Dead,
    Dipped,
    Ev,
}

impl Metric {
    pub const ALL: [Metric; 7] = [
        Metric::Doubled,
        Metric::Liquidated,
        Metric::Ruined,
        Metric::Open,
        Metric::Dead,
        Metric::Dipped,
        Metric::Ev,
    ];
    /// The metrics given an interval.
    pub const INTERVAL: [Metric; 3] = [Metric::Doubled, Metric::Dead, Metric::Ev];

    pub fn name(self) -> &'static str {
        match self {
            Metric::Doubled => "doubled",
            Metric::Liquidated => "liquidated",
            Metric::Ruined => "ruined",
            Metric::Open => "open",
            Metric::Dead => "dead",
            Metric::Dipped => "dipped",
            Metric::Ev => "ev",
        }
    }

    /// `None` when the records cannot tell.
    pub fn of(self, o: &Outcome) -> Option<f64> {
        let b = |x: bool| if x { 1.0 } else { 0.0 };
        let is = |k: Class| o.class.map(|c| b(c == k));
        match self {
            // The event times alone decide these two.
            Metric::Doubled => o.events.then(|| b(o.class == Some(Class::Doubled))),
            Metric::Liquidated => o.events.then(|| b(o.class == Some(Class::Liquidated))),
            Metric::Ruined => is(Class::Ruined),
            Metric::Open => is(Class::Open),
            Metric::Dead => o.dead.map(b),
            Metric::Dipped => o.dipped.map(b),
            Metric::Ev => o.ev,
        }
    }
}

/// splitmix64: the interval's random numbers, fixed by the stated seed.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }
    /// `seed` mixed with the FNV-1a hash of `key`.
    pub fn keyed(seed: u64, key: &str) -> Rng {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in key.bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        let mut r = Rng(seed ^ h);
        r.next_u64();
        r
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// Uniform in `0..n`.
    pub fn below(&mut self, n: usize) -> usize {
        ((u128::from(self.next_u64()) * n as u128) >> 64) as usize
    }
}

/// The stream of an interval (section 8.2): the base seed, `h`, `W` and the
/// complete starts, and nothing else, so cells over the same starts draw
/// the same block origins and their intervals differ only by their values.
fn boot_rng(boot_seed: u64, h: u32, cal: &Calendar, starts: &BTreeSet<Ms>) -> Rng {
    let starts: Vec<String> = starts.iter().map(|s| s.to_string()).collect();
    Rng::keyed(
        boot_seed,
        &format!("{h}|{}|{}", cal.weeks, starts.join(",")),
    )
}

/// Distinct `floor(week / ceil(h / 7))` among `starts`.
fn block_count(cal: &Calendar, h: u32, starts: &BTreeSet<Ms>) -> usize {
    let l = h.div_ceil(7).max(1) as usize;
    starts
        .iter()
        .map(|&s| cal.week(s) / l)
        .collect::<BTreeSet<_>>()
        .len()
}

/// The weeks of a sample (section 8.2): starts are numbered from the first.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Calendar {
    pub first_start_ms: Ms,
    pub weeks: usize,
}

impl Calendar {
    pub fn of(starts: impl IntoIterator<Item = Ms>) -> Option<Calendar> {
        let s: Vec<Ms> = starts.into_iter().collect();
        let first = *s.iter().min()?;
        let last = *s.iter().max()?;
        Some(Calendar {
            first_start_ms: first,
            weeks: ((last - first).div_euclid(WEEK_MS) + 1) as usize,
        })
    }
    pub fn week(&self, start_ms: Ms) -> usize {
        (start_ms - self.first_start_ms).div_euclid(WEEK_MS).max(0) as usize
    }
}

/// A 90% interval and the blocks behind it; `None` bounds with fewer than
/// three blocks.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Interval {
    pub lo: Option<f64>,
    pub hi: Option<f64>,
    pub blocks: usize,
}

/// Circular block bootstrap of the mean of `values` (start, value) over
/// `cal`, blocks of `ceil(h / 7)` weeks (section 8.2).
pub fn block_interval(values: &[(Ms, f64)], cal: &Calendar, h: u32, rng: &mut Rng) -> Interval {
    let l = h.div_ceil(7).max(1) as usize;
    let mut by_week: BTreeMap<usize, Vec<f64>> = BTreeMap::new();
    for &(s, v) in values {
        by_week.entry(cal.week(s)).or_default().push(v);
    }
    let blocks = by_week.keys().map(|w| w / l).collect::<BTreeSet<_>>().len();
    if blocks < 3 || cal.weeks == 0 {
        return Interval {
            lo: None,
            hi: None,
            blocks,
        };
    }
    let w = cal.weeks;
    let draws = w.div_ceil(l);
    let mut means = Vec::with_capacity(RESAMPLES);
    while means.len() < RESAMPLES {
        let (mut sum, mut n) = (0.0, 0usize);
        for _ in 0..draws {
            let origin = rng.below(w);
            for k in 0..l {
                if let Some(vs) = by_week.get(&((origin + k) % w)) {
                    sum += vs.iter().sum::<f64>();
                    n += vs.len();
                }
            }
        }
        if n > 0 {
            means.push(sum / n as f64);
        }
    }
    means.sort_by(f64::total_cmp);
    let q = |p: f64| means[((p * (means.len() - 1) as f64).round() as usize).min(means.len() - 1)];
    Interval {
        lo: Some(q(0.05)),
        hi: Some(q(0.95)),
        blocks,
    }
}

/// Seed-0 value, then mean, minimum and maximum over seeds >= 1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct SeedStat {
    pub seed0: Option<f64>,
    pub mean: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

impl SeedStat {
    /// The value a single number stands for: the mean over seeds >= 1, or
    /// seed 0 when it is the only seed.
    pub fn value(&self) -> Option<f64> {
        self.mean.or(self.seed0)
    }
}

/// One cell of the standard report (section 7).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Cell {
    pub config_id: String,
    pub coins: String,
    pub label: String,
    pub horizon: u32,
    /// Coins pooled into the cell; empty for a cell of one `coins` value.
    pub pooled_coins: Vec<String>,
    /// Distinct complete starts, and the runs the cell uses.
    pub complete: usize,
    pub runs: usize,
    pub incomplete: usize,
    pub incomplete_runs: usize,
    /// The shortest `horizon_max_days` of the cell's files when the horizon
    /// exceeds it: every value is then n/a (section 5).
    pub beyond_horizon: Option<u32>,
    pub provisional_share: Option<f64>,
    pub hourly_share: Option<f64>,
    pub provisional: bool,
    pub metrics: BTreeMap<Metric, SeedStat>,
    pub intervals: BTreeMap<Metric, Interval>,
    /// Distinct UTC dates of `t_liq` among the runs classed liquidated;
    /// `None` without runs or event times, the seed-0 count also without
    /// seed 0.
    pub liq_dates_seed0: Option<usize>,
    pub liq_dates_all: Option<usize>,
    /// Complete runs neither doubled nor liquidated whose equity of the
    /// day is missing: ruined or open.
    pub unsettled: usize,
    /// Doubled runs without the day's equity: their `dead` is unknown.
    pub dead_unknown: usize,
    /// Seeds some complete start lacks, left out of the cell.
    pub seeds_dropped: Vec<u64>,
    /// `W` of the calendar behind the intervals (section 8.2).
    pub weeks: Option<usize>,
    /// Independent blocks of `ceil(h / 7)` weeks among the complete starts.
    pub blocks: Option<usize>,
}

/// Per (coins, start): the values of seeds >= 1, and seed 0's.
type BySeed<'a> = BTreeMap<(&'a str, Ms), (Vec<f64>, Option<f64>)>;
/// A run within a pairing or a pooled cell: (coins, start, seed).
type RunKey<'a> = (&'a str, Ms, u64);
/// (config id, killer symbol, UTC day number) of a liquidation.
type KillerKey = (String, String, Ms);

fn mean(v: &[f64]) -> Option<f64> {
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
}

/// The value of each (coins, start) for `m`: its mean over seeds >= 1, or
/// seed 0. A pooled cell's resample statistic, the mean over these, is then
/// the ratio of its sums over runs, the seeds being common. Empty when any
/// run cannot tell.
fn start_values(outs: &[(&Run, Outcome)], m: Metric) -> Vec<(Ms, f64)> {
    let mut by: BySeed = BTreeMap::new();
    for (r, o) in outs {
        let Some(v) = m.of(o) else {
            return Vec::new();
        };
        let e = by.entry((r.coins.as_str(), r.start_ms)).or_default();
        if r.seed == 0 {
            e.1 = Some(v);
        } else {
            e.0.push(v);
        }
    }
    by.into_iter()
        .filter_map(|((_, s), (seeded, zero))| mean(&seeded).or(zero).map(|v| (s, v)))
        .collect()
}

/// All `None` when any run cannot tell.
fn seed_stat(outs: &[(&Run, Outcome)], m: Metric) -> SeedStat {
    let mut per: BTreeMap<u64, Vec<f64>> = BTreeMap::new();
    for (r, o) in outs {
        let Some(v) = m.of(o) else {
            return SeedStat::default();
        };
        per.entry(r.seed).or_default().push(v);
    }
    let seed0 = per.get(&0).and_then(|v| mean(v));
    let shares: Vec<f64> = per
        .iter()
        .filter(|(s, _)| **s > 0)
        .filter_map(|(_, v)| mean(v))
        .collect();
    SeedStat {
        seed0,
        mean: mean(&shares),
        min: shares.iter().copied().reduce(f64::min),
        max: shares.iter().copied().reduce(f64::max),
    }
}

fn utc_date(ms: Ms) -> Ms {
    ms.div_euclid(DAY_MS)
}

/// A run and its own file's meta.
pub type Dated<'a> = (&'a Run, &'a Meta);

/// The calendar of horizon `h` (section 8.2): weeks from the first start
/// of `rows` through the last start complete for `h`.
fn calendar(rows: &[Dated], h: u32) -> Option<Calendar> {
    let first = rows.iter().map(|(r, _)| r.start_ms).min()?;
    let last = rows
        .iter()
        .filter(|(r, m)| complete(r, h, data_end(r, m)))
        .map(|(r, _)| r.start_ms)
        .max()?;
    Calendar::of([first, last])
}

/// The seeds every key of `seeds_of` has.
fn common_seeds<K>(seeds_of: &BTreeMap<K, BTreeSet<u64>>) -> BTreeSet<u64> {
    seeds_of
        .values()
        .fold(None, |acc: Option<BTreeSet<u64>>, s| {
            Some(match acc {
                None => s.clone(),
                Some(a) => a.intersection(s).copied().collect(),
            })
        })
        .unwrap_or_default()
}

/// One cell over `runs` (already narrowed to one config, label and coins
/// or pooled coins); `cal` is the calendar of its (config, coins) for `h`.
fn cell(
    runs: &[Dated],
    capital: f64,
    cal: Option<&Calendar>,
    (config_id, coins, label, h): (&str, &str, &str, u32),
    pooled: bool,
    boot_seed: u64,
) -> Cell {
    let beyond_horizon = runs
        .iter()
        .map(|(_, m)| m.horizon_max_days)
        .filter(|&d| d < h)
        .min();
    let mut done = Vec::new();
    let mut incomplete = BTreeSet::new();
    let mut incomplete_runs = 0;
    if beyond_horizon.is_none() {
        for &(r, meta) in runs {
            if complete(r, h, data_end(r, meta)) {
                done.push((r, meta));
            } else {
                incomplete.insert(r.start_ms);
                incomplete_runs += 1;
            }
        }
    }
    // Sums run in key order, so the row order of a file cannot change them.
    done.sort_by(|a, b| {
        (&a.0.coins, a.0.start_ms, a.0.seed).cmp(&(&b.0.coins, b.0.start_ms, b.0.seed))
    });
    // The seeds every complete (coins, start) has.
    let mut seeds_of: BTreeMap<(&str, Ms), BTreeSet<u64>> = BTreeMap::new();
    for (r, _) in &done {
        seeds_of
            .entry((r.coins.as_str(), r.start_ms))
            .or_default()
            .insert(r.seed);
    }
    let all_seeds: BTreeSet<u64> = seeds_of.values().flatten().copied().collect();
    let common = common_seeds(&seeds_of);
    let outs: Vec<(&Run, Outcome)> = done
        .iter()
        .filter(|(r, _)| common.contains(&r.seed))
        .map(|(r, m)| (*r, outcome(r, h, capital, &m.missing)))
        .collect();
    let starts: BTreeSet<Ms> = seeds_of.keys().map(|k| k.1).collect();
    let unsettled = outs
        .iter()
        .filter(|(_, o)| o.events && o.class.is_none())
        .count();
    let dead_unknown = outs
        .iter()
        .filter(|(_, o)| o.class == Some(Class::Doubled) && o.dead.is_none())
        .count();
    let provisional_runs = outs.iter().filter(|(r, _)| r.provisional).count();
    let hours_known = done
        .iter()
        .all(|(_, m)| !m.missing.contains("hourly_hours") && !m.missing.contains("held_hours"));
    let hourly: Vec<f64> = outs
        .iter()
        .filter(|_| hours_known)
        .filter_map(|(r, _)| match (r.hourly_hours, r.held_hours) {
            (Some(a), Some(b)) if b > 0 => Some(a as f64 / b as f64),
            _ => None,
        })
        .collect();
    let metrics = Metric::ALL
        .iter()
        .map(|&m| (m, seed_stat(&outs, m)))
        .collect();
    let intervals = Metric::INTERVAL
        .iter()
        .filter_map(|&m| {
            let cal = cal?;
            let mut rng = boot_rng(boot_seed, h, cal, &starts);
            Some((m, block_interval(&start_values(&outs, m), cal, h, &mut rng)))
        })
        .collect();
    let has_runs = !outs.is_empty();
    let events = has_runs && outs.iter().all(|(_, o)| o.events);
    let has_seed0 = outs.iter().any(|(r, _)| r.seed == 0);
    let liq_dates = |seed0: bool| {
        (events && (!seed0 || has_seed0)).then(|| {
            outs.iter()
                .filter(|(r, o)| o.class == Some(Class::Liquidated) && (!seed0 || r.seed == 0))
                .filter_map(|(r, _)| r.t_liq_ms.map(utc_date))
                .collect::<BTreeSet<_>>()
                .len()
        })
    };
    let pooled_coins = if pooled {
        outs.iter()
            .map(|(r, _)| r.coins.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    } else {
        Vec::new()
    };
    Cell {
        config_id: config_id.to_string(),
        coins: coins.to_string(),
        label: label.to_string(),
        horizon: h,
        pooled_coins,
        complete: starts.len(),
        runs: outs.len(),
        incomplete: incomplete.difference(&starts).count(),
        incomplete_runs,
        beyond_horizon,
        provisional_share: has_runs.then(|| provisional_runs as f64 / outs.len() as f64),
        hourly_share: mean(&hourly),
        provisional: provisional_runs > 0,
        metrics,
        intervals,
        liq_dates_seed0: liq_dates(true),
        liq_dates_all: liq_dates(false),
        unsettled,
        dead_unknown,
        seeds_dropped: all_seeds.difference(&common).copied().collect(),
        weeks: cal.filter(|_| beyond_horizon.is_none()).map(|c| c.weeks),
        blocks: cal
            .filter(|_| beyond_horizon.is_none())
            .map(|cal| block_count(cal, h, &starts)),
    }
}

/// One line of the killer list.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Killer {
    pub config_id: String,
    pub symbol: String,
    pub date: String,
    pub runs: usize,
    pub starts: usize,
    /// `None` when a file lacks `t_200_ms`.
    pub before_doubling: Option<usize>,
    pub fallback_margin: bool,
}

/// `YYYY-MM-DD` of a UTC day number.
pub fn date_string(day: Ms) -> String {
    // Howard Hinnant's civil-from-days.
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, d)
}

/// Every liquidation by (config, killer, date); `fallback` = the symbols
/// on the flat fallback margin rate.
fn killers(runs: &[&Run], fallback: &BTreeSet<String>, t200_known: bool) -> Vec<Killer> {
    let mut by: BTreeMap<KillerKey, (usize, BTreeSet<Ms>, usize)> = BTreeMap::new();
    for r in runs {
        let Some(l) = r.t_liq_ms else { continue };
        let sym = r.killer.clone().unwrap_or_default();
        let e = by
            .entry((r.config_id.clone(), sym, utc_date(l)))
            .or_default();
        e.0 += 1;
        e.1.insert(r.start_ms);
        if r.t_200_ms.is_none_or(|d| d >= l) {
            e.2 += 1;
        }
    }
    by.into_iter()
        .map(
            |((config_id, symbol, day), (runs, starts, before))| Killer {
                fallback_margin: fallback.contains(&symbol),
                config_id,
                symbol,
                date: date_string(day),
                runs,
                starts: starts.len(),
                before_doubling: t200_known.then_some(before),
            },
        )
        .collect()
}

/// Section 8.3: two configurations paired by (coins, start, seed).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Pairing {
    pub a: String,
    pub b: String,
    pub coins: String,
    pub label: String,
    pub horizon: u32,
    /// `W` of the calendar behind the intervals (section 8.2).
    pub weeks: Option<usize>,
    /// The seeds compared: those >= 1 that every start complete in both has
    /// in both, else seed 0.
    pub seeds: Vec<u64>,
    /// Seeds some such start lacks on either side, left out (seed 0 only
    /// when no seed >= 1 is compared).
    pub seeds_dropped: Vec<u64>,
    /// The shortest `horizon_max_days` of either side's files when the
    /// horizon exceeds it: every count and value is then n/a (section 5).
    pub beyond_horizon: Option<u32>,
    /// Independent blocks among the paired starts (section 8.2).
    pub blocks: Option<usize>,
    /// The coins compared: those both configurations have.
    pub compared_coins: Vec<String>,
    /// `None` (n/a) for a comparison without pairs, as are the rest.
    pub pairs: Option<usize>,
    pub starts: Option<usize>,
    /// `table[i][j]`: runs of class `Class::ALL[i]` in A and `Class::ALL[j]`
    /// in B; index 4 = unsettled (ruined or open, or no event times).
    pub table: Option<[[usize; 5]; 5]>,
    /// `None` when an unsettled run makes it unknown.
    pub starts_differing: Option<usize>,
    pub diff: BTreeMap<Metric, f64>,
    pub intervals: BTreeMap<Metric, Interval>,
}

/// The complete runs of one side by (coins, start, seed), with their
/// outcomes.
fn index<'a>(runs: &[Dated<'a>], h: u32, capital: f64) -> BTreeMap<RunKey<'a>, (&'a Run, Outcome)> {
    runs.iter()
        .filter(|(r, m)| complete(r, h, data_end(r, m)))
        .map(|(r, m)| {
            (
                (r.coins.as_str(), r.start_ms, r.seed),
                (*r, outcome(r, h, capital, &m.missing)),
            )
        })
        .collect()
}

/// The seeds of each (coins, start) of `runs`.
fn seed_sets<'a, V>(runs: &BTreeMap<RunKey<'a>, V>) -> BTreeMap<(&'a str, Ms), BTreeSet<u64>> {
    let mut m: BTreeMap<(&str, Ms), BTreeSet<u64>> = BTreeMap::new();
    for k in runs.keys() {
        m.entry((k.0, k.1)).or_default().insert(k.2);
    }
    m
}

/// Rows and columns of a pairing table, in `table` order.
pub const PAIR_CLASSES: [&str; 5] = ["doubled", "liquidated", "ruined", "open", "unsettled"];

fn class_index(c: Option<Class>) -> usize {
    c.and_then(|c| Class::ALL.iter().position(|&x| x == c))
        .unwrap_or(4)
}

/// Pairs `a` and `b` (each one config on `coins`, one label) at horizon
/// `h` over `cal`, run by run on the same (coins, start, seed). A metric
/// either side cannot tell has no difference.
fn pair(
    a: &[Dated],
    b: &[Dated],
    capital: f64,
    cal: Option<&Calendar>,
    (coins, label, h): (&str, &str, u32),
    boot_seed: u64,
) -> Pairing {
    let beyond_horizon = a
        .iter()
        .chain(b)
        .map(|(_, m)| m.horizon_max_days)
        .filter(|&d| d < h)
        .min();
    let (ia, ib) = if beyond_horizon.is_none() {
        (index(a, h, capital), index(b, h, capital))
    } else {
        (BTreeMap::new(), BTreeMap::new())
    };
    // Every (coins, start) complete on both sides, with the seeds both
    // have there; one that shares none leaves no common seed.
    let (sa, sb) = (seed_sets(&ia), seed_sets(&ib));
    let seeds_of: BTreeMap<(&str, Ms), BTreeSet<u64>> = sa
        .iter()
        .filter_map(|(k, s)| {
            sb.get(k)
                .map(|t| (*k, s.intersection(t).copied().collect()))
        })
        .collect();
    let seen: BTreeSet<u64> = ia
        .keys()
        .chain(ib.keys())
        .filter(|k| seeds_of.contains_key(&(k.0, k.1)))
        .map(|k| k.2)
        .collect();
    let common = common_seeds(&seeds_of);
    let seeded = common.iter().any(|&s| s > 0);
    let used: BTreeSet<u64> = common.into_iter().filter(|&s| (s > 0) == seeded).collect();
    let keys: Vec<RunKey> = seeds_of
        .keys()
        .flat_map(|&(c, s)| used.iter().map(move |&seed| (c, s, seed)))
        .collect();
    let name = |runs: &[Dated]| {
        runs.first()
            .map(|r| r.0.config_id.clone())
            .unwrap_or_default()
    };
    let mut table = [[0; 5]; 5];
    let mut differ = BTreeSet::new();
    let mut settled = true;
    let mut unknown: BTreeSet<Metric> = BTreeSet::new();
    let mut per: BTreeMap<Metric, BTreeMap<(&str, Ms), Vec<f64>>> = BTreeMap::new();
    for k in &keys {
        let (oa, ob) = (ia[k].1, ib[k].1);
        table[class_index(oa.class)][class_index(ob.class)] += 1;
        if oa.class.is_none() || ob.class.is_none() {
            settled = false;
        } else if oa.class != ob.class {
            differ.insert(k.1);
        }
        for m in Metric::INTERVAL {
            match (m.of(&oa), m.of(&ob)) {
                (Some(va), Some(vb)) => per
                    .entry(m)
                    .or_default()
                    .entry((k.0, k.1))
                    .or_default()
                    .push(va - vb),
                _ => {
                    unknown.insert(m);
                }
            }
        }
    }
    let starts: BTreeSet<Ms> = keys.iter().map(|k| k.1).collect();
    let mut diff = BTreeMap::new();
    let mut intervals = BTreeMap::new();
    for (m, by_start) in per {
        if unknown.contains(&m) {
            continue;
        }
        let values: Vec<(Ms, f64)> = by_start
            .into_iter()
            .filter_map(|((_, s), d)| mean(&d).map(|v| (s, v)))
            .collect();
        let vs: Vec<f64> = values.iter().map(|v| v.1).collect();
        diff.insert(m, mean(&vs).unwrap_or(0.0));
        if let Some(cal) = cal {
            let mut rng = boot_rng(boot_seed, h, cal, &starts);
            intervals.insert(m, block_interval(&values, cal, h, &mut rng));
        }
    }
    let any = !keys.is_empty();
    Pairing {
        a: name(a),
        b: name(b),
        coins: coins.to_string(),
        label: label.to_string(),
        horizon: h,
        weeks: cal.filter(|_| any).map(|c| c.weeks),
        seeds: used.iter().copied().collect(),
        seeds_dropped: seen
            .difference(&used)
            .copied()
            .filter(|&s| s > 0 || !seeded)
            .collect(),
        beyond_horizon,
        blocks: cal.filter(|_| any).map(|cal| block_count(cal, h, &starts)),
        compared_coins: seeds_of
            .keys()
            .map(|k| k.0.to_string())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        pairs: any.then_some(keys.len()),
        starts: any.then_some(starts.len()),
        table: any.then_some(table),
        starts_differing: (any && settled).then_some(differ.len()),
        diff,
        intervals,
    }
}

/// One row of `regime_labels.csv` (section 4.3).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Label {
    pub start_ms: Ms,
    pub date: String,
    pub btc_close_prev: f64,
    pub sma200_prev: f64,
    pub ratio: f64,
    pub label: &'static str,
}

/// Labels for `starts` from BTC daily closes `(day_open_ms, close)`,
/// sorted. A start without the 200 consecutive days before it gets no row.
pub fn regime_labels(daily: &[(Ms, f64)], starts: &[Ms]) -> Vec<Label> {
    let mut out = Vec::new();
    for &s in starts {
        // Completed days: those whose bar closed by the start.
        let done = daily.partition_point(|&(d, _)| d + DAY_MS <= s);
        if done < 200 {
            continue;
        }
        let last = &daily[done - 200..done];
        // 200 consecutive days ending with the day before the start.
        if last[199].0 != s - DAY_MS || last[0].0 != s - 200 * DAY_MS {
            continue;
        }
        let close = last[199].1;
        let sma = last.iter().map(|x| x.1).sum::<f64>() / 200.0;
        let ratio = close / sma;
        out.push(Label {
            start_ms: s,
            date: date_string(utc_date(s)),
            btc_close_prev: close,
            sma200_prev: sma,
            ratio,
            label: if ratio < 1.0 { "bear" } else { "bull" },
        });
    }
    out
}

/// `regime_labels.csv` text to `start_ms -> label`.
pub fn parse_labels(text: &str) -> Result<BTreeMap<Ms, String>, String> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header = split_csv(lines.next().ok_or("labels: empty file")?);
    let pos = |k: &str| {
        header
            .iter()
            .position(|h| h.trim() == k)
            .ok_or(format!("labels: column {k} missing"))
    };
    let (s, l) = (pos("start_ms")?, pos("label")?);
    let mut out = BTreeMap::new();
    for line in lines {
        let c = split_csv(line);
        let start =
            opt_int(c.get(s).map_or("", |x| x.as_str()))?.ok_or("labels: start_ms empty")?;
        out.insert(
            start,
            c.get(l).cloned().unwrap_or_default().trim().to_string(),
        );
    }
    Ok(out)
}

/// One runs file with its meta; `name` is shown in the report.
pub struct Source {
    pub name: String,
    pub meta: Meta,
    pub runs: Vec<Run>,
}

impl Source {
    /// A runs file and its meta; the columns its header lacks join the
    /// meta's missing columns.
    pub fn parse(name: &str, meta_text: &str, runs_text: &str) -> Result<Source, String> {
        let mut meta = Meta::parse(meta_text)?;
        let (runs, mut absent) = parse_runs(runs_text).map_err(|e| format!("{name}: {e}"))?;
        // A snapshot day beyond the simulated horizon is not a missing
        // column (section 5).
        for d in SNAPSHOT_DAYS.iter().filter(|&&d| d > meta.horizon_max_days) {
            absent.remove(&format!("eq_d{d}"));
        }
        meta.missing.extend(absent);
        Ok(Source {
            name: name.to_string(),
            meta,
            runs,
        })
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ConfigReport {
    pub config_id: String,
    pub variants: Vec<String>,
    /// The coins value, or `POOLED` for coins pooled on request.
    pub coins: String,
    pub pooled_coins: Vec<String>,
    pub samples: Vec<String>,
    pub files: Vec<String>,
    pub cells: Vec<Cell>,
    /// `None` when a file lacks `t_liq_ms`.
    pub killers: Option<Vec<Killer>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Table {
    pub footnotes: Vec<String>,
    pub configs: Vec<ConfigReport>,
    pub pairs: Vec<Pairing>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub schema: &'static str,
    pub bootstrap_seed: u64,
    pub resamples: usize,
    pub first_label: Option<String>,
    pub tables: Vec<Table>,
}

/// Labels in report order: the latest start's label first (the high-risk
/// tier judges the current regime), then the others, then `all`.
pub fn label_order(labels: &BTreeMap<Ms, String>) -> (Option<String>, Vec<String>) {
    let first = labels.values().next_back().cloned();
    let mut order: Vec<String> = first.iter().cloned().collect();
    for l in labels.values() {
        if !order.contains(l) {
            order.push(l.clone());
        }
    }
    order.push("all".into());
    (first, order)
}

fn has_label(r: &Run, label: &str, labels: &BTreeMap<Ms, String>) -> bool {
    label == "all" || labels.get(&r.start_ms).is_some_and(|l| l == label)
}

/// The runs of `label`, each with its own file's meta.
fn pick<'a>(
    rows: &[(&'a Run, &'a Source)],
    label: &str,
    labels: &BTreeMap<Ms, String>,
) -> Vec<Dated<'a>> {
    rows.iter()
        .filter(|(r, _)| has_label(r, label, labels))
        .map(|(r, s)| (*r, &s.meta))
        .collect()
}

/// Whether one label block holds every start of `starts`, so that `all`
/// would repeat it.
fn repeats(order: &[String], starts: &BTreeSet<Ms>, labels: &BTreeMap<Ms, String>) -> bool {
    !starts.is_empty()
        && order
            .iter()
            .filter(|l| *l != "all")
            .any(|l| starts.iter().all(|s| labels.get(s) == Some(l)))
}

fn start_set(rows: &[(&Run, &Source)]) -> BTreeSet<Ms> {
    rows.iter().map(|(r, _)| r.start_ms).collect()
}

fn dated<'a>(rows: &[(&'a Run, &'a Source)]) -> Vec<Dated<'a>> {
    rows.iter().map(|(r, s)| (*r, &s.meta)).collect()
}

/// The `coins` of a cell that pools the coins of one config.
pub const POOLED: &str = "pooled";

fn config_report(
    (id, coins): (&str, &str),
    rows: &[(&Run, &Source)],
    labels: &BTreeMap<Ms, String>,
    order: &[String],
    horizons: &[u32],
    boot_seed: u64,
) -> ConfigReport {
    let set = |f: fn(&Run) -> &String| -> Vec<String> {
        rows.iter()
            .map(|(r, _)| f(r).clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let files: Vec<String> = rows
        .iter()
        .map(|(_, s)| s.name.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    // The pool key makes capital equal across the files of a table.
    let capital = rows[0].1.meta.capital;
    let fallback: BTreeSet<String> = rows
        .iter()
        .flat_map(|(_, s)| s.meta.fallback_symbols())
        .collect();
    let all_rows = dated(rows);
    let skip_all = repeats(order, &start_set(rows), labels);
    let mut cells = Vec::new();
    for label in order {
        if label == "all" && skip_all {
            continue;
        }
        let runs = pick(rows, label, labels);
        if runs.is_empty() {
            continue;
        }
        for &h in horizons {
            let cal = calendar(&all_rows, h);
            cells.push(cell(
                &runs,
                capital,
                cal.as_ref(),
                (id, coins, label, h),
                coins == POOLED,
                boot_seed,
            ));
        }
    }
    let all: Vec<&Run> = rows.iter().map(|(r, _)| *r).collect();
    ConfigReport {
        config_id: id.to_string(),
        variants: set(|r| &r.variant),
        coins: coins.to_string(),
        pooled_coins: if coins == POOLED {
            set(|r| &r.coins)
        } else {
            Vec::new()
        },
        samples: set(|r| &r.sample),
        files,
        cells,
        killers: rows
            .iter()
            .all(|(_, s)| !s.meta.missing.contains("t_liq_ms"))
            .then(|| {
                killers(
                    &all,
                    &fallback,
                    rows.iter()
                        .all(|(_, s)| !s.meta.missing.contains("t_200_ms")),
                )
            }),
    }
}

/// The standard report (section 7) and the pairings of section 8.3 over
/// `sources`. Files share a table only when their pool keys agree; a cell
/// is one (config_id, coins, label, H), or with `pool_coins` one
/// (config_id, label, H) over all its coins; a pair must name two configs
/// of one table and pairs each coins value they share; a run key may
/// appear once. A file without runs is left out.
pub fn build_report(
    sources: &[Source],
    labels: &BTreeMap<Ms, String>,
    horizons: &[u32],
    pairs: &[(String, String)],
    pool_coins: bool,
    boot_seed: u64,
) -> Result<Report, String> {
    for h in horizons {
        if !SNAPSHOT_DAYS.contains(h) {
            return Err(format!(
                "horizon {h} is not a snapshot day ({SNAPSHOT_DAYS:?})"
            ));
        }
    }
    let (first_label, order) = label_order(labels);
    let seeded = |s: &Source| s.runs.iter().any(|r| r.seed > 0);
    let mut groups: Vec<(String, Vec<&Source>)> = Vec::new();
    for s in sources.iter().filter(|s| !s.runs.is_empty()) {
        let key = s.meta.pool_key(seeded(s));
        match groups.iter_mut().find(|g| g.0 == key) {
            Some(g) => g.1.push(s),
            None => groups.push((key, vec![s])),
        }
    }
    groups.sort_by(|a, b| a.0.cmp(&b.0));
    for g in &mut groups {
        g.1.sort_by(|a, b| a.name.cmp(&b.name));
    }
    let mut tables = Vec::new();
    let mut paired = BTreeSet::new();
    for (_, group) in &groups {
        let mut footnotes: Vec<String> = Vec::new();
        for s in group {
            for f in s.meta.footnotes(seeded(s)) {
                if !footnotes.contains(&f) {
                    footnotes.push(f);
                }
            }
        }
        type Rows<'a> = Vec<(&'a Run, &'a Source)>;
        let mut by_config: BTreeMap<(&str, &str), Rows> = BTreeMap::new();
        for s in group {
            for r in &s.runs {
                let coins = if pool_coins { POOLED } else { &r.coins };
                by_config
                    .entry((&r.config_id, coins))
                    .or_default()
                    .push((r, *s));
            }
        }
        for ((id, _), rows) in &by_config {
            let mut seen = BTreeSet::new();
            for (r, _) in rows {
                if !seen.insert((&r.coins, r.start_ms, r.seed)) {
                    return Err(format!(
                        "{id} on {}: start {} seed {} appears twice",
                        r.coins, r.start_ms, r.seed
                    ));
                }
            }
        }
        let configs = by_config
            .iter()
            .map(|(key, rows)| config_report(*key, rows, labels, &order, horizons, boot_seed))
            .collect();
        let mut out_pairs = Vec::new();
        for (ca, cb) in pairs {
            for ((id, coins), ra) in &by_config {
                if id != ca {
                    continue;
                }
                let Some(rb) = by_config.get(&(cb.as_str(), *coins)) else {
                    continue;
                };
                paired.insert((ca, cb));
                let capital = ra[0].1.meta.capital;
                let both: BTreeSet<Ms> = start_set(ra)
                    .intersection(&start_set(rb))
                    .copied()
                    .collect();
                let skip_all = repeats(&order, &both, labels);
                let (da, db) = (dated(ra), dated(rb));
                for label in &order {
                    if label == "all" && skip_all {
                        continue;
                    }
                    let (va, vb) = (pick(ra, label, labels), pick(rb, label, labels));
                    if va.is_empty() || vb.is_empty() {
                        continue;
                    }
                    for &h in horizons {
                        let cal = pair_calendar(&da, &db, h);
                        out_pairs.push(pair(
                            &va,
                            &vb,
                            capital,
                            cal.as_ref(),
                            (coins, label, h),
                            boot_seed,
                        ));
                    }
                }
            }
        }
        tables.push(Table {
            footnotes,
            configs,
            pairs: out_pairs,
        });
    }
    for (ca, cb) in pairs {
        if !paired.contains(&(ca, cb)) {
            return Err(format!(
                "pair {ca},{cb}: both configs must be in one table (same definitions) on the same coins"
            ));
        }
    }
    Ok(Report {
        schema: SCHEMA,
        bootstrap_seed: boot_seed,
        resamples: RESAMPLES,
        first_label,
        tables,
    })
}

/// The calendar of a pairing: weeks from the first start both configs
/// have on the same coins through the last start complete for `h` in both,
/// whatever their labels (`a`, `b`: every run of each side).
fn pair_calendar(a: &[Dated], b: &[Dated], h: u32) -> Option<Calendar> {
    let starts = |side: &[Dated], done: bool| -> BTreeSet<(String, Ms)> {
        side.iter()
            .filter(|(r, m)| !done || complete(r, h, data_end(r, m)))
            .map(|(r, _)| (r.coins.clone(), r.start_ms))
            .collect()
    };
    let first = starts(a, false)
        .intersection(&starts(b, false))
        .map(|k| k.1)
        .min()?;
    let last = starts(a, true)
        .intersection(&starts(b, true))
        .map(|k| k.1)
        .max()?;
    Calendar::of([first, last])
}

/// Days of BTC history to load before the first start: the 200
/// consecutive days `regime_labels` requires.
pub const LABEL_LOOKBACK_DAYS: i64 = 200;

/// Mondays 00:00 UTC in `[from, to]`: the fp1 starts.
pub fn mondays(from: Ms, to: Ms) -> Vec<Ms> {
    // 1970-01-05 was a Monday.
    let first = 4 * DAY_MS;
    let mut t = first + (from - first).div_euclid(WEEK_MS) * WEEK_MS;
    if t < from {
        t += WEEK_MS;
    }
    let mut out = Vec::new();
    while t <= to {
        out.push(t);
        t += WEEK_MS;
    }
    out
}

/// Daily closes from hourly candles: a day counts when its 23:00 bar
/// exists, and its close is that bar's. Also returns how many days were
/// left out.
pub fn daily_closes(hourly: &[Candle]) -> (Vec<(Ms, f64)>, usize) {
    let mut days: BTreeMap<Ms, (Ms, f64)> = BTreeMap::new();
    for c in hourly {
        let d = c.ts.div_euclid(DAY_MS) * DAY_MS;
        let e = days.entry(d).or_insert((c.ts, c.close));
        if c.ts >= e.0 {
            *e = (c.ts, c.close);
        }
    }
    let total = days.len();
    let out: Vec<(Ms, f64)> = days
        .into_iter()
        .filter(|(d, (last, _))| *last == d + DAY_MS - 3_600_000)
        .map(|(d, (_, c))| (d, c))
        .collect();
    let skipped = total - out.len();
    (out, skipped)
}

/// `regime_labels.csv` text; `parse_labels` reads it back.
pub fn labels_csv(labels: &[Label]) -> String {
    let mut s = String::from("start_ms,date,btc_close_prev,sma200_prev,ratio,label\n");
    for l in labels {
        s.push_str(&format!(
            "{},{},{},{:.6},{:.6},{}\n",
            l.start_ms, l.date, l.btc_close_prev, l.sma200_prev, l.ratio, l.label
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Ms = 1_704_672_000_000; // 2024-01-08, a Monday

    fn run(seed: u64) -> Run {
        Run {
            config_id: "c".into(),
            start_ms: S,
            seed,
            eq: BTreeMap::from([(90, 120.0)]),
            ..Run::default()
        }
    }

    fn day(n: i64) -> Ms {
        S + n * DAY_MS
    }

    fn none() -> BTreeSet<String> {
        BTreeSet::new()
    }

    fn meta_until(end: Ms) -> Meta {
        Meta {
            raw: Value::Null,
            capital: 100.0,
            horizon_max_days: 365,
            data_end_ms: end,
            missing: BTreeSet::new(),
        }
    }

    #[test]
    fn a_longer_horizon_never_lowers_doubled_plus_liquidated() {
        let m = none();
        let horizons = [30u32, 60, 90, 180];
        let mut rng = Rng::new(7);
        let mut settled = [0usize; 4];
        for _ in 0..2000 {
            let mut r = run(0);
            // Event times anywhere in 0..200 days, either or both absent; ties included.
            let at = |rng: &mut Rng| match rng.below(4) {
                0 => None,
                _ => Some(S + (rng.below(200 * 24) as Ms) * (DAY_MS / 24)),
            };
            r.t_200_ms = at(&mut rng);
            r.t_liq_ms = if rng.below(8) == 0 {
                r.t_200_ms
            } else {
                at(&mut rng)
            };
            for &h in &horizons {
                r.eq.insert(h, rng.below(300) as f64);
            }
            let settled_at = |h: u32| {
                matches!(
                    outcome(&r, h, 100.0, &m).class,
                    Some(Class::Doubled | Class::Liquidated)
                )
            };
            for (i, &h) in horizons.iter().enumerate() {
                if settled_at(h) {
                    settled[i] += 1;
                    for &later in &horizons[i + 1..] {
                        assert!(
                            settled_at(later),
                            "{r:?} settled at {h} d but not at {later} d"
                        );
                        assert_eq!(
                            outcome(&r, h, 100.0, &m).class,
                            outcome(&r, later, 100.0, &m).class,
                            "{r:?}: a first event keeps its class"
                        );
                    }
                }
            }
        }
        assert!(settled.windows(2).all(|w| w[0] <= w[1]), "{settled:?}");
        assert!(settled[0] > 0 && settled[3] < 2000, "{settled:?}");
    }

    #[test]
    fn classes_follow_the_first_event_and_a_tie_is_liquidated() {
        let m = none();
        let mut r = run(0);
        assert_eq!(outcome(&r, 90, 100.0, &m).class, Some(Class::Open));
        r.t_200_ms = Some(day(10));
        assert_eq!(outcome(&r, 90, 100.0, &m).class, Some(Class::Doubled));
        r.t_liq_ms = Some(day(10));
        let o = outcome(&r, 90, 100.0, &m);
        assert_eq!(
            (o.class, o.dead, o.ev),
            (Some(Class::Liquidated), Some(true), Some(0.0))
        );
        r.t_liq_ms = Some(day(50));
        let o = outcome(&r, 90, 100.0, &m);
        assert_eq!(
            (o.class, o.dead, o.ev),
            (Some(Class::Doubled), Some(true), Some(2.0)),
            "dead without cashing out"
        );
        assert_eq!(outcome(&r, 30, 100.0, &m).class, Some(Class::Doubled));
        r.t_200_ms = None;
        r.eq.insert(30, 20.0);
        let o = outcome(&r, 30, 100.0, &m);
        assert_eq!((o.class, o.dead), (Some(Class::Ruined), Some(true)));
        assert!((o.ev.unwrap() - 0.2).abs() < 1e-12);
        // An event at the horizon's own instant is outside it.
        let mut r = run(0);
        r.t_200_ms = Some(day(90));
        assert_eq!(outcome(&r, 90, 100.0, &m).class, Some(Class::Open));
    }

    #[test]
    fn without_the_day_equity_only_the_events_decide() {
        let mut r = run(0);
        r.eq.clear();
        let o = outcome(&r, 90, 100.0, &none());
        assert_eq!((o.class, o.dead, o.ev), (None, None, None));
        assert_eq!(Metric::Doubled.of(&o), Some(0.0));
        assert_eq!(Metric::Liquidated.of(&o), Some(0.0));
        assert_eq!(Metric::Open.of(&o), None);
        r.t_liq_ms = Some(day(5));
        let o = outcome(&r, 90, 100.0, &none());
        assert_eq!((o.class, o.dead), (Some(Class::Liquidated), Some(true)));
        // A declared missing column wins over a value in the row.
        let r = run(0);
        let m: BTreeSet<String> = ["eq_d90".to_string(), "t_ruin_ms".to_string()].into();
        let o = outcome(&r, 90, 100.0, &m);
        assert_eq!((o.class, o.dipped), (None, None));
    }

    #[test]
    fn a_fall_below_a_quarter_counts_as_a_dip_only_before_doubling() {
        let mut r = run(0);
        r.t_ruin_ms = Some(day(5));
        assert_eq!(outcome(&r, 90, 100.0, &none()).dipped, Some(true));
        r.t_200_ms = Some(day(3));
        assert_eq!(outcome(&r, 90, 100.0, &none()).dipped, Some(false));
    }

    #[test]
    fn incomplete_windows_are_left_out() {
        let r = run(0);
        assert!(complete(&r, 90, day(90)));
        assert!(!complete(&r, 90, day(90) - 1));
    }

    #[test]
    fn the_four_classes_add_up_to_the_starts() {
        let meta = meta_until(day(400));
        let mut runs = Vec::new();
        for w in 0..40 {
            for seed in 0..3 {
                let mut r = run(seed);
                r.start_ms = S + w * WEEK_MS;
                match (w + seed as i64) % 4 {
                    0 => r.t_200_ms = Some(r.start_ms + 5 * DAY_MS),
                    1 => r.t_liq_ms = Some(r.start_ms + 5 * DAY_MS),
                    2 => {
                        r.eq.insert(90, 10.0);
                    }
                    _ => {}
                }
                runs.push(r);
            }
        }
        let refs: Vec<Dated> = runs.iter().map(|r| (r, &meta)).collect();
        let cal = Calendar::of(runs.iter().map(|r| r.start_ms)).unwrap();
        let c = cell(
            &refs,
            meta.capital,
            Some(&cal),
            ("c", "x", "all", 90),
            false,
            1,
        );
        assert_eq!(c.complete, 40);
        let sum: f64 = Class::ALL
            .iter()
            .map(|k| {
                let m = Metric::ALL[class_index(Some(*k))];
                c.metrics[&m].seed0.unwrap()
            })
            .sum();
        assert!((sum - 1.0).abs() < 1e-12);
        assert!(c.intervals[&Metric::Doubled].lo.is_some());
        assert_eq!(c.intervals[&Metric::Doubled].blocks, 40usize.div_ceil(13));
        let again = cell(
            &refs,
            meta.capital,
            Some(&cal),
            ("c", "x", "bear", 90),
            false,
            1,
        );
        assert_eq!(c.intervals, again.intervals, "same runs, same interval");
        // A run whose own data stop short is incomplete, whatever the others' end.
        let short_meta = meta_until(S);
        let mut short = refs.clone();
        short[0].1 = &short_meta;
        let c2 = cell(
            &short,
            meta.capital,
            Some(&cal),
            ("c", "x", "all", 90),
            false,
            1,
        );
        assert_eq!(
            (c2.complete, c2.incomplete),
            (40, 0),
            "other seeds of that start are still complete"
        );
    }

    #[test]
    fn fewer_than_three_blocks_give_no_interval() {
        let cal = Calendar {
            first_start_ms: S,
            weeks: 20,
        };
        let v: Vec<(Ms, f64)> = (0..20).map(|w| (S + w * WEEK_MS, 1.0)).collect();
        let i = block_interval(&v, &cal, 90, &mut Rng::new(1));
        assert_eq!((i.lo, i.blocks), (None, 2));
    }

    #[test]
    fn labels_use_the_day_before_the_start() {
        let daily: Vec<(Ms, f64)> = (0..201)
            .map(|d| (S - (201 - d) * DAY_MS, 100.0 + d as f64))
            .collect();
        let l = regime_labels(&daily, &[S]);
        assert_eq!(l.len(), 1);
        assert_eq!(
            l[0].btc_close_prev, 300.0,
            "the bar closing at the start counts, today's does not"
        );
        assert_eq!(l[0].label, "bull");
        assert_eq!(l[0].date, "2024-01-08");
        assert!(
            regime_labels(&daily[2..], &[S]).is_empty(),
            "199 days are too few"
        );
        let mut gap = daily.clone();
        gap.pop();
        assert!(
            regime_labels(&gap, &[S]).is_empty(),
            "the day before the start is missing"
        );
        let mut hole = daily.clone();
        hole.remove(100);
        assert!(
            regime_labels(&hole, &[S]).is_empty(),
            "a missing day inside the 200 leaves the start without a row"
        );
        let falling: Vec<(Ms, f64)> = (0..200)
            .map(|d| (S - (200 - d) * DAY_MS, 300.0 - d as f64))
            .collect();
        assert_eq!(regime_labels(&falling, &[S])[0].label, "bear");
    }

    #[test]
    fn rows_parse_with_empty_cells_and_whole_floats() {
        let text = "schema,config_id,coins,start_ms,seed,t_200_ms,eq_d90,provisional,killer,data_end_ms\n\
                    fp1,c,ENA,1704672000000,2,1705000000000.0,,1.0,\"ENA\",1710000000000\n";
        let r = parse_runs(text).unwrap().0;
        assert_eq!(r[0].seed, 2);
        assert_eq!(r[0].t_200_ms, Some(1_705_000_000_000));
        assert!(r[0].eq.is_empty() && r[0].provisional);
        assert_eq!(r[0].killer.as_deref(), Some("ENA"));
        assert_eq!(r[0].data_end_ms, Some(1_710_000_000_000));
        let row =
            |rest: &str| format!("schema,config_id,coins,start_ms,seed,provisional\n{rest}\n");
        assert!(parse_runs(&row("fp0,c,x,1,0,0")).is_err());
        assert!(parse_runs(&row("fp1,c,x,1,-1,0")).is_err());
        assert!(
            parse_runs(&row("fp1,c,x,1,0,")).is_err(),
            "provisional empty"
        );
        assert!(parse_runs(&row("fp1,c,x,1,0,2")).is_err(), "provisional 2");
        assert!(!parse_runs(&row("fp1,c,x,1,0,0")).unwrap().0[0].provisional);
        assert!(
            parse_runs("schema,config_id,start_ms,seed,provisional\nfp1,c,1,0,0\n").is_err(),
            "coins required"
        );
    }

    #[test]
    fn pairs_count_the_starts_that_change_class() {
        let meta = meta_until(day(400));
        let a: Vec<Run> = (0..10)
            .map(|w| {
                let mut r = run(0);
                r.start_ms = S + w * WEEK_MS;
                r.t_200_ms = Some(r.start_ms + DAY_MS);
                r
            })
            .collect();
        let mut b = a.clone();
        for r in &mut b {
            r.config_id = "d".into();
        }
        b[3].t_200_ms = None;
        b[3].t_liq_ms = Some(b[3].start_ms + DAY_MS);
        let ra: Vec<Dated> = a.iter().map(|r| (r, &meta)).collect();
        let mut rb: Vec<Dated> = b.iter().map(|r| (r, &meta)).collect();
        let cal = Calendar::of(a.iter().map(|r| r.start_ms)).unwrap();
        let p = pair(&ra, &rb, 100.0, Some(&cal), ("", "all", 90), 1);
        assert_eq!((p.pairs, p.starts_differing), (Some(10), Some(1)));
        assert_eq!(p.table.unwrap()[0][0], 9);
        assert_eq!(p.table.unwrap()[0][1], 1);
        assert!((p.diff[&Metric::Doubled] - 0.1).abs() < 1e-12);
        // A start whose B data stop short is not paired.
        let short = meta_until(S);
        rb[3].1 = &short;
        let p = pair(&ra, &rb, 100.0, Some(&cal), ("", "all", 90), 1);
        assert_eq!((p.pairs, p.starts_differing), (Some(9), Some(0)));
    }

    #[test]
    fn dates_are_utc_calendar_days() {
        assert_eq!(date_string(0), "1970-01-01");
        assert_eq!(date_string(utc_date(S)), "2024-01-08");
        assert_eq!(date_string(utc_date(1_709_251_200_000)), "2024-03-01");
    }

    #[test]
    fn mondays_start_on_or_after_the_first_day() {
        let jan8 = 1_704_672_000_000;
        assert_eq!(mondays(jan8, jan8 + WEEK_MS), [jan8, jan8 + WEEK_MS]);
        assert_eq!(mondays(jan8 + 1, jan8 + WEEK_MS), [jan8 + WEEK_MS]);
    }

    #[test]
    fn a_day_without_its_last_hour_is_left_out() {
        let bar = |ts: Ms, close: f64| Candle {
            ts,
            open: close,
            high: close,
            low: close,
            close,
            turnover: 0.0,
        };
        let h = 3_600_000;
        let rows = vec![
            bar(0, 1.0),
            bar(23 * h, 2.0),
            bar(DAY_MS, 3.0),
            bar(DAY_MS + 22 * h, 4.0),
        ];
        assert_eq!(daily_closes(&rows), (vec![(0, 2.0)], 1));
    }

    #[test]
    fn a_report_refuses_repeated_runs_and_cross_table_pairs() {
        let meta = |rate: f64| {
            Meta::parse(&format!(
                r#"{{"schema":"fp1","capital":100,"horizon_max_days":365,"data":{{"end_ms":{}}},"maintenance_margin":{{"kind":"tiers","fallback_rate":{rate}}}}}"#,
                S + 400 * DAY_MS
            ))
            .unwrap()
        };
        let src = |id: &str, rate: f64, n: usize| Source {
            name: id.into(),
            meta: meta(rate),
            runs: (0..n)
                .map(|_| {
                    let mut r = run(0);
                    r.config_id = id.into();
                    r
                })
                .collect(),
        };
        let none = BTreeMap::new();
        assert!(build_report(&[src("a", 0.02, 2)], &none, &[90], &[], false, 1).is_err());
        let two = [src("a", 0.02, 1), src("b", 0.03, 1)];
        let rep = build_report(&two, &none, &[90], &[], false, 1).unwrap();
        assert_eq!(rep.tables.len(), 2, "different fallback rates never pool");
        let p = [("a".to_string(), "b".to_string())];
        assert!(build_report(&two, &none, &[90], &p, false, 1).is_err());
        assert!(build_report(&two, &none, &[45], &[], false, 1).is_err());
    }

    #[test]
    fn the_latest_start_label_leads() {
        let l: BTreeMap<Ms, String> =
            [(1, "bull".into()), (2, "bear".into()), (3, "bull".into())].into();
        assert_eq!(label_order(&l).1, ["bull", "bear", "all"]);
    }

    #[test]
    fn cells_are_per_coins_and_all_is_not_repeated() {
        let meta = |jitter: &str| {
            Meta::parse(&format!(
                r#"{{"schema":"fp1","capital":100,"horizon_max_days":365,"data":{{"end_ms":{}}},"checks":{{"timed_entry":"n/a"}},"jitter":{jitter}}}"#,
                S + 400 * DAY_MS
            ))
            .unwrap()
        };
        let runs = |coins: &str, seeds: u64| -> Vec<Run> {
            (0..4)
                .flat_map(|w| {
                    (0..seeds).map(move |seed| {
                        let mut r = run(seed);
                        r.coins = coins.into();
                        r.start_ms = S + w * WEEK_MS;
                        r
                    })
                })
                .collect()
        };
        let mut both = runs("ENA", 1);
        both.extend(runs("HYPE", 1));
        let plain = Source {
            name: "plain".into(),
            meta: meta(r#"{"kind":"none"}"#),
            runs: both,
        };
        let seeded = Source {
            name: "seeded".into(),
            meta: meta(r#"{"kind":"first_leg_price","half_width":0.0005,"hash":"blake2b-8"}"#),
            runs: runs("SOL", 3)
                .into_iter()
                .map(|mut r| {
                    r.config_id = "d".into();
                    r
                })
                .collect(),
        };
        let bear: BTreeMap<Ms, String> = (0..4).map(|w| (S + w * WEEK_MS, "bear".into())).collect();
        let rep = build_report(&[plain, seeded], &bear, &[90], &[], false, 1).unwrap();
        assert_eq!(rep.tables.len(), 1, "seed-0 file with jitter none pools");
        let t = &rep.tables[0];
        assert!(
            !t.footnotes
                .iter()
                .any(|f| f.contains("timed_entry") || f.contains("jitter")),
            "{:?}",
            t.footnotes
        );
        let ids: Vec<(&str, &str)> = t
            .configs
            .iter()
            .map(|c| (c.config_id.as_str(), c.coins.as_str()))
            .collect();
        assert_eq!(ids, [("c", "ENA"), ("c", "HYPE"), ("d", "SOL")]);
        for c in &t.configs {
            let labels: Vec<&str> = c.cells.iter().map(|x| x.label.as_str()).collect();
            assert_eq!(labels, ["bear"], "all holds the same runs as bear");
        }
    }

    #[test]
    fn liquidation_dates_count_liquidated_runs_only() {
        let meta = meta_until(day(400));
        let mut a = run(0);
        a.t_200_ms = Some(day(2));
        a.t_liq_ms = Some(day(20));
        let mut b = run(0);
        b.start_ms += WEEK_MS;
        b.t_liq_ms = Some(b.start_ms + 3 * DAY_MS);
        let refs: Vec<Dated> = vec![(&a, &meta), (&b, &meta)];
        let cal = Calendar::of([a.start_ms, b.start_ms]).unwrap();
        let c = cell(&refs, 100.0, Some(&cal), ("c", "x", "all", 90), false, 1);
        assert_eq!((c.liq_dates_seed0, c.liq_dates_all), (Some(1), Some(1)));
    }

    #[test]
    fn a_missing_event_column_prints_n_a_not_zero() {
        let r = run(0);
        let m: BTreeSet<String> = ["t_200_ms".to_string()].into();
        let o = outcome(&r, 90, 100.0, &m);
        assert!(!o.events);
        for k in [
            Metric::Doubled,
            Metric::Liquidated,
            Metric::Ruined,
            Metric::Ev,
            Metric::Dipped,
        ] {
            assert_eq!(k.of(&o), None, "{}", k.name());
        }
        assert_eq!(
            Metric::Dead.of(&o),
            Some(0.0),
            "t_liq and equity still tell"
        );
        let m: BTreeSet<String> = ["t_liq_ms".to_string()].into();
        assert_eq!(Metric::Dead.of(&outcome(&r, 90, 100.0, &m)), None);
    }

    #[test]
    fn the_denominator_is_every_complete_run() {
        let meta = meta_until(day(400));
        let runs: Vec<Run> = (0..10)
            .map(|w| {
                let mut r = run(0);
                r.start_ms = S + w * WEEK_MS;
                r.eq.clear();
                if w < 2 {
                    r.t_liq_ms = Some(r.start_ms + DAY_MS);
                }
                r
            })
            .collect();
        let refs: Vec<Dated> = runs.iter().map(|r| (r, &meta)).collect();
        let c = cell(&refs, 100.0, None, ("c", "x", "all", 30), false, 1);
        assert_eq!((c.complete, c.unsettled), (10, 8));
        assert_eq!(c.metrics[&Metric::Liquidated].seed0, Some(0.2));
        assert_eq!(c.metrics[&Metric::Doubled].seed0, Some(0.0));
        assert_eq!(c.metrics[&Metric::Open].seed0, None);
        assert_eq!(c.metrics[&Metric::Ev].seed0, None);
    }

    #[test]
    fn seeds_give_mean_and_range_and_only_common_seeds_count() {
        let meta = meta_until(day(400));
        let mut runs = Vec::new();
        for w in 0..2 {
            for seed in 0..3 {
                let mut r = run(seed);
                r.start_ms = S + w * WEEK_MS;
                // Seed 1 doubles at both starts, seed 2 at one.
                if seed == 1 || (seed == 2 && w == 0) {
                    r.t_200_ms = Some(r.start_ms + DAY_MS);
                }
                runs.push(r);
            }
        }
        let mut extra = run(7);
        extra.start_ms = S;
        runs.push(extra);
        let refs: Vec<Dated> = runs.iter().map(|r| (r, &meta)).collect();
        let c = cell(&refs, 100.0, None, ("c", "x", "all", 90), false, 1);
        let d = c.metrics[&Metric::Doubled];
        assert_eq!(d.seed0, Some(0.0));
        assert_eq!((d.min, d.max, d.mean), (Some(0.5), Some(1.0), Some(0.75)));
        assert_eq!(c.seeds_dropped, [7], "seed 7 is at one start only");
    }

    #[test]
    fn an_interval_of_one_value_per_block_is_the_range_of_block_means() {
        // Three one-week blocks (H = 7) with values 0, 0 and 1: a resample
        // takes three blocks, so its mean is k/3 for k ones drawn.
        let cal = Calendar {
            first_start_ms: S,
            weeks: 3,
        };
        let v = [(S, 0.0), (S + WEEK_MS, 0.0), (S + 2 * WEEK_MS, 1.0)];
        let i = block_interval(&v, &cal, 7, &mut Rng::new(1));
        assert_eq!(i.blocks, 3);
        // P(no one) = 8/27 > 5%, P(three ones) = 1/27 < 5%.
        assert_eq!(i.lo, Some(0.0));
        assert!((i.hi.unwrap() - 2.0 / 3.0).abs() < 1e-12);
    }

    #[test]
    fn pairs_use_seeds_from_one_and_print_unknown_as_none() {
        let meta = meta_until(day(400));
        let mk = |id: &str, doubles: &[(i64, u64)]| -> Vec<Run> {
            let mut v = Vec::new();
            for w in 0..4 {
                for seed in 0..3 {
                    let mut r = run(seed);
                    r.config_id = id.into();
                    r.start_ms = S + w * WEEK_MS;
                    if doubles.contains(&(w, seed)) {
                        r.t_200_ms = Some(r.start_ms + DAY_MS);
                    }
                    v.push(r);
                }
            }
            v
        };
        // Seed 0 differs at every start but is not compared.
        let a = mk("a", &[(0, 0), (1, 0), (2, 0), (3, 0), (0, 1)]);
        let b = mk("b", &[]);
        let ra: Vec<Dated> = a.iter().map(|r| (r, &meta)).collect();
        let rb: Vec<Dated> = b.iter().map(|r| (r, &meta)).collect();
        let p = pair(&ra, &rb, 100.0, None, ("", "all", 90), 1);
        assert_eq!(p.seeds, [1, 2]);
        assert_eq!(
            (p.pairs, p.starts, p.starts_differing),
            (Some(8), Some(4), Some(1))
        );
        assert!((p.diff[&Metric::Doubled] - 0.125).abs() < 1e-12);
        assert!(p.intervals.is_empty(), "no calendar, no interval");
        let mut b2 = b.clone();
        b2[1].eq.clear();
        let rb2: Vec<Dated> = b2.iter().map(|r| (r, &meta)).collect();
        let p = pair(&ra, &rb2, 100.0, None, ("", "all", 90), 1);
        assert_eq!(p.starts_differing, None);
        assert!(!p.diff.contains_key(&Metric::Ev));
        assert_eq!(
            (p.table.unwrap()[0][4], p.table.unwrap()[3][4]),
            (1, 0),
            "A doubled, B unsettled"
        );
    }

    #[test]
    fn meta_numbers_compare_as_numbers() {
        let m = |cap: &str| {
            Meta::parse(&format!(
                r#"{{"schema":"fp1","capital":{cap},"horizon_max_days":365,"data":{{"end_ms":1}}}}"#
            ))
            .unwrap()
        };
        assert_eq!(m("100").pool_key(false), m("100.0").pool_key(false));
    }

    #[test]
    fn calendars_run_to_the_last_complete_start_whatever_its_label() {
        let meta = Meta::parse(&format!(
            r#"{{"schema":"fp1","capital":100,"horizon_max_days":365,"data":{{"end_ms":{}}},"missing_columns":["t_200_ms"]}}"#,
            S + 19 * WEEK_MS + 30 * DAY_MS
        ))
        .unwrap();
        let side = |id: &str| -> Vec<Run> {
            (0..20)
                .map(|w| {
                    let mut r = run(0);
                    r.config_id = id.into();
                    r.start_ms = S + w * WEEK_MS;
                    r.t_liq_ms = (w % 3 == 0).then(|| r.start_ms + DAY_MS);
                    r
                })
                .collect()
        };
        let src = |id: &str| Source {
            name: id.into(),
            meta: meta.clone(),
            runs: side(id),
        };
        let labels: BTreeMap<Ms, String> = (0..20)
            .map(|w| (S + w * WEEK_MS, if w < 10 { "bull" } else { "bear" }.into()))
            .collect();
        let p = [("a".to_string(), "b".to_string())];
        let rep = build_report(&[src("a"), src("b")], &labels, &[30], &p, false, 1).unwrap();
        let t = &rep.tables[0];
        let bull = t.pairs.iter().find(|p| p.label == "bull").unwrap();
        assert_eq!(bull.weeks, Some(20));
        let cell = t.configs[0]
            .cells
            .iter()
            .find(|c| c.label == "bull")
            .unwrap();
        assert_eq!(cell.weeks, Some(20));
        // Without t_200_ms the killer list cannot say what came first.
        assert!(
            t.configs[0]
                .killers
                .iter()
                .flatten()
                .all(|k| k.before_doubling.is_none())
        );
    }

    #[test]
    fn files_name_their_gaps_and_refuse_malformed_rows() {
        let base = "schema,config_id,coins,start_ms,seed,provisional,t_liq_ms";
        let (_, absent) = parse_runs(&format!("{base}\nfp1,c,x,1,0,0,\n")).unwrap();
        assert!(absent.contains("t_ruin_ms") && absent.contains("eq_d90"));
        assert!(!absent.contains("t_liq_ms") && !absent.contains("data_end_ms"));
        assert!(
            parse_runs(&format!("{base}\nfp1,c,x,1,0,0\n")).is_err(),
            "short row"
        );
        assert!(
            parse_runs(&format!("{base}\nfp1,,x,1,0,0,\n")).is_err(),
            "empty config_id"
        );
        assert!(
            parse_runs(&format!("{base}\nfp1,c, ,1,0,0,\n")).is_err(),
            "empty coins"
        );
        let eq = "schema,config_id,coins,start_ms,seed,provisional,eq_d90";
        assert!(parse_runs(&format!("{eq}\nfp1,c,x,1,0,0,nan\n")).is_err());
        assert!(parse_runs(&format!("{eq}\nfp1,c,x,1,0,0,inf\n")).is_err());
        assert!(
            parse_runs(
                "schema,config_id,coins,start_ms,seed,provisional,fees_paid\nfp1,c,x,1,0,0,nan\n"
            )
            .is_err(),
            "a column the report does not read"
        );
        let m = |extra: &str| {
            Meta::parse(&format!(
                r#"{{"schema":"fp1","capital":100,"horizon_max_days":365,"data":{{"end_ms":1}}{extra}}}"#
            ))
        };
        assert!(m(r#","missing_columns":"t_liq_ms""#).is_err(), "not a list");
        assert!(
            m(r#","missing_columns":["t_liqms"]"#).is_err(),
            "unknown name"
        );
        assert!(m(r#","missing_columns":null"#).is_ok());
        let src = Source::parse(
            "s",
            r#"{"schema":"fp1","capital":100,"horizon_max_days":365,"data":{"end_ms":1}}"#,
            &format!("{base}\nfp1,c,x,1,0,0,\n"),
        )
        .unwrap();
        assert!(src.meta.missing.contains("t_200_ms"));
        assert!(src.meta.missing.contains("eq_d365"));
        let short = Source::parse(
            "s",
            r#"{"schema":"fp1","capital":100,"horizon_max_days":180,"data":{"end_ms":1}}"#,
            &format!("{base}\nfp1,c,x,1,0,0,\n"),
        )
        .unwrap();
        assert!(!short.meta.missing.contains("eq_d365"));
        let ninety = Source::parse(
            "s",
            r#"{"schema":"fp1","capital":100,"horizon_max_days":90,"data":{"end_ms":1}}"#,
            &format!("{base}\nfp1,c,x,1,0,0,\n"),
        )
        .unwrap();
        assert!(!ninety.meta.missing.contains("eq_d180") && ninety.meta.missing.contains("eq_d90"));
    }

    #[test]
    fn tables_do_not_depend_on_file_order_and_null_is_absent() {
        let m = |jitter: &str, extra: &str| {
            Meta::parse(&format!(
                r#"{{"schema":"fp1","capital":100,"horizon_max_days":365,"data":{{"end_ms":{}}},"jitter":{jitter}{extra}}}"#,
                S + 400 * DAY_MS
            ))
            .unwrap()
        };
        let standard = r#"{"kind":"first_leg_price","half_width":0.0005,"hash":"blake2b-8"}"#;
        let odd = r#"{"kind":"first_leg_price","half_width":0.001,"hash":"blake2b-8"}"#;
        let src = |name: &str, meta: Meta, seeds: u64| Source {
            name: name.into(),
            meta,
            runs: (0..seeds)
                .map(|s| {
                    let mut r = run(s);
                    r.config_id = name.into();
                    r
                })
                .collect(),
        };
        let files = || {
            vec![
                src("plain", m(r#"{"kind":"none"}"#, ""), 1),
                src("odd", m(odd, ""), 3),
                src("std", m(standard, r#","slippage":null"#), 3),
                src("empty", m(standard, ""), 0),
            ]
        };
        let tables = |v: Vec<Source>| -> BTreeSet<Vec<String>> {
            build_report(&v, &BTreeMap::new(), &[90], &[], false, 1)
                .unwrap()
                .tables
                .iter()
                .map(|t| t.configs.iter().map(|c| c.config_id.clone()).collect())
                .collect()
        };
        let forward = tables(files());
        let mut reversed = files();
        reversed.reverse();
        assert_eq!(forward, tables(reversed));
        assert_eq!(forward.len(), 2, "a file without runs prints no table");
        assert!(forward.contains(&vec!["plain".to_string(), "std".to_string()]));
        assert_eq!(
            m(standard, r#","slippage":null"#).pool_key(true),
            m(standard, "").pool_key(true)
        );
        assert!(
            m(standard, "")
                .footnotes(true)
                .contains(&"slippage not declared".to_string())
        );
    }

    #[test]
    fn a_run_own_data_end_decides_completeness() {
        let meta = meta_until(day(400));
        let mut r = run(0);
        r.data_end_ms = Some(day(89));
        assert!(!complete(&r, 90, data_end(&r, &meta)));
        r.data_end_ms = Some(day(90));
        assert!(complete(&r, 90, data_end(&r, &meta)));
        let refs = [(&r, &meta)];
        let c = cell(&refs, 100.0, None, ("c", "x", "all", 180), false, 1);
        assert_eq!((c.complete, c.incomplete), (0, 1));
    }

    #[test]
    fn cells_without_seed_zero_or_starts_print_n_a() {
        let runs: Vec<Run> = (0..4)
            .map(|w| {
                let mut r = run(1);
                r.start_ms = S + w * WEEK_MS;
                r.t_liq_ms = Some(r.start_ms + DAY_MS);
                r
            })
            .collect();
        let meta = meta_until(day(400));
        let refs: Vec<Dated> = runs.iter().map(|r| (r, &meta)).collect();
        let c = cell(&refs, 100.0, None, ("c", "x", "all", 90), false, 1);
        assert_eq!(c.metrics[&Metric::Liquidated].seed0, None);
        assert_eq!(c.metrics[&Metric::Liquidated].mean, Some(1.0));
        assert_eq!((c.liq_dates_seed0, c.liq_dates_all), (None, Some(4)));
        let short = meta_until(day(10));
        let refs: Vec<Dated> = runs.iter().map(|r| (r, &short)).collect();
        let c = cell(&refs, 100.0, None, ("c", "x", "all", 90), false, 1);
        assert_eq!(
            (c.complete, c.runs, c.provisional_share, c.liq_dates_all),
            (0, 0, None, None)
        );
        assert!(c.metrics.values().all(|s| s.value().is_none()));
    }

    #[test]
    fn a_doubled_run_without_the_day_equity_leaves_only_dead_unknown() {
        let meta = meta_until(day(400));
        let mut a = run(0);
        a.t_200_ms = Some(day(5));
        a.eq.clear();
        let mut b = run(0);
        b.start_ms = S + WEEK_MS;
        let refs = [(&a, &meta), (&b, &meta)];
        let c = cell(&refs, 100.0, None, ("c", "x", "all", 90), false, 1);
        assert_eq!((c.unsettled, c.dead_unknown), (0, 1));
        assert_eq!(c.metrics[&Metric::Dead].seed0, None);
        assert!((c.metrics[&Metric::Ev].seed0.unwrap() - 1.6).abs() < 1e-12);
    }

    #[test]
    fn cells_over_the_same_starts_draw_the_same_blocks() {
        let meta = meta_until(day(400));
        let mk = |id: &str, coins: &str| -> Vec<Run> {
            (0..12)
                .map(|w| {
                    let mut r = run(0);
                    r.config_id = id.into();
                    r.coins = coins.into();
                    r.start_ms = S + w * WEEK_MS;
                    if w % 3 == 0 {
                        r.t_200_ms = Some(r.start_ms + DAY_MS);
                    }
                    r
                })
                .collect()
        };
        let (a, b) = (mk("a", "ENA"), mk("b", "HYPE"));
        let ra: Vec<Dated> = a.iter().map(|r| (r, &meta)).collect();
        let rb: Vec<Dated> = b.iter().map(|r| (r, &meta)).collect();
        let cal = Calendar::of(a.iter().map(|r| r.start_ms)).unwrap();
        let ca = cell(&ra, 100.0, Some(&cal), ("a", "ENA", "all", 30), false, 1);
        let cb = cell(&rb, 100.0, Some(&cal), ("b", "HYPE", "bear", 30), false, 1);
        assert!(ca.intervals[&Metric::Doubled].lo.is_some());
        assert_eq!(ca.intervals, cb.intervals);
    }

    #[test]
    fn a_pair_interval_is_the_range_of_block_differences_and_swapping_flips_signs() {
        // Three one-week blocks (H = 7) with differences 0, 0 and 1.
        let meta = meta_until(day(400));
        let mk = |id: &str, doubled_week: Option<i64>| -> Vec<Run> {
            (0..3)
                .map(|w| {
                    let mut r = run(0);
                    r.config_id = id.into();
                    r.start_ms = S + w * WEEK_MS;
                    if Some(w) == doubled_week {
                        r.t_200_ms = Some(r.start_ms + DAY_MS);
                    }
                    r
                })
                .collect()
        };
        let (a, b) = (mk("a", Some(2)), mk("b", None));
        let ra: Vec<Dated> = a.iter().map(|r| (r, &meta)).collect();
        let rb: Vec<Dated> = b.iter().map(|r| (r, &meta)).collect();
        let cal = pair_calendar(&ra, &rb, 7).unwrap();
        assert_eq!(cal.weeks, 3);
        let ab = pair(&ra, &rb, 100.0, Some(&cal), ("", "all", 7), 1);
        let ba = pair(&rb, &ra, 100.0, Some(&cal), ("", "all", 7), 1);
        let (i, j) = (
            ab.intervals[&Metric::Doubled],
            ba.intervals[&Metric::Doubled],
        );
        assert_eq!(i.lo, Some(0.0));
        assert!((i.hi.unwrap() - 2.0 / 3.0).abs() < 1e-12);
        assert_eq!((j.lo, j.hi), (i.hi.map(|x| -x), i.lo.map(|x| -x)));
        assert_eq!((ab.weeks, ab.blocks), (Some(3), Some(3)));
    }

    #[test]
    fn pairs_count_weeks_from_the_first_common_start_and_use_common_seeds() {
        let meta = meta_until(day(400));
        let a: Vec<Run> = (0..6)
            .flat_map(|w| {
                (0..3).map(move |seed| {
                    let mut r = run(seed);
                    r.config_id = "a".into();
                    r.start_ms = S + w * WEEK_MS;
                    r
                })
            })
            .collect();
        let b: Vec<Run> = a
            .iter()
            .filter(|r| r.start_ms >= S + 2 * WEEK_MS)
            .filter(|r| !(r.start_ms == S + 3 * WEEK_MS && r.seed == 2))
            .cloned()
            .map(|mut r| {
                r.config_id = "b".into();
                r
            })
            .collect();
        let ra: Vec<Dated> = a.iter().map(|r| (r, &meta)).collect();
        let rb: Vec<Dated> = b.iter().map(|r| (r, &meta)).collect();
        let cal = pair_calendar(&ra, &rb, 90).unwrap();
        assert_eq!((cal.first_start_ms, cal.weeks), (S + 2 * WEEK_MS, 4));
        let p = pair(&ra, &rb, 100.0, Some(&cal), ("", "all", 90), 1);
        assert_eq!(
            (p.seeds.as_slice(), p.seeds_dropped.as_slice()),
            (&[1][..], &[2][..])
        );
        assert_eq!((p.pairs, p.starts), (Some(4), Some(4)));
        // A start complete in both that shares no seed leaves none common.
        let mut c = b.clone();
        c.retain(|r| !(r.start_ms == S + 4 * WEEK_MS && r.seed > 0));
        for r in c.iter_mut().filter(|r| r.start_ms == S + 4 * WEEK_MS) {
            r.seed = 7;
        }
        let rc: Vec<Dated> = c.iter().map(|r| (r, &meta)).collect();
        let p = pair(&ra, &rc, 100.0, Some(&cal), ("", "all", 90), 1);
        assert_eq!(
            (p.pairs, p.starts, p.table, p.seeds.len()),
            (None, None, None, 0)
        );
        assert_eq!((p.weeks, p.blocks), (None, None));
        let mut short = meta_until(day(400));
        short.horizon_max_days = 90;
        let rs: Vec<Dated> = b.iter().map(|r| (r, &short)).collect();
        let p = pair(&ra, &rs, 100.0, Some(&cal), ("", "all", 180), 1);
        assert_eq!((p.beyond_horizon, p.pairs, p.weeks), (Some(90), None, None));
        assert!(p.diff.is_empty() && p.intervals.is_empty());
    }

    #[test]
    fn pairs_compare_on_the_same_coins_and_pooling_counts_runs() {
        let mk = |id: &str, coins: &str, doubled: bool| -> Vec<Run> {
            (0..4)
                .map(|w| {
                    let mut r = run(0);
                    r.config_id = id.into();
                    r.coins = coins.into();
                    r.start_ms = S + w * WEEK_MS;
                    if doubled {
                        r.t_200_ms = Some(r.start_ms + DAY_MS);
                    }
                    r
                })
                .collect()
        };
        let mut runs = mk("a", "ENA", true);
        runs.extend(mk("a", "HYPE", false));
        runs.extend(mk("a", "SOL", false));
        runs.extend(mk("b", "ENA", false));
        runs.extend(mk("b", "HYPE", false));
        let src = || Source {
            name: "s".into(),
            meta: meta_until(day(400)),
            runs: runs.clone(),
        };
        let pairs = vec![("a".to_string(), "b".to_string())];
        let rep = build_report(&[src()], &BTreeMap::new(), &[90], &pairs, false, 1).unwrap();
        let ps = &rep.tables[0].pairs;
        let coins: Vec<&str> = ps.iter().map(|p| p.coins.as_str()).collect();
        assert_eq!(coins, ["ENA", "HYPE"]);
        assert_eq!(
            (ps[0].diff[&Metric::Doubled], ps[1].diff[&Metric::Doubled]),
            (1.0, 0.0)
        );
        let rep = build_report(&[src()], &BTreeMap::new(), &[90], &pairs, true, 1).unwrap();
        let a = rep.tables[0]
            .configs
            .iter()
            .find(|c| c.config_id == "a")
            .unwrap();
        assert_eq!(a.pooled_coins, ["ENA", "HYPE", "SOL"]);
        let c = &a.cells[0];
        assert_eq!(c.pooled_coins, ["ENA", "HYPE", "SOL"]);
        assert_eq!((c.coins.as_str(), c.complete, c.runs), (POOLED, 4, 12));
        assert!((c.metrics[&Metric::Doubled].seed0.unwrap() - 1.0 / 3.0).abs() < 1e-12);
        let p = &rep.tables[0].pairs[0];
        assert_eq!(
            (p.coins.as_str(), p.pairs, p.starts),
            (POOLED, Some(8), Some(4))
        );
        assert_eq!(p.compared_coins, ["ENA", "HYPE"]);
        assert!((p.diff[&Metric::Doubled] - 0.5).abs() < 1e-12);
    }

    #[test]
    fn a_horizon_beyond_the_simulated_one_prints_n_a() {
        let mut meta = meta_until(day(400));
        meta.horizon_max_days = 180;
        let mut r = run(0);
        r.t_200_ms = Some(day(5));
        let refs = [(&r, &meta)];
        let c = cell(&refs, 100.0, None, ("c", "x", "all", 365), false, 1);
        assert_eq!(c.beyond_horizon, Some(180));
        assert_eq!((c.complete, c.incomplete, c.runs), (0, 0, 0));
        let cal = Calendar::of([S]).unwrap();
        let c2 = cell(&refs, 100.0, Some(&cal), ("c", "x", "all", 365), false, 1);
        assert_eq!((c2.weeks, c2.blocks), (None, None));
        assert!(c.metrics.values().all(|s| s.value().is_none()));
        let c = cell(&refs, 100.0, None, ("c", "x", "all", 180), false, 1);
        assert_eq!((c.beyond_horizon, c.complete), (None, 1));
        let m = |extra: &str| {
            Meta::parse(&format!(
                r#"{{"schema":"fp1","capital":100,"data":{{"end_ms":1}}{extra}}}"#
            ))
        };
        assert!(m("").is_err(), "horizon_max_days is required");
        assert!(m(r#","horizon_max_days":180,"missing_columns":["coins"]"#).is_err());
    }

    #[test]
    fn headers_and_coins_are_checked() {
        assert!(
            parse_runs("schema,config_id,coins,start_ms,seed,provisional,seed\nfp1,c,x,1,0,0,0\n")
                .is_err(),
            "a column named twice"
        );
        assert!(
            parse_runs("schema,config_id,coins,start_ms,seed,provisional\nfp1,c,pooled,1,0,0\n")
                .is_err(),
            "pooled is reserved"
        );
    }

    #[test]
    fn a_seeded_file_without_jitter_has_a_table_of_its_own() {
        let m = |jitter: &str| {
            Meta::parse(&format!(
                r#"{{"schema":"fp1","capital":100,"horizon_max_days":365,"data":{{"end_ms":1}},"jitter":{jitter}}}"#
            ))
            .unwrap()
        };
        let standard = r#"{"kind":"first_leg_price","half_width":0.0005,"hash":"blake2b-8"}"#;
        let none = r#"{"kind":"none"}"#;
        assert_ne!(m(none).pool_key(true), m(standard).pool_key(true));
        assert_eq!(m(none).pool_key(false), m(standard).pool_key(true));
        assert!(
            m(none)
                .footnotes(true)
                .contains(&r#"jitter.kind = "none""#.to_string())
        );
    }

    #[test]
    fn missing_columns_are_missing_everywhere_and_order_does_not_matter() {
        let mut meta = meta_until(day(400));
        meta.missing = BTreeSet::from(["t_liq_ms".to_string(), "hourly_hours".to_string()]);
        let runs: Vec<Run> = (0..6)
            .map(|w| {
                let mut r = run(0);
                r.start_ms = S + w * WEEK_MS;
                r.t_liq_ms = Some(r.start_ms + DAY_MS);
                r.hourly_hours = Some(5);
                r.held_hours = Some(10);
                r.eq.insert(90, 100.0 + w as f64 / 7.0);
                r
            })
            .collect();
        let src = |runs: Vec<Run>| Source {
            name: "s".into(),
            meta: meta.clone(),
            runs,
        };
        let rep =
            build_report(&[src(runs.clone())], &BTreeMap::new(), &[90], &[], false, 1).unwrap();
        let c = &rep.tables[0].configs[0];
        assert_eq!(c.killers, None);
        assert_eq!(c.cells[0].hourly_share, None);
        let mut reversed = runs.clone();
        reversed.reverse();
        let rev = build_report(&[src(reversed)], &BTreeMap::new(), &[90], &[], false, 1).unwrap();
        assert_eq!(
            serde_json::to_string(&rep).unwrap(),
            serde_json::to_string(&rev).unwrap()
        );
    }

    #[test]
    fn a_pooled_cell_names_only_coins_with_complete_runs() {
        let mk = |coins: &str, end: Option<Ms>| -> Vec<Run> {
            (0..4)
                .map(|w| {
                    let mut r = run(0);
                    r.coins = coins.into();
                    r.start_ms = S + w * WEEK_MS;
                    r.data_end_ms = end;
                    r
                })
                .collect()
        };
        let mut runs = mk("ENA", None);
        runs.extend(mk("HYPE", Some(day(30))));
        let meta = meta_until(day(400));
        let refs: Vec<Dated> = runs.iter().map(|r| (r, &meta)).collect();
        let c = cell(&refs, 100.0, None, ("c", POOLED, "all", 90), true, 1);
        assert_eq!(c.pooled_coins, ["ENA"]);
        assert_eq!((c.runs, c.incomplete_runs), (4, 4));
    }

    #[test]
    fn a_pooled_pair_counts_weeks_from_a_start_both_have_on_one_coin() {
        let mk = |id: &str, coins: &str, from: i64| -> Vec<Run> {
            (from..8)
                .map(|w| {
                    let mut r = run(0);
                    r.config_id = id.into();
                    r.coins = coins.into();
                    r.start_ms = S + w * WEEK_MS;
                    r
                })
                .collect()
        };
        let mut a = mk("a", "ENA", 0);
        a.extend(mk("a", "HYPE", 3));
        let mut b = mk("b", "HYPE", 0);
        b.extend(mk("b", "SOL", 0));
        let meta = meta_until(day(400));
        let ra: Vec<Dated> = a.iter().map(|r| (r, &meta)).collect();
        let rb: Vec<Dated> = b.iter().map(|r| (r, &meta)).collect();
        let cal = pair_calendar(&ra, &rb, 90).unwrap();
        assert_eq!(cal.first_start_ms, S + 3 * WEEK_MS);
        let p = pair(&ra, &rb, 100.0, Some(&cal), (POOLED, "all", 90), 1);
        assert_eq!(p.compared_coins, ["HYPE"]);
        assert_eq!(p.pairs, Some(5));
    }

    #[test]
    fn pair_class_names_follow_the_classes() {
        for (i, k) in Class::ALL.iter().enumerate() {
            assert_eq!(PAIR_CLASSES[i], k.name());
            assert_eq!(class_index(Some(*k)), i);
        }
        assert_eq!(class_index(None), 4);
    }
}
