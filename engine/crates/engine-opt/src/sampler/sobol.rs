//! Owen-scrambled Sobol points: the space-filling baseline every adaptive
//! sampler has to beat at the same budget.

use super::{Sampler, Token};

pub struct Sobol {
    dim: usize,
    seed: u32,
    next: u32,
}

impl Sobol {
    pub fn new(dim: usize, seed: u32) -> Self {
        Sobol { dim, seed, next: 0 }
    }

    pub fn point(dim: usize, seed: u32, index: u32) -> Vec<f64> {
        (0..dim)
            .map(|d| sobol_burley::sample(index, d as u32, seed) as f64)
            .collect()
    }
}

impl Sampler for Sobol {
    fn ask(&mut self) -> Option<(Token, Vec<f64>)> {
        let i = self.next;
        self.next += 1;
        Some((i as Token, Sobol::point(self.dim, self.seed, i)))
    }

    fn tell(&mut self, _token: Token, _loss: &[f64]) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_are_in_unit_cube_and_distinct() {
        let mut s = Sobol::new(3, 7);
        let pts: Vec<_> = (0..64).map(|_| s.ask().unwrap().1).collect();
        assert!(pts.iter().flatten().all(|v| (0.0..1.0).contains(v)));
        for i in 0..pts.len() {
            for j in 0..i {
                assert_ne!(pts[i], pts[j]);
            }
        }
    }
}
