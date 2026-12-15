//! NSGA-II (Deb et al. 2002) on the unit cube: Sobol initial population,
//! binary tournament on (front, crowding), SBX crossover and polynomial
//! mutation, elitist survival over parents plus offspring.

use super::{Generation, Rng, Sampler, Sobol, Token};

const ETA_C: f64 = 15.0;
const ETA_M: f64 = 20.0;

pub struct Nsga2 {
    dim: usize,
    pop_size: usize,
    rng: Rng,
    /// Survivors with their losses, front index and crowding distance.
    pop: Vec<(Vec<f64>, Vec<f64>)>,
    rank: Vec<usize>,
    crowd: Vec<f64>,
    current: Generation,
}

impl Nsga2 {
    pub fn new(dim: usize, seed: u64, pop_size: usize) -> Self {
        let init = (0..pop_size as u32)
            .map(|i| Sobol::point(dim, seed as u32, i))
            .collect();
        Nsga2 {
            dim,
            pop_size,
            rng: Rng::new(seed),
            pop: Vec::new(),
            rank: Vec::new(),
            crowd: Vec::new(),
            current: Generation::new(0, init),
        }
    }

    fn tournament(&mut self) -> usize {
        let a = self.rng.below(self.pop.len());
        let b = self.rng.below(self.pop.len());
        if self.rank[a] != self.rank[b] {
            if self.rank[a] < self.rank[b] { a } else { b }
        } else if self.crowd[a] >= self.crowd[b] {
            a
        } else {
            b
        }
    }

    fn sbx(&mut self, p1: &[f64], p2: &[f64]) -> (Vec<f64>, Vec<f64>) {
        let mut c1 = p1.to_vec();
        let mut c2 = p2.to_vec();
        for i in 0..self.dim {
            if self.rng.uniform() > 0.5 || (p1[i] - p2[i]).abs() < 1e-14 {
                continue;
            }
            let u = self.rng.uniform();
            let beta = if u <= 0.5 {
                (2.0 * u).powf(1.0 / (ETA_C + 1.0))
            } else {
                (1.0 / (2.0 * (1.0 - u))).powf(1.0 / (ETA_C + 1.0))
            };
            let (a, b) = (p1[i], p2[i]);
            c1[i] = (0.5 * ((1.0 + beta) * a + (1.0 - beta) * b)).clamp(0.0, 1.0);
            c2[i] = (0.5 * ((1.0 - beta) * a + (1.0 + beta) * b)).clamp(0.0, 1.0);
        }
        (c1, c2)
    }

    fn mutate(&mut self, x: &mut [f64]) {
        let pm = 1.0 / self.dim as f64;
        for v in x.iter_mut() {
            if self.rng.uniform() >= pm {
                continue;
            }
            let u = self.rng.uniform();
            let delta = if u < 0.5 {
                (2.0 * u).powf(1.0 / (ETA_M + 1.0)) - 1.0
            } else {
                1.0 - (2.0 * (1.0 - u)).powf(1.0 / (ETA_M + 1.0))
            };
            *v = (*v + delta).clamp(0.0, 1.0);
        }
    }

    fn offspring(&mut self, base: Token) -> Generation {
        let mut kids = Vec::with_capacity(self.pop_size);
        while kids.len() < self.pop_size {
            let a = self.tournament();
            let b = self.tournament();
            let (pa, pb) = (self.pop[a].0.clone(), self.pop[b].0.clone());
            let (mut c1, mut c2) = self.sbx(&pa, &pb);
            self.mutate(&mut c1);
            self.mutate(&mut c2);
            kids.push(c1);
            if kids.len() < self.pop_size {
                kids.push(c2);
            }
        }
        Generation::new(base, kids)
    }

    fn survive(&mut self, mut all: Vec<(Vec<f64>, Vec<f64>)>) {
        let losses: Vec<Vec<f64>> = all.iter().map(|p| p.1.clone()).collect();
        let fronts = non_dominated_fronts(&losses);
        let mut keep = Vec::new();
        let mut rank = Vec::new();
        let mut crowd = Vec::new();
        for (fi, front) in fronts.iter().enumerate() {
            let cd = crowding(front, &losses);
            let mut order: Vec<usize> = (0..front.len()).collect();
            if keep.len() + front.len() > self.pop_size {
                order.sort_by(|&a, &b| cd[b].total_cmp(&cd[a]));
                order.truncate(self.pop_size - keep.len());
            }
            for k in order {
                keep.push(front[k]);
                rank.push(fi);
                crowd.push(cd[k]);
            }
            if keep.len() >= self.pop_size {
                break;
            }
        }
        let mut slots: Vec<Option<(Vec<f64>, Vec<f64>)>> = all.drain(..).map(Some).collect();
        self.pop = keep.iter().map(|&i| slots[i].take().unwrap()).collect();
        self.rank = rank;
        self.crowd = crowd;
    }
}

impl Sampler for Nsga2 {
    fn ask(&mut self) -> Option<(Token, Vec<f64>)> {
        self.current.ask()
    }

    fn tell(&mut self, token: Token, loss: &[f64]) {
        self.current.tell(token, loss);
        if self.current.complete() {
            let base = self.current.end();
            let done = std::mem::replace(&mut self.current, Generation::new(base, Vec::new()));
            let mut all = std::mem::take(&mut self.pop);
            all.extend(done.take());
            self.survive(all);
            self.current = self.offspring(base);
        }
    }
}

/// `a` dominates `b`: no worse in every objective and better in one.
pub fn dominates(a: &[f64], b: &[f64]) -> bool {
    a.iter().zip(b).all(|(x, y)| x <= y) && a.iter().zip(b).any(|(x, y)| x < y)
}

/// Fast non-dominated sort: indices grouped by front, best front first.
pub fn non_dominated_fronts(losses: &[Vec<f64>]) -> Vec<Vec<usize>> {
    let n = losses.len();
    let mut dominated_by = vec![0usize; n];
    let mut dominates_list = vec![Vec::new(); n];
    for i in 0..n {
        for j in 0..n {
            if i != j && dominates(&losses[i], &losses[j]) {
                dominates_list[i].push(j);
            } else if i != j && dominates(&losses[j], &losses[i]) {
                dominated_by[i] += 1;
            }
        }
    }
    let mut fronts = Vec::new();
    let mut cur: Vec<usize> = (0..n).filter(|&i| dominated_by[i] == 0).collect();
    while !cur.is_empty() {
        let mut next = Vec::new();
        for &i in &cur {
            for &j in &dominates_list[i] {
                dominated_by[j] -= 1;
                if dominated_by[j] == 0 {
                    next.push(j);
                }
            }
        }
        fronts.push(cur);
        cur = next;
    }
    fronts
}

/// Crowding distance of each member of `front`; boundary points get infinity.
pub fn crowding(front: &[usize], losses: &[Vec<f64>]) -> Vec<f64> {
    let n = front.len();
    let mut cd = vec![0.0; n];
    if n <= 2 {
        return vec![f64::INFINITY; n];
    }
    let m = losses[front[0]].len();
    #[allow(clippy::needless_range_loop)]
    for k in 0..m {
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&a, &b| losses[front[a]][k].total_cmp(&losses[front[b]][k]));
        let lo = losses[front[order[0]]][k];
        let hi = losses[front[order[n - 1]]][k];
        cd[order[0]] = f64::INFINITY;
        cd[order[n - 1]] = f64::INFINITY;
        let span = hi - lo;
        if !span.is_finite() || span <= 0.0 {
            continue;
        }
        for w in 1..n - 1 {
            let prev = losses[front[order[w - 1]]][k];
            let next = losses[front[order[w + 1]]][k];
            cd[order[w]] += (next - prev) / span;
        }
    }
    cd
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zdt1(u: &[f64]) -> Vec<f64> {
        let f1 = u[0];
        let g = 1.0 + 9.0 * u[1..].iter().sum::<f64>() / (u.len() - 1) as f64;
        vec![f1, g * (1.0 - (f1 / g).sqrt())]
    }

    #[test]
    fn fronts_and_dominance() {
        let l = vec![
            vec![1.0, 1.0],
            vec![0.0, 2.0],
            vec![2.0, 2.0],
            vec![3.0, 3.0],
        ];
        assert_eq!(non_dominated_fronts(&l), vec![vec![0, 1], vec![2], vec![3]]);
    }

    #[test]
    fn approaches_zdt1_front() {
        let mut s = Nsga2::new(5, 3, 40);
        let mut seen = Vec::new();
        let mut inflight = Vec::new();
        for _ in 0..4000 {
            while inflight.len() < 4 {
                match s.ask() {
                    Some(p) => inflight.push(p),
                    None => break,
                }
            }
            let (t, x) = inflight.pop().unwrap();
            let l = zdt1(&x);
            seen.push(l.clone());
            s.tell(t, &l);
        }
        // On the true front g = 1, so f2 = 1 - sqrt(f1); check the final
        // population sits close to it.
        let gap: f64 = s
            .pop
            .iter()
            .map(|(_, l)| l[1] - (1.0 - l[0].sqrt()))
            .sum::<f64>()
            / s.pop.len() as f64;
        assert!(gap < 0.1, "mean gap to front {gap}");
    }
}
