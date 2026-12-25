//! How much of its account a bot holds in open positions, as the collector
//! last read it.

use crate::domain::error::DomainError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// The value of a bot's open positions over its balance, per side: 1.5 is a
/// position worth one and a half times the account. The balance leaves out
/// unrealized PnL, as passivbot's wallet exposure limit does, so the figure
/// reads against a config's risk level.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Exposure {
    /// When the account was read, Unix seconds (UTC).
    pub ts: i64,
    pub long: f64,
    pub short: f64,
}

impl Exposure {
    /// `None` when positions stand against no balance, where a multiple means
    /// nothing. An account that holds nothing is at zero whatever its balance.
    pub fn new(ts: i64, balance: f64, long_value: f64, short_value: f64) -> Option<Self> {
        if long_value == 0.0 && short_value == 0.0 {
            return Some(Self {
                ts,
                long: 0.0,
                short: 0.0,
            });
        }
        let (long, short) = (long_value / balance, short_value / balance);
        (balance > 0.0 && long.is_finite() && short.is_finite()).then_some(Self { ts, long, short })
    }
}

/// The exposures of one tenant's bots, by bot id, replaced whole by each
/// collection. A bot whose account could not be read is not in it.
#[async_trait]
pub trait ExposureRepository: Send + Sync {
    /// Empty when nothing has been collected for the tenant.
    async fn get(&self, user_id: &str) -> Result<HashMap<String, Exposure>, DomainError>;

    async fn put(
        &self,
        user_id: &str,
        exposures: &HashMap<String, Exposure>,
    ) -> Result<(), DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_side_is_its_value_over_the_balance() {
        let e = Exposure::new(7, 200.0, 300.0, 50.0).unwrap();
        assert_eq!((e.ts, e.long, e.short), (7, 1.5, 0.25));
    }

    #[test]
    fn a_flat_account_is_at_zero_and_a_position_on_no_balance_is_unknown() {
        assert_eq!(Exposure::new(1, 0.0, 0.0, 0.0).unwrap().long, 0.0);
        assert!(Exposure::new(1, 0.0, 10.0, 0.0).is_none());
        assert!(Exposure::new(1, -5.0, 10.0, 0.0).is_none());
        assert!(Exposure::new(1, f64::NAN, 10.0, 0.0).is_none());
    }
}
