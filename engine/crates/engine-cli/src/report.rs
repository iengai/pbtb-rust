//! `pbtb-bt report` and `pbtb-bt regime-labels`: the reading side of
//! `docs/FIRST_PASSAGE.md`. The rules live in
//! `engine_core::usecase::first_passage`; this file reads files and prints.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use engine_core::domain::market::{DAY_MS, Ms};
use engine_core::usecase::first_passage::{
    Calendar, Cell, Class, Interval, Killer, Meta, Metric, Pairing, Rng, Run, SNAPSHOT_DAYS,
    SeedStat, cell, killers, pair, parse_labels, parse_runs, regime_labels,
};
use serde::Serialize;

/// Text of a file, gunzipped when it ends in `.gz`.
pub fn read_text(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    if path.extension().is_some_and(|e| e == "gz") {
        let mut s = String::new();
        flate2::read::MultiGzDecoder::new(&bytes[..])
            .read_to_string(&mut s)
            .with_context(|| format!("gunzip {}", path.display()))?;
        Ok(s)
    } else {
        String::from_utf8(bytes).with_context(|| format!("{} is not UTF-8", path.display()))
    }
}

/// The meta file of a runs file: `<name>.meta.json` beside it (for
/// `x.csv` or `x.csv.gz`), else `meta.json` in the same directory.
pub fn meta_path(runs: &Path) -> Option<PathBuf> {
    let name = runs.file_name()?.to_str()?;
    let stem = name
        .strip_suffix(".csv.gz")
        .or_else(|| name.strip_suffix(".csv"))
        .unwrap_or(name);
    let dir = runs.parent().unwrap_or(Path::new("."));
    [dir.join(format!("{stem}.meta.json")), dir.join("meta.json")]
        .into_iter()
        .find(|p| p.is_file())
}

struct Source {
    path: PathBuf,
    meta: Meta,
    runs: Vec<Run>,
}

#[derive(Serialize)]
struct ConfigReport {
    config_id: String,
    variants: Vec<String>,
    coins: Vec<String>,
    samples: Vec<String>,
    files: Vec<String>,
    cells: Vec<Cell>,
    killers: Vec<Killer>,
}

#[derive(Serialize)]
struct Table {
    footnotes: Vec<String>,
    configs: Vec<ConfigReport>,
    pairs: Vec<Pairing>,
}

#[derive(Serialize)]
struct Output {
    schema: &'static str,
    bootstrap_seed: u64,
    resamples: usize,
    first_label: Option<String>,
    tables: Vec<Table>,
}

pub struct ReportArgs<'a> {
    pub runs: &'a [PathBuf],
    pub metas: &'a [PathBuf],
    pub labels: Option<&'a Path>,
    pub horizons: &'a [u32],
    pub configs: &'a [String],
    pub pairs: &'a [String],
    pub json: bool,
    pub boot_seed: u64,
}

pub fn report(a: &ReportArgs) -> Result<()> {
    for h in a.horizons {
        if !SNAPSHOT_DAYS.contains(h) {
            bail!("horizon {h} is not a snapshot day ({SNAPSHOT_DAYS:?})");
        }
    }
    if !a.metas.is_empty() && a.metas.len() != a.runs.len() {
        bail!("give one --meta per --runs, or none");
    }
    let mut sources = Vec::new();
    for (i, path) in a.runs.iter().enumerate() {
        let mp = match a.metas.get(i) {
            Some(m) => m.clone(),
            None => meta_path(path)
                .with_context(|| format!("no meta file beside {}", path.display()))?,
        };
        let meta = Meta::parse(&read_text(&mp)?).map_err(anyhow::Error::msg)?;
        let mut runs = parse_runs(&read_text(path)?)
            .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
        if !a.configs.is_empty() {
            runs.retain(|r| a.configs.contains(&r.config_id));
        }
        sources.push(Source {
            path: path.clone(),
            meta,
            runs,
        });
    }
    let labels = match a.labels {
        Some(p) => parse_labels(&read_text(p)?).map_err(anyhow::Error::msg)?,
        None => BTreeMap::new(),
    };
    // The label of the latest start leads (the high-risk tier's rule).
    let first_label = labels.values().next_back().cloned();
    let mut order: Vec<String> = Vec::new();
    if let Some(l) = &first_label {
        order.push(l.clone());
    }
    for l in labels.values() {
        if !order.contains(l) {
            order.push(l.clone());
        }
    }
    order.push("all".into());

    // Files whose definitions agree share a table.
    let mut groups: Vec<(String, Vec<&Source>)> = Vec::new();
    for s in &sources {
        let key = s.meta.pool_key();
        match groups.iter_mut().find(|g| g.0 == key) {
            Some(g) => g.1.push(s),
            None => groups.push((key, vec![s])),
        }
    }
    let mut rng = Rng::new(a.boot_seed);
    let mut tables = Vec::new();
    let mut paired: BTreeSet<&String> = BTreeSet::new();
    for (_, group) in &groups {
        let mut footnotes: Vec<String> = Vec::new();
        for s in group {
            for f in s.meta.footnotes() {
                if !footnotes.contains(&f) {
                    footnotes.push(f);
                }
            }
        }
        // config -> runs with their file's meta.
        let mut by_config: BTreeMap<&str, Vec<(&Run, &Source)>> = BTreeMap::new();
        for s in group {
            for r in &s.runs {
                by_config.entry(&r.config_id).or_default().push((r, s));
            }
        }
        let mut configs = Vec::new();
        for (id, rows) in &by_config {
            configs.push(config_report(
                id, rows, &labels, &order, a.horizons, &mut rng,
            )?);
        }
        let mut pairs = Vec::new();
        for spec in a.pairs {
            let Some((ca, cb)) = spec.split_once(',') else {
                bail!("--pair takes A,B");
            };
            let (Some(ra), Some(rb)) = (by_config.get(ca), by_config.get(cb)) else {
                continue;
            };
            paired.insert(spec);
            let cal = Calendar::of(ra.iter().chain(rb.iter()).map(|(r, _)| r.start_ms))
                .context("no starts")?;
            for label in &order {
                let (va, vb) = (pick(ra, label, &labels), pick(rb, label, &labels));
                if va.is_empty() || vb.is_empty() {
                    continue;
                }
                for &h in a.horizons {
                    pairs.push(pair(
                        &va,
                        &vb,
                        (&ra[0].1.meta, &rb[0].1.meta),
                        &cal,
                        (label, h),
                        &mut rng,
                    ));
                }
            }
        }
        tables.push(Table {
            footnotes,
            configs,
            pairs,
        });
    }
    for spec in a.pairs {
        if !paired.contains(spec) {
            bail!("--pair {spec}: both configs must be in one table (same definitions)");
        }
    }
    let out = Output {
        schema: "fp1",
        bootstrap_seed: a.boot_seed,
        resamples: engine_core::usecase::first_passage::RESAMPLES,
        first_label,
        tables,
    };
    if a.json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        print!("{}", text(&out));
    }
    Ok(())
}

fn pick<'a>(
    rows: &[(&'a Run, &Source)],
    label: &str,
    labels: &BTreeMap<Ms, String>,
) -> Vec<&'a Run> {
    rows.iter()
        .filter(|(r, _)| has_label(r, label, labels))
        .map(|(r, _)| *r)
        .collect()
}

fn has_label(r: &Run, label: &str, labels: &BTreeMap<Ms, String>) -> bool {
    label == "all" || labels.get(&r.start_ms).is_some_and(|l| l == label)
}

fn config_report(
    id: &str,
    rows: &[(&Run, &Source)],
    labels: &BTreeMap<Ms, String>,
    order: &[String],
    horizons: &[u32],
    rng: &mut Rng,
) -> Result<ConfigReport> {
    let set = |f: fn(&Run) -> &String| -> Vec<String> {
        rows.iter()
            .map(|(r, _)| f(r).clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let files: Vec<String> = rows
        .iter()
        .map(|(_, s)| s.path.display().to_string())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    // One meta decides capital and data end: a config split over files
    // with different data ends would be judged on the earliest.
    let metas: Vec<&Meta> = rows.iter().map(|(_, s)| &s.meta).collect();
    let mut meta = metas[0].clone();
    meta.data_end_ms = metas.iter().map(|m| m.data_end_ms).min().unwrap_or(0);
    let cal = Calendar::of(rows.iter().map(|(r, _)| r.start_ms)).context("no starts")?;
    let mut seen = BTreeSet::new();
    for (r, _) in rows {
        if !seen.insert((r.start_ms, r.seed)) {
            bail!("{id}: start {} seed {} appears twice", r.start_ms, r.seed);
        }
    }
    let mut cells = Vec::new();
    for label in order {
        let runs: Vec<&Run> = rows
            .iter()
            .filter(|(r, _)| has_label(r, label, labels))
            .map(|(r, _)| *r)
            .collect();
        if runs.is_empty() {
            continue;
        }
        for &h in horizons {
            cells.push(cell(&runs, &meta, &cal, (id, label, h), rng));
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
        killers: killers(&all, &meta),
    })
}

fn pct(v: Option<f64>) -> String {
    v.map_or("-".into(), |x| format!("{:.1}%", x * 100.0))
}

fn num(v: Option<f64>) -> String {
    v.map_or("-".into(), |x| format!("{x:.3}"))
}

fn stat(m: Metric, s: &SeedStat, i: Option<&Interval>) -> String {
    let f = if m == Metric::Ev { num } else { pct };
    let mut out = format!("{:<10} s0 {:>6}", m.name(), f(s.seed0));
    if s.mean.is_some() {
        let _ = write!(
            out,
            "  seeds {:>6} [{} .. {}]",
            f(s.mean),
            f(s.min),
            f(s.max)
        );
    }
    if let Some(i) = i {
        match (i.lo, i.hi) {
            (Some(lo), Some(hi)) => {
                let _ = write!(out, "  90% {} .. {}", f(Some(lo)), f(Some(hi)));
            }
            _ => out.push_str("  90% n/a"),
        }
    }
    out
}

fn text(o: &Output) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "fp1 report; intervals: circular block bootstrap, {} resamples, seed {}",
        o.resamples, o.bootstrap_seed
    );
    for (n, t) in o.tables.iter().enumerate() {
        let _ = writeln!(s, "\n=== table {} ===", n + 1);
        for f in &t.footnotes {
            let _ = writeln!(s, "  note: {f}");
        }
        for c in &t.configs {
            let _ = writeln!(
                s,
                "\n## {}  variant {}  coins {}  sample {}",
                c.config_id,
                c.variants.join("|"),
                c.coins.join("|"),
                c.samples.join("|")
            );
            for cell in &c.cells {
                let _ = writeln!(
                    s,
                    "{} d{}: {} starts (+{} incomplete){}  provisional runs {}  hourly {}  blocks {}  liquidation dates {} (seed 0) / {}{}",
                    cell.label,
                    cell.horizon,
                    cell.complete,
                    cell.incomplete,
                    if cell.provisional { " PROVISIONAL" } else { "" },
                    pct(Some(cell.provisional_share)),
                    pct(cell.hourly_share),
                    cell.intervals.get(&Metric::Doubled).map_or(0, |i| i.blocks),
                    cell.liq_dates_seed0,
                    cell.liq_dates_all,
                    if cell.unreadable > 0 {
                        format!("  {} runs without that day's equity", cell.unreadable)
                    } else {
                        String::new()
                    },
                );
                for m in Metric::ALL {
                    if let Some(st) = cell.metrics.get(&m) {
                        let _ = writeln!(s, "    {}", stat(m, st, cell.intervals.get(&m)));
                    }
                }
            }
            if !c.killers.is_empty() {
                let _ = writeln!(s, "  killers (symbol, date: runs / starts / before 2x):");
                for k in &c.killers {
                    let _ = writeln!(
                        s,
                        "    {} {}: {} / {} / {}{}",
                        if k.symbol.is_empty() {
                            "(not recorded)"
                        } else {
                            &k.symbol
                        },
                        k.date,
                        k.runs,
                        k.starts,
                        k.before_doubling,
                        if k.fallback_margin {
                            "  (flat 2% margin)"
                        } else {
                            ""
                        }
                    );
                }
            }
        }
        for p in &t.pairs {
            let _ = writeln!(
                s,
                "\n## pair {} vs {}, {} d{}: {} pairs over {} starts, {} starts differ",
                p.a, p.b, p.label, p.horizon, p.pairs, p.starts, p.starts_differing
            );
            let _ = writeln!(
                s,
                "    A \\ B       {}",
                Class::ALL.map(|c| format!("{:>11}", c.name())).join("")
            );
            for (i, row) in p.table.iter().enumerate() {
                let _ = writeln!(
                    s,
                    "    {:<10} {}",
                    Class::ALL[i].name(),
                    row.map(|n| format!("{n:>11}")).join("")
                );
            }
            for (m, d) in &p.diff {
                let f = if *m == Metric::Ev { num } else { pct };
                let i = p.intervals.get(m);
                let iv = match i.and_then(|i| i.lo.zip(i.hi)) {
                    Some((lo, hi)) => format!("{} .. {}", f(Some(lo)), f(Some(hi))),
                    None => "n/a".into(),
                };
                let _ = writeln!(s, "    A - B {:<10} {:>7}  90% {iv}", m.name(), f(Some(*d)));
            }
        }
    }
    s
}

/// Mondays 00:00 UTC in `[from, to]`.
pub fn mondays(from: Ms, to: Ms) -> Vec<Ms> {
    // 1970-01-05 was a Monday.
    let first = 4 * DAY_MS;
    let week = 7 * DAY_MS;
    let mut t = first + (from - first).div_euclid(week) * week;
    if t < from {
        t += week;
    }
    let mut out = Vec::new();
    while t <= to {
        out.push(t);
        t += week;
    }
    out
}

/// BTC daily closes from hourly candles: a day counts when its 23:00 bar
/// exists, and its close is that bar's.
pub fn daily_closes(hourly: &[engine_core::domain::market::Candle]) -> (Vec<(Ms, f64)>, usize) {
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

pub fn labels_csv(daily: &[(Ms, f64)], starts: &[Ms]) -> String {
    let mut s = String::from("start_ms,date,btc_close_prev,sma200_prev,ratio,label\n");
    for l in regime_labels(daily, starts) {
        let _ = writeln!(
            s,
            "{},{},{},{:.6},{:.6},{}",
            l.start_ms, l.date, l.btc_close_prev, l.sma200_prev, l.ratio, l.label
        );
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mondays_start_on_or_after_the_first_day() {
        let jan8 = 1_704_672_000_000;
        assert_eq!(mondays(jan8, jan8 + 7 * DAY_MS), [jan8, jan8 + 7 * DAY_MS]);
        assert_eq!(mondays(jan8 + 1, jan8 + 7 * DAY_MS), [jan8 + 7 * DAY_MS]);
    }

    #[test]
    fn a_day_without_its_last_hour_is_left_out() {
        use engine_core::domain::market::Candle;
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
}
