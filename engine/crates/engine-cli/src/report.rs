//! `pbtb-bt report` and `pbtb-bt regime-labels`: the reading side of
//! `docs/FIRST_PASSAGE.md`. The rules live in
//! `engine_core::usecase::first_passage`; this file reads files and prints.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use engine_core::usecase::first_passage::{
    Interval, Meta, Metric, Report, SeedStat, Source, build_report, parse_labels, parse_runs,
};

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

pub struct ReportArgs<'a> {
    pub runs: &'a [PathBuf],
    pub metas: &'a [PathBuf],
    pub labels: Option<&'a Path>,
    pub horizons: &'a [u32],
    pub configs: &'a [String],
    pub coins: &'a [String],
    pub pairs: &'a [String],
    pub json: bool,
    pub boot_seed: u64,
}

pub fn report(a: &ReportArgs) -> Result<()> {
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
        if !a.coins.is_empty() {
            runs.retain(|r| a.coins.contains(&r.coins));
        }
        sources.push(Source {
            name: path.display().to_string(),
            meta,
            runs,
        });
    }
    let labels = match a.labels {
        Some(p) => parse_labels(&read_text(p)?).map_err(anyhow::Error::msg)?,
        None => BTreeMap::new(),
    };
    let mut pairs = Vec::new();
    for spec in a.pairs {
        let Some((x, y)) = spec.split_once(',') else {
            bail!("--pair takes A,B");
        };
        pairs.push((x.to_string(), y.to_string()));
    }
    let out = build_report(&sources, &labels, a.horizons, &pairs, a.boot_seed)
        .map_err(anyhow::Error::msg)?;
    if a.json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        print!("{}", text(&out));
    }
    Ok(())
}

fn pct(v: Option<f64>) -> String {
    v.map_or("n/a".into(), |x| format!("{:.1}%", x * 100.0))
}

fn num(v: Option<f64>) -> String {
    v.map_or("n/a".into(), |x| format!("{x:.3}"))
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

/// Rows and columns of a pairing table.
const CLASS_NAMES: [&str; 5] = ["doubled", "liquidated", "ruined", "open", "unsettled"];

fn text(o: &Report) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "fp1 report; intervals: circular block bootstrap, {} resamples, RNG from each cell's runs and seed {}",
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
                c.coins,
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
                    if cell.unsettled > 0 {
                        format!("\n    unsettled (ruined or open): {} runs", cell.unsettled)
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
                            "  (fallback margin rate)"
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
                "\n## pair {} vs {} on {}, {} d{}: {} pairs over {} starts, {} starts differ",
                p.a, p.b, p.coins, p.label, p.horizon, p.pairs, p.starts, p.starts_differing
            );
            let _ = writeln!(
                s,
                "    A \\ B       {}",
                CLASS_NAMES.map(|c| format!("{c:>11}")).join("")
            );
            for (i, row) in p.table.iter().enumerate() {
                let _ = writeln!(
                    s,
                    "    {:<10} {}",
                    CLASS_NAMES[i],
                    row.map(|n| format!("{n:>11}")).join("")
                );
            }
            for m in Metric::INTERVAL {
                let f = if m == Metric::Ev { num } else { pct };
                let d = p.diff.get(&m).copied();
                let i = p.intervals.get(&m);
                let iv = match i.and_then(|i| i.lo.zip(i.hi)) {
                    Some((lo, hi)) => format!("{} .. {}", f(Some(lo)), f(Some(hi))),
                    None => "n/a".into(),
                };
                let _ = writeln!(s, "    A - B {:<10} {:>7}  90% {iv}", m.name(), f(d));
            }
        }
    }
    s
}
