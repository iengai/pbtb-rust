//! Where a trader's behaviour changes: breakpoints in per-position features.
//!
//! Each row is one position in time order (for example its take-profit
//! distance, entry return, add spacing). Columns are standardised, and the
//! rows are split into segments of constant mean by exact optimal
//! partitioning: the split minimises the within-segment squared error plus
//! `penalty` per extra segment. A segment is a candidate "strategy version"
//! to fit on its own.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SegmentParams {
    /// Fewest rows in a segment.
    pub min_len: usize,
    /// Cost of one more segment, in standardised squared-error units.
    /// `None` uses a BIC-like `columns * ln(rows)`.
    #[serde(default)]
    pub penalty: Option<f64>,
}

/// Row indices where a new segment starts (never 0). Columns with no spread
/// are ignored; rows must all have the same width.
pub fn breakpoints(rows: &[Vec<f64>], p: SegmentParams) -> Vec<usize> {
    let n = rows.len();
    let min_len = p.min_len.max(1);
    if n < 2 * min_len {
        return Vec::new();
    }
    let width = rows[0].len();
    // Standardise each column; constant columns carry no signal.
    let mut cols: Vec<Vec<f64>> = Vec::new();
    for c in 0..width {
        let v: Vec<f64> = rows.iter().map(|r| r[c]).collect();
        let mean = v.iter().sum::<f64>() / n as f64;
        let sd = (v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n as f64).sqrt();
        if sd > 0.0 && sd.is_finite() {
            cols.push(v.iter().map(|x| (x - mean) / sd).collect());
        }
    }
    if cols.is_empty() {
        return Vec::new();
    }
    let penalty = p.penalty.unwrap_or(cols.len() as f64 * (n as f64).ln());
    // Prefix sums per column for O(1) segment cost.
    let pre: Vec<(Vec<f64>, Vec<f64>)> = cols
        .iter()
        .map(|v| {
            let mut s = vec![0.0; n + 1];
            let mut q = vec![0.0; n + 1];
            for i in 0..n {
                s[i + 1] = s[i] + v[i];
                q[i + 1] = q[i] + v[i] * v[i];
            }
            (s, q)
        })
        .collect();
    let cost = |a: usize, b: usize| -> f64 {
        let len = (b - a) as f64;
        pre.iter()
            .map(|(s, q)| {
                let sum = s[b] - s[a];
                (q[b] - q[a]) - sum * sum / len
            })
            .sum()
    };
    // best[j]: least cost of rows[..j]; last[j]: where its last segment starts.
    let mut best = vec![f64::INFINITY; n + 1];
    let mut last = vec![0usize; n + 1];
    best[0] = -penalty;
    for j in min_len..=n {
        for i in (0..=j - min_len).filter(|&i| i == 0 || i >= min_len) {
            if !best[i].is_finite() {
                continue;
            }
            let c = best[i] + penalty + cost(i, j);
            if c < best[j] {
                best[j] = c;
                last[j] = i;
            }
        }
    }
    let mut out = Vec::new();
    let mut j = n;
    while j > 0 {
        let i = last[j];
        if i > 0 {
            out.push(i);
        }
        j = i;
    }
    out.reverse();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(levels: &[(usize, f64)]) -> Vec<Vec<f64>> {
        let mut out = Vec::new();
        for &(n, level) in levels {
            for k in 0..n {
                // Small alternating noise, a constant second column.
                let noise = if k % 2 == 0 { 0.1 } else { -0.1 };
                out.push(vec![level + noise, 1.0]);
            }
        }
        out
    }

    #[test]
    fn finds_a_step_in_the_take_profit() {
        // 3.8% for 40 positions, then 7.5% (the Passive-Income 10-27 change).
        let r = rows(&[(40, 3.8), (30, 7.5)]);
        let p = SegmentParams {
            min_len: 10,
            penalty: None,
        };
        assert_eq!(breakpoints(&r, p), vec![40]);
    }

    #[test]
    fn no_break_in_a_steady_series_or_too_few_rows() {
        let p = SegmentParams {
            min_len: 10,
            penalty: None,
        };
        assert!(breakpoints(&rows(&[(60, 3.8)]), p).is_empty());
        assert!(breakpoints(&rows(&[(5, 3.8), (5, 7.5)]), p).is_empty());
    }

    #[test]
    fn segments_respect_min_len() {
        let r = rows(&[(30, 1.0), (4, 9.0), (30, 1.0)]);
        let p = SegmentParams {
            min_len: 10,
            penalty: None,
        };
        for b in breakpoints(&r, p) {
            assert!(b >= 10 && r.len() - b >= 10);
        }
    }
}
