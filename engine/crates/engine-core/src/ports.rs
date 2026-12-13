//! Interfaces to the outside world. The strategy core never does I/O; each
//! environment (backtest, paper, an exchange) supplies these.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::domain::account::Account;
use crate::domain::market::{Candle, Instrument, Ms, OrderSide, Side};
use crate::domain::order::{Plan, Reason};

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

/// Historical completed 1h bars: sorted by `ts`, unique `ts`, `ts` on the
/// hour. Backtests and data top-ups read through this; stores implement it.
pub trait HourlySource: Send + Sync {
    fn instruments(&self) -> Result<Vec<Instrument>, PortError>;
    /// Empty for a symbol the source does not hold.
    fn bars(&self, symbol: &str) -> Result<Vec<Candle>, PortError>;
}

/// One 1m candle; `volume` is base volume.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Minute {
    pub ts: Ms,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

/// Historical 1m candles.
pub trait MinuteSource: Send + Sync {
    fn symbols(&self) -> Vec<String>;
    /// Sorted, unique `ts`; empty for an unknown symbol.
    fn minutes(&self, symbol: &str) -> Result<Vec<Minute>, PortError>;
    fn first_ts(&self, symbol: &str) -> Result<Option<Ms>, PortError> {
        Ok(self.minutes(symbol)?.first().map(|m| m.ts))
    }
}

/// 1m candles inside one hour, for matching resting orders minute by minute.
pub trait IntrabarSource: Send + Sync {
    /// All 60 1m candles with `hour <= ts < hour + 1h`, oldest first, or
    /// `None` when the source does not hold the whole hour.
    fn minutes(&self, symbol: &str, hour: Ms) -> Result<Option<Vec<Candle>>, PortError>;
}

impl<T: HourlySource + ?Sized> HourlySource for std::sync::Arc<T> {
    fn instruments(&self) -> Result<Vec<Instrument>, PortError> {
        (**self).instruments()
    }
    fn bars(&self, symbol: &str) -> Result<Vec<Candle>, PortError> {
        (**self).bars(symbol)
    }
}

impl<T: HourlySource + ?Sized> HourlySource for &T {
    fn instruments(&self) -> Result<Vec<Instrument>, PortError> {
        (**self).instruments()
    }
    fn bars(&self, symbol: &str) -> Result<Vec<Candle>, PortError> {
        (**self).bars(symbol)
    }
}
