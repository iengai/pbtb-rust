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
pub const RESAMPLES: usize = 2_000;
const WEEK_MS: Ms = 7 * DAY_MS;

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
}

/// What a records file says about how its runs were simulated.
#[derive(Clone, Debug, PartialEq)]
pub struct Meta {
    pub raw: Value,
    pub capital: f64,
    pub data_end_ms: Ms,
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
        let data_end_ms = raw["data"]["end_ms"]
            .as_i64()
            .ok_or("meta: data.end_ms missing")?;
        Ok(Meta {
            raw,
            capital,
            data_end_ms,
        })
    }

    /// The keys two files must agree on to share a table.
    pub fn pool_key(&self) -> String {
        let r = &self.raw;
        let mm = &r["maintenance_margin"];
        serde_json::json!([
            r["capital"],
            r["checks"],
            mm["kind"],
            mm["rate"],
            mm["fallback_rate"],
            r["fees"],
            r["funding"],
            r["slippage"],
            r["margin_refusal"],
            r["jitter"],
        ])
        .to_string()
    }

    /// Footnotes: non-conforming values, nonzero slippage, fallback-rate
    /// symbols, then the file's notes.
    pub fn footnotes(&self) -> Vec<String> {
        let r = &self.raw;
        let mut out = Vec::new();
        let mut want = |path: &str, v: &Value, ok: &str| {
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
        want(
            "checks.timed_entry",
            &r["checks"]["timed_entry"],
            "after_test",
        );
        want(
            "maintenance_margin.kind",
            &r["maintenance_margin"]["kind"],
            "tiers",
        );
        want("funding", &r["funding"], "history");
        want("margin_refusal", &r["margin_refusal"], "notional_cap");
        want("jitter.kind", &r["jitter"]["kind"], "first_leg_price");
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

fn opt<T: std::str::FromStr>(cell: &str) -> Result<Option<T>, String> {
    let c = cell.trim();
    if c.is_empty() {
        return Ok(None);
    }
    c.parse().map(Some).map_err(|_| format!("bad value {c:?}"))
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

/// Parses `runs.csv` text. Columns the report does not use are ignored.
pub fn parse_runs(text: &str) -> Result<Vec<Run>, String> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header = split_csv(
        lines
            .next()
            .ok_or("runs: empty file")?
            .trim_start_matches('\u{feff}'),
    );
    let col: BTreeMap<&str, usize> = header
        .iter()
        .enumerate()
        .map(|(i, h)| (h.trim(), i))
        .collect();
    for need in ["schema", "config_id", "start_ms", "seed"] {
        if !col.contains_key(need) {
            return Err(format!("runs: column {need} missing"));
        }
    }
    let mut out = Vec::new();
    for (n, line) in lines.enumerate() {
        let cells = split_csv(line);
        let get = |k: &str| {
            col.get(k)
                .and_then(|&i| cells.get(i))
                .map_or("", |s| s.as_str())
        };
        let at = |e: String| format!("runs row {}: {e}", n + 2);
        if get("schema") != SCHEMA {
            return Err(at(format!("schema is not {SCHEMA}")));
        }
        let mut eq = BTreeMap::new();
        for d in SNAPSHOT_DAYS {
            if let Some(v) = opt::<f64>(get(&format!("eq_d{d}"))).map_err(at)? {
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
        out.push(Run {
            variant: get("variant").to_string(),
            config_id: get("config_id").to_string(),
            coins: get("coins").to_string(),
            sample: get("sample").to_string(),
            leverage: opt(get("leverage")).map_err(at)?,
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
            min_eq_pre200: opt(get("min_eq_pre200")).map_err(at)?,
            entries: uint("entries").map_err(at)?,
            killer: Some(get("killer").to_string()).filter(|s| !s.is_empty()),
            killer_entry_ms: opt_int(get("killer_entry_ms")).map_err(at)?,
            killer_loss: opt(get("killer_loss")).map_err(at)?,
            held_hours: uint("held_hours").map_err(at)?,
            hourly_hours: uint("hourly_hours").map_err(at)?,
            provisional: get("provisional").trim() == "1",
        });
    }
    Ok(out)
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

/// What a complete run gives at horizon `h` days.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outcome {
    pub class: Class,
    pub dead: bool,
    pub dipped: bool,
    pub ev: f64,
}

/// Whether the data cover `h` days from the run's start (section 5).
pub fn complete(run: &Run, h: u32, data_end_ms: Ms) -> bool {
    data_end_ms >= run.start_ms + Ms::from(h) * DAY_MS
}

/// Section 6 for a complete run. `None` when the run lacks the equity of
/// day `h` and neither event settles it.
pub fn outcome(run: &Run, h: u32, capital: f64) -> Option<Outcome> {
    let t = run.start_ms + Ms::from(h) * DAY_MS;
    let liq = run.t_liq_ms.filter(|&l| l < t);
    let doubled = run
        .t_200_ms
        .is_some_and(|d| d < t && run.t_liq_ms.is_none_or(|l| d < l));
    let eq = if liq.is_some() {
        Some(0.0)
    } else {
        run.eq.get(&h).copied()
    };
    let floor = 0.25 * capital;
    let class = if doubled {
        Class::Doubled
    } else if liq.is_some() {
        Class::Liquidated
    } else if eq? < floor {
        Class::Ruined
    } else {
        Class::Open
    };
    let eq_h = eq.unwrap_or(0.0);
    let dead = liq.is_some() || eq.is_some_and(|e| e < floor);
    let dipped = run
        .t_ruin_ms
        .is_some_and(|r| r < t && run.t_200_ms.is_none_or(|d| r < d));
    let ev = match class {
        Class::Doubled => 2.0,
        Class::Liquidated => 0.0,
        _ => eq_h / capital,
    };
    Some(Outcome {
        class,
        dead,
        dipped,
        ev,
    })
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

    pub fn of(self, o: &Outcome) -> f64 {
        let b = |x: bool| if x { 1.0 } else { 0.0 };
        match self {
            Metric::Doubled => b(o.class == Class::Doubled),
            Metric::Liquidated => b(o.class == Class::Liquidated),
            Metric::Ruined => b(o.class == Class::Ruined),
            Metric::Open => b(o.class == Class::Open),
            Metric::Dead => b(o.dead),
            Metric::Dipped => b(o.dipped),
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
    /// The stream of one interval: `seed` mixed with a key naming the
    /// interval, so a cell's bounds do not depend on what else is reported.
    pub fn keyed(seed: u64, key: &str) -> Rng {
        // FNV-1a.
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
    pub label: String,
    pub horizon: u32,
    pub complete: usize,
    pub incomplete: usize,
    pub provisional_share: f64,
    pub hourly_share: Option<f64>,
    pub provisional: bool,
    pub metrics: BTreeMap<Metric, SeedStat>,
    pub intervals: BTreeMap<Metric, Interval>,
    pub liq_dates_seed0: usize,
    pub liq_dates_all: usize,
    /// Runs whose equity of the day was missing although the data cover it.
    pub unreadable: usize,
}

/// Per start: the values of seeds >= 1, and seed 0's.
type BySeed = BTreeMap<Ms, (Vec<f64>, Option<f64>)>;
/// (config id, killer symbol, UTC day number) of a liquidation.
type KillerKey = (String, String, Ms);

fn mean(v: &[f64]) -> Option<f64> {
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
}

/// The value of each start for `m`: its mean over seeds >= 1, or seed 0.
fn start_values(outs: &[(&Run, Outcome)], m: Metric) -> Vec<(Ms, f64)> {
    let mut by: BySeed = BTreeMap::new();
    for (r, o) in outs {
        let e = by.entry(r.start_ms).or_default();
        if r.seed == 0 {
            e.1 = Some(m.of(o));
        } else {
            e.0.push(m.of(o));
        }
    }
    by.into_iter()
        .filter_map(|(s, (seeded, zero))| mean(&seeded).or(zero).map(|v| (s, v)))
        .collect()
}

fn seed_stat(outs: &[(&Run, Outcome)], m: Metric) -> SeedStat {
    let mut per: BTreeMap<u64, Vec<f64>> = BTreeMap::new();
    for (r, o) in outs {
        per.entry(r.seed).or_default().push(m.of(o));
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

/// A run and the end of its own file's data.
pub type Dated<'a> = (&'a Run, Ms);

/// One cell over `runs` (already narrowed to one config and label).
/// Intervals draw from `Rng::keyed(boot_seed, ...)`.
fn cell(
    runs: &[Dated],
    capital: f64,
    cal: &Calendar,
    (config_id, label, h): (&str, &str, u32),
    boot_seed: u64,
) -> Cell {
    let mut outs = Vec::new();
    let mut incomplete = BTreeSet::new();
    let mut unreadable = 0;
    for &(r, end) in runs {
        if !complete(r, h, end) {
            incomplete.insert(r.start_ms);
            continue;
        }
        match outcome(r, h, capital) {
            Some(o) => outs.push((r, o)),
            None => unreadable += 1,
        }
    }
    let starts: BTreeSet<Ms> = outs.iter().map(|(r, _)| r.start_ms).collect();
    let n = outs.len().max(1) as f64;
    let provisional_runs = outs.iter().filter(|(r, _)| r.provisional).count();
    let hourly: Vec<f64> = outs
        .iter()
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
        .map(|&m| {
            let mut rng = Rng::keyed(boot_seed, &format!("{config_id}|{label}|{h}|{}", m.name()));
            (m, block_interval(&start_values(&outs, m), cal, h, &mut rng))
        })
        .collect();
    let t_of = |r: &Run| r.start_ms + Ms::from(h) * DAY_MS;
    let liq_dates = |seed0: bool| {
        outs.iter()
            .filter(|(r, _)| !seed0 || r.seed == 0)
            .filter_map(|(r, _)| r.t_liq_ms.filter(|&l| l < t_of(r)).map(utc_date))
            .collect::<BTreeSet<_>>()
            .len()
    };
    Cell {
        config_id: config_id.to_string(),
        label: label.to_string(),
        horizon: h,
        complete: starts.len(),
        incomplete: incomplete.difference(&starts).count(),
        provisional_share: provisional_runs as f64 / n,
        hourly_share: mean(&hourly),
        provisional: provisional_runs > 0,
        metrics,
        intervals,
        liq_dates_seed0: liq_dates(true),
        liq_dates_all: liq_dates(false),
        unreadable,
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
    pub before_doubling: usize,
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
fn killers(runs: &[&Run], fallback: &BTreeSet<String>) -> Vec<Killer> {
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
                before_doubling: before,
            },
        )
        .collect()
}

/// Section 8.3: two configurations paired by (start, seed).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Pairing {
    pub a: String,
    pub b: String,
    pub label: String,
    pub horizon: u32,
    pub pairs: usize,
    pub starts: usize,
    /// `table[i][j]`: runs of class `Class::ALL[i]` in A and `Class::ALL[j]` in B.
    pub table: [[usize; 4]; 4],
    pub starts_differing: usize,
    pub diff: BTreeMap<Metric, f64>,
    pub intervals: BTreeMap<Metric, Interval>,
}

fn class_index(c: Class) -> usize {
    Class::ALL.iter().position(|&x| x == c).unwrap_or(3)
}

/// Pairs `a` and `b` (each one config, one label) at horizon `h`.
fn pair(
    a: &[Dated],
    b: &[Dated],
    capital: f64,
    cal: &Calendar,
    (label, h): (&str, u32),
    boot_seed: u64,
) -> Pairing {
    let index = |runs: &[Dated]| -> BTreeMap<(Ms, u64), Outcome> {
        runs.iter()
            .filter(|(r, end)| complete(r, h, *end))
            .filter_map(|(r, _)| outcome(r, h, capital).map(|o| ((r.start_ms, r.seed), o)))
            .collect()
    };
    let (ia, ib) = (index(a), index(b));
    let name = |runs: &[Dated]| {
        runs.first()
            .map(|r| r.0.config_id.clone())
            .unwrap_or_default()
    };
    let (na, nb) = (name(a), name(b));
    let mut table = [[0; 4]; 4];
    let mut differ = BTreeSet::new();
    let mut starts = BTreeSet::new();
    let mut per: BTreeMap<Metric, BySeed> = BTreeMap::new();
    let mut pairs = 0;
    for (k, oa) in &ia {
        let Some(ob) = ib.get(k) else { continue };
        pairs += 1;
        starts.insert(k.0);
        table[class_index(oa.class)][class_index(ob.class)] += 1;
        if oa.class != ob.class {
            differ.insert(k.0);
        }
        for m in Metric::INTERVAL {
            let e = per.entry(m).or_default().entry(k.0).or_default();
            let d = m.of(oa) - m.of(ob);
            if k.1 == 0 {
                e.1 = Some(d);
            } else {
                e.0.push(d);
            }
        }
    }
    let mut diff = BTreeMap::new();
    let mut intervals = BTreeMap::new();
    for (m, by_start) in per {
        let values: Vec<(Ms, f64)> = by_start
            .into_iter()
            .filter_map(|(s, (seeded, zero))| mean(&seeded).or(zero).map(|v| (s, v)))
            .collect();
        let vs: Vec<f64> = values.iter().map(|v| v.1).collect();
        diff.insert(m, mean(&vs).unwrap_or(0.0));
        let mut rng = Rng::keyed(boot_seed, &format!("{na}|{nb}|{label}|{h}|{}", m.name()));
        intervals.insert(m, block_interval(&values, cal, h, &mut rng));
    }
    Pairing {
        a: na,
        b: nb,
        label: label.to_string(),
        horizon: h,
        pairs,
        starts: starts.len(),
        table,
        starts_differing: differ.len(),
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
/// sorted. A start without the day before it, or without 200 completed
/// days, gets no row.
pub fn regime_labels(daily: &[(Ms, f64)], starts: &[Ms]) -> Vec<Label> {
    let mut out = Vec::new();
    for &s in starts {
        // Completed days: those whose bar closed by the start.
        let done = daily.partition_point(|&(d, _)| d + DAY_MS <= s);
        if done < 200 {
            continue;
        }
        let last = &daily[done - 200..done];
        if last[199].0 != s - DAY_MS {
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

#[derive(Clone, Debug, Serialize)]
pub struct ConfigReport {
    pub config_id: String,
    pub variants: Vec<String>,
    pub coins: Vec<String>,
    pub samples: Vec<String>,
    pub files: Vec<String>,
    pub cells: Vec<Cell>,
    pub killers: Vec<Killer>,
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

/// The runs of `label`, each with its own file's data end.
fn pick<'a>(
    rows: &[(&'a Run, &Source)],
    label: &str,
    labels: &BTreeMap<Ms, String>,
) -> Vec<Dated<'a>> {
    rows.iter()
        .filter(|(r, _)| has_label(r, label, labels))
        .map(|(r, s)| (*r, s.meta.data_end_ms))
        .collect()
}

fn config_report(
    id: &str,
    rows: &[(&Run, &Source)],
    labels: &BTreeMap<Ms, String>,
    order: &[String],
    horizons: &[u32],
    boot_seed: u64,
) -> Result<ConfigReport, String> {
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
    let cal = Calendar::of(rows.iter().map(|(r, _)| r.start_ms)).ok_or("no starts")?;
    let mut cells = Vec::new();
    for label in order {
        let runs = pick(rows, label, labels);
        if runs.is_empty() {
            continue;
        }
        for &h in horizons {
            cells.push(cell(&runs, capital, &cal, (id, label, h), boot_seed));
        }
    }
    let all: Vec<&Run> = rows.iter().map(|(r, _)| *r).collect();
    Ok(ConfigReport {
        config_id: id.to_string(),
        variants: set(|r| &r.variant),
        coins: set(|r| &r.coins),
        samples: set(|r| &r.sample),
        files,
        cells,
        killers: killers(&all, &fallback),
    })
}

/// The standard report (section 7) and the pairings of section 8.3 over
/// `sources`. Files share a table only when their pool keys agree; a
/// pair must name two configs of one table; a (start, seed) may appear
/// once per config.
pub fn build_report(
    sources: &[Source],
    labels: &BTreeMap<Ms, String>,
    horizons: &[u32],
    pairs: &[(String, String)],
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
    let mut groups: Vec<(String, Vec<&Source>)> = Vec::new();
    for s in sources {
        let key = s.meta.pool_key();
        match groups.iter_mut().find(|g| g.0 == key) {
            Some(g) => g.1.push(s),
            None => groups.push((key, vec![s])),
        }
    }
    let mut tables = Vec::new();
    let mut paired = BTreeSet::new();
    for (_, group) in &groups {
        let mut footnotes: Vec<String> = Vec::new();
        for s in group {
            for f in s.meta.footnotes() {
                if !footnotes.contains(&f) {
                    footnotes.push(f);
                }
            }
        }
        let mut by_config: BTreeMap<&str, Vec<(&Run, &Source)>> = BTreeMap::new();
        for s in group {
            for r in &s.runs {
                by_config.entry(&r.config_id).or_default().push((r, *s));
            }
        }
        for (id, rows) in &by_config {
            let mut seen = BTreeSet::new();
            for (r, _) in rows {
                if !seen.insert((r.start_ms, r.seed)) {
                    return Err(format!(
                        "{id}: start {} seed {} appears twice",
                        r.start_ms, r.seed
                    ));
                }
            }
        }
        let mut configs = Vec::new();
        for (id, rows) in &by_config {
            configs.push(config_report(
                id, rows, labels, &order, horizons, boot_seed,
            )?);
        }
        let mut out_pairs = Vec::new();
        for (ca, cb) in pairs {
            let (Some(ra), Some(rb)) = (by_config.get(ca.as_str()), by_config.get(cb.as_str()))
            else {
                continue;
            };
            paired.insert((ca, cb));
            let capital = ra[0].1.meta.capital;
            let cal = Calendar::of(ra.iter().chain(rb.iter()).map(|(r, _)| r.start_ms))
                .ok_or("no starts")?;
            for label in &order {
                let (va, vb) = (pick(ra, label, labels), pick(rb, label, labels));
                if va.is_empty() || vb.is_empty() {
                    continue;
                }
                for &h in horizons {
                    out_pairs.push(pair(&va, &vb, capital, &cal, (label, h), boot_seed));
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
                "pair {ca},{cb}: both configs must be in one table (same definitions)"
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

/// Days of BTC history to load before the first start: the 200 closes
/// `regime_labels` needs, plus room for days without their 23:00 bar.
pub const LABEL_LOOKBACK_DAYS: i64 = 210;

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

    #[test]
    fn classes_follow_the_first_event_and_a_tie_is_liquidated() {
        let mut r = run(0);
        assert_eq!(outcome(&r, 90, 100.0).unwrap().class, Class::Open);
        r.t_200_ms = Some(day(10));
        assert_eq!(outcome(&r, 90, 100.0).unwrap().class, Class::Doubled);
        r.t_liq_ms = Some(day(10));
        let o = outcome(&r, 90, 100.0).unwrap();
        assert_eq!((o.class, o.dead, o.ev), (Class::Liquidated, true, 0.0));
        r.t_liq_ms = Some(day(50));
        let o = outcome(&r, 90, 100.0).unwrap();
        assert_eq!(
            (o.class, o.dead, o.ev),
            (Class::Doubled, true, 2.0),
            "dead without cashing out"
        );
        assert_eq!(outcome(&r, 30, 100.0).unwrap().class, Class::Doubled);
        r.t_200_ms = None;
        r.eq.insert(30, 20.0);
        let o = outcome(&r, 30, 100.0).unwrap();
        assert_eq!((o.class, o.dead), (Class::Ruined, true));
        assert!((o.ev - 0.2).abs() < 1e-12);
        // An event at the horizon's own instant is outside it.
        let mut r = run(0);
        r.t_200_ms = Some(day(90));
        assert_eq!(outcome(&r, 90, 100.0).unwrap().class, Class::Open);
    }

    #[test]
    fn a_fall_below_a_quarter_counts_as_a_dip_only_before_doubling() {
        let mut r = run(0);
        r.t_ruin_ms = Some(day(5));
        assert!(outcome(&r, 90, 100.0).unwrap().dipped);
        r.t_200_ms = Some(day(3));
        assert!(!outcome(&r, 90, 100.0).unwrap().dipped);
    }

    #[test]
    fn incomplete_windows_are_left_out() {
        let r = run(0);
        assert!(complete(&r, 90, day(90)));
        assert!(!complete(&r, 90, day(90) - 1));
    }

    #[test]
    fn the_four_classes_add_up_to_the_starts() {
        let meta = Meta {
            raw: Value::Null,
            capital: 100.0,
            data_end_ms: day(400),
        };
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
        let refs: Vec<Dated> = runs.iter().map(|r| (r, meta.data_end_ms)).collect();
        let cal = Calendar::of(runs.iter().map(|r| r.start_ms)).unwrap();
        let c = cell(&refs, meta.capital, &cal, ("c", "all", 90), 1);
        assert_eq!(c.complete, 40);
        let sum: f64 = Class::ALL
            .iter()
            .map(|k| {
                let m = Metric::ALL[class_index(*k)];
                c.metrics[&m].seed0.unwrap()
            })
            .sum();
        assert!((sum - 1.0).abs() < 1e-12);
        assert!(c.intervals[&Metric::Doubled].lo.is_some());
        assert_eq!(c.intervals[&Metric::Doubled].blocks, 40usize.div_ceil(13));
        let again = cell(&refs, meta.capital, &cal, ("c", "all", 90), 1);
        assert_eq!(c, again, "same input, same output");
        // A run whose own data stop short is incomplete, whatever the others' end.
        let mut short = refs.clone();
        short[0].1 = S;
        let c2 = cell(&short, meta.capital, &cal, ("c", "all", 90), 1);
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
    }

    #[test]
    fn rows_parse_with_empty_cells_and_whole_floats() {
        let text = "schema,config_id,start_ms,seed,t_200_ms,eq_d90,provisional,killer\n\
                    fp1,c,1704672000000,2,1705000000000.0,,1,\"ENA\"\n";
        let r = parse_runs(text).unwrap();
        assert_eq!(r[0].seed, 2);
        assert_eq!(r[0].t_200_ms, Some(1_705_000_000_000));
        assert!(r[0].eq.is_empty() && r[0].provisional);
        assert_eq!(r[0].killer.as_deref(), Some("ENA"));
        assert!(parse_runs("schema,config_id,start_ms,seed\nfp0,c,1,0\n").is_err());
        assert!(parse_runs("schema,config_id,start_ms,seed\nfp1,c,1,-1\n").is_err());
    }

    #[test]
    fn pairs_count_the_starts_that_change_class() {
        let meta = Meta {
            raw: Value::Null,
            capital: 100.0,
            data_end_ms: day(400),
        };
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
        let end = meta.data_end_ms;
        let ra: Vec<Dated> = a.iter().map(|r| (r, end)).collect();
        let mut rb: Vec<Dated> = b.iter().map(|r| (r, end)).collect();
        let cal = Calendar::of(a.iter().map(|r| r.start_ms)).unwrap();
        let p = pair(&ra, &rb, 100.0, &cal, ("all", 90), 1);
        assert_eq!((p.pairs, p.starts_differing), (10, 1));
        assert_eq!(p.table[0][0], 9);
        assert_eq!(p.table[0][1], 1);
        assert!((p.diff[&Metric::Doubled] - 0.1).abs() < 1e-12);
        // A start whose B data stop short is not paired.
        rb[3].1 = S;
        let p = pair(&ra, &rb, 100.0, &cal, ("all", 90), 1);
        assert_eq!((p.pairs, p.starts_differing), (9, 0));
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
                r#"{{"schema":"fp1","capital":100,"data":{{"end_ms":{}}},"maintenance_margin":{{"kind":"tiers","fallback_rate":{rate}}}}}"#,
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
        assert!(build_report(&[src("a", 0.02, 2)], &none, &[90], &[], 1).is_err());
        let two = [src("a", 0.02, 1), src("b", 0.03, 1)];
        let rep = build_report(&two, &none, &[90], &[], 1).unwrap();
        assert_eq!(rep.tables.len(), 2, "different fallback rates never pool");
        let p = [("a".to_string(), "b".to_string())];
        assert!(build_report(&two, &none, &[90], &p, 1).is_err());
        assert!(build_report(&two, &none, &[45], &[], 1).is_err());
    }

    #[test]
    fn the_latest_start_label_leads() {
        let l: BTreeMap<Ms, String> =
            [(1, "bull".into()), (2, "bear".into()), (3, "bull".into())].into();
        assert_eq!(label_order(&l).1, ["bull", "bear", "all"]);
    }
}
