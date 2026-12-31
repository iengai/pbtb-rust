//! A symbol's candles from its exchange, for the console's chart.

use crate::domain::error::DomainError;
use async_trait::async_trait;

/// The most candles one read returns, the exchange's own cap.
pub const MAX_KLINES: u16 = 1000;

/// How long one candle lasts, in the spelling Bybit and the API share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KlineInterval {
    M1,
    M5,
    M15,
    H1,
    H4,
    D1,
}

impl KlineInterval {
    pub fn parse(text: &str) -> Option<Self> {
        [Self::M1, Self::M5, Self::M15, Self::H1, Self::H4, Self::D1]
            .into_iter()
            .find(|i| i.as_str() == text)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::M1 => "1",
            Self::M5 => "5",
            Self::M15 => "15",
            Self::H1 => "60",
            Self::H4 => "240",
            Self::D1 => "D",
        }
    }
}

/// Which candles to read: the newest `limit` that opened at or before
/// `end_ms`, or up to now.
#[derive(Debug, Clone, PartialEq)]
pub struct KlineQuery {
    pub symbol: String,
    pub interval: KlineInterval,
    pub end_ms: Option<i64>,
    pub limit: u16,
}

impl KlineQuery {
    /// Whether `symbol` can name a contract at all. Bybit lists some under
    /// Chinese names, so letters are not only ASCII.
    pub fn is_symbol(symbol: &str) -> bool {
        (1..=40).contains(&symbol.chars().count()) && symbol.chars().all(char::is_alphanumeric)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Kline {
    /// Opening time, Unix milliseconds (UTC).
    pub start_ms: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    /// In the base coin.
    pub volume: f64,
    /// In the quote coin.
    pub turnover: f64,
}

#[async_trait]
pub trait KlineRepository: Send + Sync {
    /// The candles asked for, oldest first; `None` for a symbol the exchange
    /// does not list.
    async fn klines(&self, query: &KlineQuery) -> Result<Option<Vec<Kline>>, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_interval_reads_back_from_its_own_spelling() {
        assert_eq!(KlineInterval::parse("240"), Some(KlineInterval::H4));
        assert_eq!(KlineInterval::parse("D"), Some(KlineInterval::D1));
        assert_eq!(KlineInterval::parse("7"), None);
    }

    #[test]
    fn a_symbol_is_letters_and_digits_of_any_script() {
        assert!(KlineQuery::is_symbol("1000PEPEUSDT"));
        assert!(KlineQuery::is_symbol("币安人生USDT"));
        for bad in ["", "SOL/USDT", "SOLUSDT&category=spot", "../x"] {
            assert!(!KlineQuery::is_symbol(bad), "{bad}");
        }
        assert!(!KlineQuery::is_symbol(&"A".repeat(41)));
    }
}
