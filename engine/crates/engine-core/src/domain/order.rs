//! Orders and plans: what a decision asks the outside world to do.

use serde::{Deserialize, Serialize};

use crate::domain::market::{OrderSide, Side};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OrderKind {
    Market,
    Limit {
        price: f64,
    },
    /// Market order once price trades through `trigger` against the position.
    Stop {
        trigger: f64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Entry,
    Add,
    TakeProfit,
    TrailingExit,
    SignalExit,
    StopLoss,
    TimeExit,
    RiskClose,
    /// The backtest closed a symbol that stopped trading or had no bar for
    /// its stale limit (`docs/FIRST_PASSAGE.md` 3.10).
    StaleClose,
    /// The account fell to its maintenance margin and everything was closed.
    Liquidation,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Order {
    pub symbol: String,
    /// The position side this order belongs to.
    pub side: Side,
    pub order_side: OrderSide,
    pub qty: f64,
    pub kind: OrderKind,
    pub reduce_only: bool,
    pub reason: Reason,
}

/// `market` orders execute now, at the market or, when one is a limit, at its
/// price, which the market has just reached; `resting` is the complete set of working
/// orders the strategy wants, replacing whatever was resting before.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub market: Vec<Order>,
    pub resting: Vec<Order>,
}
