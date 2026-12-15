//! Search space: every parameter is searched as one coordinate of the unit
//! cube and decoded to its real value only when a request is sent, so the
//! samplers never see bounds, logs or categories.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Param {
    Float {
        name: String,
        lo: f64,
        hi: f64,
        #[serde(default)]
        log: bool,
    },
    Int {
        name: String,
        lo: i64,
        hi: i64,
        #[serde(default)]
        log: bool,
    },
    Cat {
        name: String,
        choices: Vec<Value>,
    },
}

impl Param {
    pub fn name(&self) -> &str {
        match self {
            Param::Float { name, .. } | Param::Int { name, .. } | Param::Cat { name, .. } => name,
        }
    }

    fn check(&self) -> Result<()> {
        match self {
            Param::Float { name, lo, hi, log } => {
                if !(lo.is_finite() && hi.is_finite() && lo < hi) {
                    bail!("param {name}: need finite lo < hi");
                }
                if *log && *lo <= 0.0 {
                    bail!("param {name}: log scale needs lo > 0");
                }
            }
            Param::Int { name, lo, hi, log } => {
                if lo > hi {
                    bail!("param {name}: need lo <= hi");
                }
                if *log && *lo <= 0 {
                    bail!("param {name}: log scale needs lo > 0");
                }
            }
            Param::Cat { name, choices } => {
                if choices.is_empty() {
                    bail!("param {name}: no choices");
                }
            }
        }
        Ok(())
    }

    /// Maps `u` in [0, 1] to the parameter's value. Ints and categories split
    /// the unit interval into equal cells, so every value is equally likely
    /// under a uniform `u`.
    pub fn decode(&self, u: f64) -> Value {
        let u = u.clamp(0.0, 1.0);
        match self {
            Param::Float { lo, hi, log, .. } => {
                let v = if *log {
                    (lo.ln() + u * (hi.ln() - lo.ln())).exp()
                } else {
                    lo + u * (hi - lo)
                };
                Value::from(v.clamp(*lo, *hi))
            }
            Param::Int { lo, hi, log, .. } => {
                let (a, b) = (*lo as f64, (*hi + 1) as f64);
                let v = if *log {
                    (a.ln() + u * (b.ln() - a.ln())).exp()
                } else {
                    a + u * (b - a)
                };
                Value::from((v.floor() as i64).clamp(*lo, *hi))
            }
            Param::Cat { choices, .. } => {
                let i = ((u * choices.len() as f64) as usize).min(choices.len() - 1);
                choices[i].clone()
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(transparent)]
pub struct Space(pub Vec<Param>);

impl Space {
    pub fn check(&self) -> Result<()> {
        if self.0.is_empty() {
            bail!("empty search space");
        }
        for (i, p) in self.0.iter().enumerate() {
            p.check()?;
            if self.0[..i].iter().any(|q| q.name() == p.name()) {
                bail!("param {} defined twice", p.name());
            }
        }
        Ok(())
    }

    pub fn dim(&self) -> usize {
        self.0.len()
    }

    pub fn decode(&self, u: &[f64]) -> Map<String, Value> {
        self.0
            .iter()
            .zip(u)
            .map(|(p, &x)| (p.name().to_string(), p.decode(x)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn int_cells_cover_both_ends() {
        let p = Param::Int {
            name: "n".into(),
            lo: 1,
            hi: 3,
            log: false,
        };
        assert_eq!(p.decode(0.0), Value::from(1));
        assert_eq!(p.decode(0.5), Value::from(2));
        assert_eq!(p.decode(1.0), Value::from(3));
    }

    #[test]
    fn log_float_midpoint_is_geometric() {
        let p = Param::Float {
            name: "x".into(),
            lo: 1.0,
            hi: 100.0,
            log: true,
        };
        let v = p.decode(0.5).as_f64().unwrap();
        assert!((v - 10.0).abs() < 1e-9);
    }

    #[test]
    fn cat_picks_each_choice() {
        let p = Param::Cat {
            name: "c".into(),
            choices: vec!["a".into(), "b".into()],
        };
        assert_eq!(p.decode(0.2), Value::from("a"));
        assert_eq!(p.decode(1.0), Value::from("b"));
    }

    #[test]
    fn duplicate_names_rejected() {
        let s: Space = serde_json::from_str(
            r#"[{"type":"float","name":"a","lo":0,"hi":1},{"type":"int","name":"a","lo":0,"hi":1}]"#,
        )
        .unwrap();
        assert!(s.check().is_err());
    }
}
