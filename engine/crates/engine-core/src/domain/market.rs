//! Market data types shared by every layer.

use serde::{Deserialize, Serialize};

/// Milliseconds since the Unix epoch, UTC.
pub type Ms = i64;

pub const MINUTE_MS: Ms = 60_000;
pub const HOUR_MS: Ms = 3_600_000;
pub const DAY_MS: Ms = 86_400_000;

/// One OHLC bar. `ts` is the bar's open time; `turnover` is quote volume (USDT).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Candle {
    pub ts: Ms,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub turnover: f64,
}

/// A tradable contract and the facts the universe filter needs about it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Instrument {
    pub symbol: String,
    /// Listing time; coin age is measured from here.
    pub listed_ms: Ms,
    /// Smallest order quantity the exchange accepts; 0 when unknown.
    #[serde(default)]
    pub min_qty: f64,
    /// Order quantities are multiples of this; 0 when unknown.
    #[serde(default)]
    pub qty_step: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Long,
    Short,
}

impl Side {
    /// +1 for long, -1 for short: PnL per unit = sign * (exit - entry).
    pub fn sign(self) -> f64 {
        match self {
            Side::Long => 1.0,
            Side::Short => -1.0,
        }
    }

    /// The order side that opens or adds to a position on this side.
    pub fn opening(self) -> OrderSide {
        match self {
            Side::Long => OrderSide::Buy,
            Side::Short => OrderSide::Sell,
        }
    }

    /// The order side that reduces a position on this side.
    pub fn closing(self) -> OrderSide {
        match self {
            Side::Long => OrderSide::Sell,
            Side::Short => OrderSide::Buy,
        }
    }

    /// Price moved `fraction` against this side from `price`.
    pub fn adverse(self, price: f64, fraction: f64) -> f64 {
        price * (1.0 - self.sign() * fraction)
    }

    /// Price moved `fraction` in favour of this side from `price`.
    pub fn favourable(self, price: f64, fraction: f64) -> f64 {
        price * (1.0 + self.sign() * fraction)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderSide {
    Buy,
    Sell,
}
