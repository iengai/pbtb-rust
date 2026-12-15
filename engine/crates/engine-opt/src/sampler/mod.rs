//! Ask/tell samplers over the unit cube. Every sampler minimises a loss
//! vector (one entry per objective, already oriented so smaller is better).
//!
//! Samplers are deterministic given their seed and the losses they are told,
//! and generation-based ones update only once a whole generation is back, so
//! replaying a trial log in dispatch order rebuilds the same state whatever
//! order the results first arrived in.

mod cmaes;
mod nsga2;
mod sobol;

pub use cmaes::CmaEs;
pub use nsga2::Nsga2;
pub use sobol::Sobol;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

pub type Token = u64;

pub trait Sampler: Send {
    /// The next point to evaluate, or `None` while the sampler waits for
    /// results it has already handed out.
    fn ask(&mut self) -> Option<(Token, Vec<f64>)>;
    fn tell(&mut self, token: Token, loss: &[f64]);
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SamplerSpec {
    Sobol {
        #[serde(default)]
        seed: u32,
    },
    Cmaes {
        #[serde(default)]
        seed: u64,
        #[serde(default)]
        popsize: Option<usize>,
        #[serde(default = "default_sigma")]
        sigma0: f64,
    },
    Nsga2 {
        #[serde(default)]
        seed: u64,
        #[serde(default = "default_pop")]
        popsize: usize,
    },
}

fn default_sigma() -> f64 {
    0.25
}

fn default_pop() -> usize {
    32
}

impl SamplerSpec {
    pub fn build(&self, dim: usize, n_objectives: usize) -> Result<Box<dyn Sampler>> {
        Ok(match self {
            SamplerSpec::Sobol { seed } => Box::new(Sobol::new(dim, *seed)),
            SamplerSpec::Cmaes {
                seed,
                popsize,
                sigma0,
            } => {
                if n_objectives != 1 {
                    bail!("cmaes is single-objective; use nsga2 for {n_objectives} objectives");
                }
                Box::new(CmaEs::new(dim, *seed, *popsize, *sigma0))
            }
            SamplerSpec::Nsga2 { seed, popsize } => {
                if *popsize < 4 {
                    bail!("nsga2 popsize must be at least 4");
                }
                Box::new(Nsga2::new(dim, *seed, *popsize))
            }
        })
    }
}

/// One generation handed out point by point and collected back by token.
struct Generation {
    base: Token,
    xs: Vec<Vec<f64>>,
    next: usize,
    losses: Vec<Option<Vec<f64>>>,
}

impl Generation {
    fn new(base: Token, xs: Vec<Vec<f64>>) -> Self {
        let n = xs.len();
        Generation {
            base,
            xs,
            next: 0,
            losses: vec![None; n],
        }
    }

    fn ask(&mut self) -> Option<(Token, Vec<f64>)> {
        let i = self.next;
        let x = self.xs.get(i)?.clone();
        self.next += 1;
        Some((self.base + i as Token, x))
    }

    fn tell(&mut self, token: Token, loss: &[f64]) {
        if let Some(i) = token.checked_sub(self.base)
            && let Some(slot) = self.losses.get_mut(i as usize)
        {
            *slot = Some(loss.to_vec());
        }
    }

    fn complete(&self) -> bool {
        self.losses.iter().all(Option::is_some)
    }

    fn end(&self) -> Token {
        self.base + self.xs.len() as Token
    }

    fn take(self) -> Vec<(Vec<f64>, Vec<f64>)> {
        self.xs
            .into_iter()
            .zip(self.losses)
            .map(|(x, l)| (x, l.expect("complete generation")))
            .collect()
    }
}

/// xoshiro256** seeded through splitmix64: small, fast and stable across
/// versions, so a seed replays the same search forever.
pub(crate) struct Rng([u64; 4]);

impl Rng {
    pub fn new(seed: u64) -> Self {
        let mut z = seed;
        let mut next = || {
            z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut x = z;
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            x ^ (x >> 31)
        };
        Rng([next(), next(), next(), next()])
    }

    pub fn next_u64(&mut self) -> u64 {
        let s = &mut self.0;
        let out = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        out
    }

    /// Uniform in [0, 1).
    pub fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.uniform() * n as f64) as usize % n
    }

    pub fn normal(&mut self) -> f64 {
        let u1 = 1.0 - self.uniform();
        let u2 = self.uniform();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::Sampler;

    /// Runs `budget` evaluations of `f` with `parallel` points in flight,
    /// returning the best loss of the first objective.
    pub fn run(
        s: &mut dyn Sampler,
        f: impl Fn(&[f64]) -> Vec<f64>,
        budget: usize,
        parallel: usize,
    ) -> f64 {
        let mut best = f64::INFINITY;
        let mut done = 0;
        let mut inflight = Vec::new();
        while done < budget {
            while inflight.len() < parallel && done + inflight.len() < budget {
                match s.ask() {
                    Some(p) => inflight.push(p),
                    None => break,
                }
            }
            assert!(!inflight.is_empty(), "sampler stalled");
            // Answer the newest first, so out-of-order arrival is exercised.
            let (tok, x) = inflight.pop().unwrap();
            let l = f(&x);
            best = best.min(l[0]);
            s.tell(tok, &l);
            done += 1;
        }
        best
    }

    pub fn rosenbrock(u: &[f64]) -> Vec<f64> {
        // Unit cube mapped to [-2, 2]; optimum at x = 1 (u = 0.75).
        let x: Vec<f64> = u.iter().map(|v| 4.0 * v - 2.0).collect();
        let f = x
            .windows(2)
            .map(|w| 100.0 * (w[1] - w[0] * w[0]).powi(2) + (1.0 - w[0]).powi(2))
            .sum();
        vec![f]
    }
}
