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
    Cell, Interval, Metric, PAIR_CLASSES, Report, SeedStat, Source, build_report, parse_labels,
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
    pub pool_coins: bool,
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
        let mut src = Source::parse(
            &path.display().to_string(),
            &read_text(&mp)?,
            &read_text(path)?,
        )
        .map_err(anyhow::Error::msg)?;
        if !a.configs.is_empty() {
            src.runs.retain(|r| a.configs.contains(&r.config_id));
        }
        if !a.coins.is_empty() {
            src.runs.retain(|r| a.coins.contains(&r.coins));
        }
        sources.push(src);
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
    let out = build_report(
        &sources,
        &labels,
        a.horizons,
        &pairs,
        a.pool_coins,
        a.boot_seed,
    )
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

fn opt_count(v: Option<usize>) -> String {
    v.map_or("n/a".into(), |n| n.to_string())
}

fn seed_list(seeds: &[u64]) -> String {
    seeds
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// The lines under a cell's head: pooled coins, unsettled runs, doubled
/// runs of unknown `dead`, and dropped seeds.
fn notes(cell: &Cell) -> String {
    let mut out = String::new();
    if !cell.pooled_coins.is_empty() {
        let _ = write!(
            out,
            "\n    pools {} coins: {}",
            cell.pooled_coins.len(),
            cell.pooled_coins.join(",")
        );
    }
    if cell.unsettled > 0 {
        let _ = write!(
            out,
            "\n    unsettled (ruined or open): {} runs",
            cell.unsettled
        );
    }
    if cell.dead_unknown > 0 {
        let _ = write!(
            out,
            "\n    doubled without the day's equity (dead unknown): {} runs",
            cell.dead_unknown
        );
    }
    if !cell.seeds_dropped.is_empty() {
        let _ = write!(
            out,
            "\n    seeds left out (not at every start): {}",
            seed_list(&cell.seeds_dropped)
        );
    }
    out
}

fn text(o: &Report) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "fp1 report; intervals: circular block bootstrap, {} resamples, RNG from H, W and the cell's starts, base seed {}",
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
                    "{} d{}: {} starts{} (+{} incomplete){}  provisional runs {}  hourly {}  W {}  blocks {}  liquidation dates {} (seed 0) / {}{}",
                    cell.label,
                    cell.horizon,
                    cell.complete,
                    if cell.pooled_coins.is_empty() {
                        String::new()
                    } else {
                        format!(", {} runs", cell.runs)
                    },
                    cell.incomplete,
                    if cell.provisional { " PROVISIONAL" } else { "" },
                    pct(cell.provisional_share),
                    pct(cell.hourly_share),
                    opt_count(cell.weeks),
                    opt_count(cell.blocks),
                    opt_count(cell.liq_dates_seed0),
                    opt_count(cell.liq_dates_all),
                    notes(cell),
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
                        opt_count(k.before_doubling),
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
                "\n## pair {} vs {} on {}, {} d{}: {} pairs over {} starts (seeds {}), {} starts differ  W {}  blocks {}",
                p.a,
                p.b,
                p.coins,
                p.label,
                p.horizon,
                p.pairs,
                p.starts,
                if p.seeds.is_empty() {
                    "none".into()
                } else {
                    seed_list(&p.seeds)
                },
                opt_count(p.starts_differing),
                opt_count(p.weeks),
                opt_count(p.blocks),
            );
            if !p.seeds_dropped.is_empty() {
                let _ = writeln!(
                    s,
                    "    seeds left out (not at every start in both): {}",
                    seed_list(&p.seeds_dropped)
                );
            }
            // The unsettled row and column only when a run is unsettled.
            let k = if p.table[4].iter().sum::<usize>()
                + p.table.iter().map(|r| r[4]).sum::<usize>()
                > 0
            {
                5
            } else {
                4
            };
            let _ = writeln!(
                s,
                "    A \\ B       {}",
                PAIR_CLASSES[..k]
                    .iter()
                    .map(|c| format!("{c:>11}"))
                    .collect::<String>()
            );
            for (i, row) in p.table.iter().take(k).enumerate() {
                let _ = writeln!(
                    s,
                    "    {:<10} {}",
                    PAIR_CLASSES[i],
                    row[..k]
                        .iter()
                        .map(|n| format!("{n:>11}"))
                        .collect::<String>()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_prints_n_a_for_what_the_records_lack() {
        let src = Source::parse(
            "t",
            r#"{"schema":"fp1","capital":100,"data":{"end_ms":1800000000000},"missing_columns":["t_ruin_ms","eq_d30"]}"#,
            "schema,config_id,coins,start_ms,seed,provisional,t_liq_ms,t_200_ms,eq_d30\n\
             fp1,c,ENA,1704672000000,0,0,1704758400000,,\n\
             fp1,c,ENA,1705276800000,0,0,,,\n",
        )
        .unwrap();
        let out = build_report(&[src], &BTreeMap::new(), &[30], &[], false, 1).unwrap();
        let t = text(&out);
        assert!(t.contains("## c  variant   coins ENA"), "{t}");
        assert!(t.contains("unsettled (ruined or open): 1 runs"), "{t}");
        assert!(t.contains("liquidated s0  50.0%"), "{t}");
        assert!(t.contains("dipped     s0    n/a"), "{t}");
        assert!(t.contains("open       s0    n/a"), "{t}");
        let missing = t
            .lines()
            .find(|l| l.contains("note: missing columns:"))
            .unwrap();
        for col in ["eq_d30", "t_ruin_ms", "eq_d90"] {
            assert!(missing.contains(col), "{missing}");
        }
        assert!(!missing.contains("t_liq_ms"), "{missing}");
        assert!(t.contains("note: slippage not declared"), "{t}");
        assert!(t.contains("W 2  blocks 1"), "{t}");
    }
}
