//! Candidate selection by plateau, not by peak. A trial's score is the mean
//! rank-loss of its k nearest neighbours in the unit cube (itself included),
//! so a lone lucky point loses to a point inside a wide good region, and
//! failures nearby count against it.

/// Per-objective ranks scaled to [0, 1] and averaged into one scalar per
/// trial, so objectives on different scales weigh the same.
pub fn rank_scalar(losses: &[Vec<f64>]) -> Vec<f64> {
    let n = losses.len();
    if n == 0 {
        return Vec::new();
    }
    let m = losses[0].len();
    let mut acc = vec![0.0; n];
    #[allow(clippy::needless_range_loop)]
    for k in 0..m {
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&a, &b| losses[a][k].total_cmp(&losses[b][k]));
        for (r, &i) in order.iter().enumerate() {
            acc[i] += if n > 1 {
                r as f64 / (n - 1) as f64
            } else {
                0.0
            };
        }
    }
    acc.iter().map(|v| v / m as f64).collect()
}

pub fn default_k(n: usize) -> usize {
    (n / 20).clamp(3, 20).min(n.max(1))
}

/// Smoothed score per trial (lower is better).
pub fn plateau_scores(us: &[Vec<f64>], losses: &[Vec<f64>], k: usize) -> Vec<f64> {
    let scalar = rank_scalar(losses);
    us.iter()
        .map(|ui| {
            let mut d: Vec<(f64, usize)> = us
                .iter()
                .enumerate()
                .map(|(j, uj)| {
                    let dist: f64 = ui.iter().zip(uj).map(|(a, b)| (a - b).powi(2)).sum();
                    (dist, j)
                })
                .collect();
            d.sort_by(|a, b| a.0.total_cmp(&b.0));
            let kk = k.min(d.len()).max(1);
            d[..kk].iter().map(|&(_, j)| scalar[j]).sum::<f64>() / kk as f64
        })
        .collect()
}

/// Indices ordered best plateau first.
pub fn plateau_order(us: &[Vec<f64>], losses: &[Vec<f64>], k: usize) -> Vec<usize> {
    let s = plateau_scores(us, losses, k);
    let mut idx: Vec<usize> = (0..s.len()).collect();
    idx.sort_by(|&a, &b| s[a].total_cmp(&s[b]));
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_plateau_beats_lone_spike() {
        // A spike at 0.9 with bad neighbours, a broad good basin around 0.2.
        let mut us = Vec::new();
        let mut ls = Vec::new();
        for i in 0..40 {
            let x = i as f64 / 40.0;
            let l = if (x - 0.9).abs() < 1e-9 {
                -10.0
            } else if (x - 0.2).abs() < 0.15 {
                -1.0
            } else {
                5.0
            };
            us.push(vec![x]);
            ls.push(vec![l]);
        }
        let best = plateau_order(&us, &ls, 5)[0];
        assert!((us[best][0] - 0.2).abs() < 0.1, "picked {}", us[best][0]);
    }
}
