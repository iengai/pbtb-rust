//! CMA-ES (Hansen, "The CMA Evolution Strategy: A Tutorial", 2016) on the
//! unit cube. Points outside the cube are clipped and the clipped point is
//! what gets evaluated and what enters the update, so the search
//! distribution follows the points that were really scored.

use nalgebra::{DMatrix, DVector, SymmetricEigen};

use super::{Generation, Rng, Sampler, Token};

pub struct CmaEs {
    n: usize,
    lambda: usize,
    mu: usize,
    weights: Vec<f64>,
    mueff: f64,
    cc: f64,
    cs: f64,
    c1: f64,
    cmu: f64,
    damps: f64,
    chi_n: f64,
    mean: DVector<f64>,
    sigma: f64,
    c: DMatrix<f64>,
    b: DMatrix<f64>,
    d: DVector<f64>,
    pc: DVector<f64>,
    ps: DVector<f64>,
    gen_count: u64,
    rng: Rng,
    current: Generation,
}

impl CmaEs {
    pub fn new(n: usize, seed: u64, popsize: Option<usize>, sigma0: f64) -> Self {
        let nf = n as f64;
        let lambda = popsize
            .unwrap_or(4 + (3.0 * nf.ln()).floor() as usize)
            .max(4);
        let mu = lambda / 2;
        let raw: Vec<f64> = (1..=mu)
            .map(|i| (mu as f64 + 0.5).ln() - (i as f64).ln())
            .collect();
        let sum: f64 = raw.iter().sum();
        let weights: Vec<f64> = raw.iter().map(|w| w / sum).collect();
        let mueff = 1.0 / weights.iter().map(|w| w * w).sum::<f64>();
        let cc = (4.0 + mueff / nf) / (nf + 4.0 + 2.0 * mueff / nf);
        let cs = (mueff + 2.0) / (nf + mueff + 5.0);
        let c1 = 2.0 / ((nf + 1.3).powi(2) + mueff);
        let cmu = (1.0 - c1).min(2.0 * (mueff - 2.0 + 1.0 / mueff) / ((nf + 2.0).powi(2) + mueff));
        let damps = 1.0 + 2.0 * (((mueff - 1.0) / (nf + 1.0)).sqrt() - 1.0).max(0.0) + cs;
        let chi_n = nf.sqrt() * (1.0 - 1.0 / (4.0 * nf) + 1.0 / (21.0 * nf * nf));
        let mut s = CmaEs {
            n,
            lambda,
            mu,
            weights,
            mueff,
            cc,
            cs,
            c1,
            cmu,
            damps,
            chi_n,
            mean: DVector::from_element(n, 0.5),
            sigma: sigma0,
            c: DMatrix::identity(n, n),
            b: DMatrix::identity(n, n),
            d: DVector::from_element(n, 1.0),
            pc: DVector::zeros(n),
            ps: DVector::zeros(n),
            gen_count: 0,
            rng: Rng::new(seed),
            current: Generation::new(0, Vec::new()),
        };
        s.current = s.sample_generation(0);
        s
    }

    fn sample_generation(&mut self, base: Token) -> Generation {
        let xs = (0..self.lambda)
            .map(|_| {
                let z = DVector::from_fn(self.n, |_, _| self.rng.normal());
                let y = &self.b * self.d.component_mul(&z);
                let x = &self.mean + y * self.sigma;
                x.iter().map(|v| v.clamp(0.0, 1.0)).collect()
            })
            .collect();
        Generation::new(base, xs)
    }

    fn update(&mut self, mut pop: Vec<(Vec<f64>, Vec<f64>)>) {
        pop.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
        let old = self.mean.clone();
        let ys: Vec<DVector<f64>> = pop[..self.mu]
            .iter()
            .map(|(x, _)| (DVector::from_column_slice(x) - &old) / self.sigma)
            .collect();
        let yw = ys
            .iter()
            .zip(&self.weights)
            .fold(DVector::zeros(self.n), |acc, (y, w)| acc + y * *w);
        self.mean = &old + &yw * self.sigma;

        let inv_sqrt_c =
            &self.b * DMatrix::from_diagonal(&self.d.map(|v| 1.0 / v)) * self.b.transpose();
        self.ps = &self.ps * (1.0 - self.cs)
            + inv_sqrt_c * &yw * (self.cs * (2.0 - self.cs) * self.mueff).sqrt();
        self.gen_count += 1;
        let ps_norm = self.ps.norm();
        let hsig =
            ps_norm / (1.0 - (1.0 - self.cs).powi(2 * self.gen_count as i32)).sqrt() / self.chi_n
                < 1.4 + 2.0 / (self.n as f64 + 1.0);
        let h = if hsig { 1.0 } else { 0.0 };
        self.pc = &self.pc * (1.0 - self.cc)
            + &yw * (h * (self.cc * (2.0 - self.cc) * self.mueff).sqrt());

        let rank_mu = ys
            .iter()
            .zip(&self.weights)
            .fold(DMatrix::zeros(self.n, self.n), |acc, (y, w)| {
                acc + y * y.transpose() * *w
            });
        let delta = (1.0 - h) * self.cc * (2.0 - self.cc);
        self.c = &self.c * (1.0 - self.c1 - self.cmu)
            + (&self.pc * self.pc.transpose() + &self.c * delta) * self.c1
            + rank_mu * self.cmu;
        self.sigma *= ((self.cs / self.damps) * (ps_norm / self.chi_n - 1.0)).exp();
        self.sigma = self.sigma.min(1.0);

        let c = (&self.c + self.c.transpose()) * 0.5;
        let eig = SymmetricEigen::new(c.clone());
        self.c = c;
        self.b = eig.eigenvectors;
        self.d = eig.eigenvalues.map(|v| v.max(1e-20).sqrt());
    }
}

impl Sampler for CmaEs {
    fn ask(&mut self) -> Option<(Token, Vec<f64>)> {
        self.current.ask()
    }

    fn tell(&mut self, token: Token, loss: &[f64]) {
        self.current.tell(token, loss);
        if self.current.complete() {
            let base = self.current.end();
            let done = std::mem::replace(&mut self.current, Generation::new(base, Vec::new()));
            self.update(done.take());
            self.current = self.sample_generation(base);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{rosenbrock, run};
    use super::super::{Sobol, testing};
    use super::*;

    #[test]
    fn converges_on_sphere() {
        let mut s = CmaEs::new(4, 1, None, 0.3);
        let best = run(
            &mut s,
            |u| vec![u.iter().map(|v| (v - 0.3).powi(2)).sum()],
            600,
            4,
        );
        assert!(best < 1e-6, "best {best}");
    }

    /// The acceptance check for the driver: at equal budget CMA-ES beats the
    /// Sobol baseline on a curved valley, over several seeds.
    #[test]
    fn beats_sobol_at_equal_budget() {
        let mut wins = 0;
        for seed in 0..5u64 {
            let mut c = CmaEs::new(5, seed, None, 0.25);
            let mut s = Sobol::new(5, seed as u32);
            let bc = run(&mut c, rosenbrock, 400, 4);
            let bs = testing::run(&mut s, rosenbrock, 400, 4);
            if bc < bs {
                wins += 1;
            }
        }
        assert!(wins >= 4, "cmaes won {wins}/5");
    }

    #[test]
    fn same_seed_same_points() {
        let mut a = CmaEs::new(3, 9, None, 0.25);
        let mut b = CmaEs::new(3, 9, None, 0.25);
        for _ in 0..20 {
            let (ta, xa) = a.ask().unwrap();
            let (tb, xb) = b.ask().unwrap();
            assert_eq!((ta, &xa), (tb, &xb));
            let l = rosenbrock(&xa);
            a.tell(ta, &l);
            b.tell(tb, &l);
        }
    }
}
