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
    /// The exchange's risk-limit table, ascending by `risk_limit`; empty when
    /// unknown.
    #[serde(default)]
    pub margin_tiers: Vec<MarginTier>,
}

/// One step of a risk-limit table: a position whose notional is at most
/// `risk_limit` must keep `notional * mmr - mm_deduction` as maintenance
/// margin.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MarginTier {
    pub risk_limit: f64,
    pub mmr: f64,
    #[serde(default)]
    pub mm_deduction: f64,
}

impl Instrument {
    /// Maintenance margin of a position of `notional`: from the first tier
    /// that holds it (the last tier past the table's end), or `fallback_rate`
    /// of the notional when the table is unknown.
    pub fn maintenance_margin(&self, notional: f64, fallback_rate: f64) -> f64 {
        maintenance_margin(&self.margin_tiers, notional, fallback_rate)
    }
}

/// [`Instrument::maintenance_margin`] over a bare tier table.
pub fn maintenance_margin(tiers: &[MarginTier], notional: f64, fallback_rate: f64) -> f64 {
    let tier = tiers
        .iter()
        .find(|t| notional <= t.risk_limit)
        .or(tiers.last());
    match tier {
        Some(t) => (notional * t.mmr - t.mm_deduction).max(0.0),
        None => notional * fallback_rate,
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maintenance_margin_follows_the_tier_holding_the_notional() {
        let tiers = [
            MarginTier {
                risk_limit: 1000.0,
                mmr: 0.01,
                mm_deduction: 0.0,
            },
            MarginTier {
                risk_limit: 5000.0,
                mmr: 0.02,
                mm_deduction: 10.0,
            },
        ];
        assert!((maintenance_margin(&tiers, 500.0, 0.5) - 5.0).abs() < 1e-12);
        assert!((maintenance_margin(&tiers, 2000.0, 0.5) - 30.0).abs() < 1e-12);
        // Past the table the last tier still applies.
        assert!((maintenance_margin(&tiers, 10_000.0, 0.5) - 190.0).abs() < 1e-12);
        assert!((maintenance_margin(&[], 2000.0, 0.005) - 10.0).abs() < 1e-12);
    }
}
