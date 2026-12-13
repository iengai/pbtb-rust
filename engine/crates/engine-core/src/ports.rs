//! Interfaces to the outside world. The strategy core never does I/O; each
//! environment (backtest, paper, an exchange) supplies these.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::account::Account;
use crate::decide::{Plan, Reason};
use crate::market::{Candle, Instrument, Ms, OrderSide, Side};

#[derive(Debug, thiserror::Error)]
pub enum PortError {
    /// Worth retrying: throttling, timeouts, network.
    #[error("transient: {0}")]
    Transient(String),
    /// Retrying will not help: bad request, permission, missing data.
    #[error("permanent: {0}")]
    Permanent(String),
}

/// Market data: instruments, completed 1h bars and latest prices.
pub trait MarketData {
    fn instruments(&mut self) -> Result<Vec<Instrument>, PortError>;
    /// Completed 1h bars with `from <= ts < to`, oldest first.
    fn hourly_bars(&mut self, symbol: &str, from: Ms, to: Ms) -> Result<Vec<Candle>, PortError>;
    fn prices(&mut self) -> Result<BTreeMap<String, f64>, PortError>;
}

/// One executed order, as the account sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fill {
    pub ts: Ms,
    pub symbol: String,
    pub side: Side,
    pub order_side: OrderSide,
    pub qty: f64,
    pub price: f64,
    pub fee: f64,
    pub reason: Reason,
}

/// Where orders go: a simulator, paper trading or an exchange.
pub trait Broker {
    fn account(&mut self) -> Result<Account, PortError>;
    /// Executes `plan.market` and replaces the working orders with `plan.resting`.
    fn submit(&mut self, plan: &Plan, now: Ms) -> Result<Vec<Fill>, PortError>;
}
