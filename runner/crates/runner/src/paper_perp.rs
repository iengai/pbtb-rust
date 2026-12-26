//! What a perpetual position owes besides its fills: funding settlements,
//! the mark price that values them and tests the margin, and the exchange's
//! maintenance-margin tiers. Only a paper account reads these; on a real key
//! the exchange books them itself.

use async_trait::async_trait;
use pb_exchange_bybit::bybit::{parse::exchange_id, BybitClient};
use pb_exchange_bybit::ExchangeError;
use serde_json::Value;

/// `[open_ms, open, high, low, close]` of the mark price.
pub type MarkCandle = [f64; 5];

/// Settlements per page of Bybit's funding history.
const FUNDING_PAGE: usize = 200;
/// Candles per page of Bybit's mark-price klines.
const MARK_PAGE: u64 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkSpan {
    Minute,
    Hour,
}

impl MarkSpan {
    pub fn ms(self) -> u64 {
        match self {
            MarkSpan::Minute => 60_000,
            MarkSpan::Hour => 3_600_000,
        }
    }

    fn code(self) -> &'static str {
        match self {
            MarkSpan::Minute => "1",
            MarkSpan::Hour => "60",
        }
    }
}

/// One risk-limit tier: positions valued up to `limit` need
/// `value * rate - deduction` as maintenance margin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarginTier {
    pub limit: f64,
    pub rate: f64,
    pub deduction: f64,
}

/// Maintenance margin of a position worth `value`; past the last tier, at
/// the last tier's rate.
pub fn maintenance_margin(tiers: &[MarginTier], value: f64) -> f64 {
    tiers
        .iter()
        .find(|t| value <= t.limit)
        .or(tiers.last())
        .map_or(0.0, |t| (value * t.rate - t.deduction).max(0.0))
}

#[async_trait]
pub trait PerpData: Send + Sync {
    /// Settlements `(ts, rate)` with `after < ts <= through`, oldest first.
    async fn funding(
        &self,
        symbol: &str,
        after_ms: u64,
        through_ms: u64,
    ) -> Result<Vec<(u64, f64)>, ExchangeError>;
    /// Mark-price candles that open in `from ..= through`, oldest first.
    async fn mark_candles(
        &self,
        symbol: &str,
        span: MarkSpan,
        from_ms: u64,
        through_ms: u64,
    ) -> Result<Vec<MarkCandle>, ExchangeError>;
    /// The symbol's tiers, smallest limit first, never empty.
    async fn margin_tiers(&self, symbol: &str) -> Result<Vec<MarginTier>, ExchangeError>;
}

fn id_of(symbol: &str) -> Result<String, ExchangeError> {
    exchange_id(symbol)
        .ok_or_else(|| ExchangeError::NotSupported(format!("{symbol} is not a USDT perpetual")))
}

fn malformed(what: &str, row: &Value) -> ExchangeError {
    ExchangeError::Malformed(format!("{what}: {row}"))
}

fn rows(result: &Value) -> Result<&Vec<Value>, ExchangeError> {
    result["list"]
        .as_array()
        .ok_or_else(|| malformed("no list", result))
}

fn number(v: &Value) -> Option<f64> {
    v.as_str()?.parse::<f64>().ok().filter(|x| x.is_finite())
}

fn parse_funding(result: &Value) -> Result<Vec<(u64, f64)>, ExchangeError> {
    rows(result)?
        .iter()
        .map(|r| {
            let ts = r["fundingRateTimestamp"]
                .as_str()
                .and_then(|s| s.parse().ok());
            ts.zip(number(&r["fundingRate"]))
                .ok_or_else(|| malformed("funding row", r))
        })
        .collect()
}

fn parse_marks(result: &Value) -> Result<Vec<MarkCandle>, ExchangeError> {
    rows(result)?
        .iter()
        .map(|r| {
            let mut c = [0.0; 5];
            for (i, slot) in c.iter_mut().enumerate() {
                *slot = number(&r[i]).ok_or_else(|| malformed("mark kline row", r))?;
            }
            Ok(c)
        })
        .collect()
}

fn parse_tiers(result: &Value) -> Result<Vec<MarginTier>, ExchangeError> {
    let mut tiers = rows(result)?
        .iter()
        .map(|r| {
            let limit = number(&r["riskLimitValue"]);
            limit
                .zip(number(&r["maintenanceMargin"]))
                .map(|(limit, rate)| MarginTier {
                    limit,
                    rate,
                    // The first tier's is an empty string.
                    deduction: number(&r["mmDeduction"]).unwrap_or(0.0),
                })
                .ok_or_else(|| malformed("risk limit row", r))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if tiers.is_empty() {
        return Err(malformed("no risk limit tiers", result));
    }
    tiers.sort_by(|a, b| a.limit.total_cmp(&b.limit));
    Ok(tiers)
}

#[async_trait]
impl PerpData for BybitClient {
    async fn funding(
        &self,
        symbol: &str,
        after_ms: u64,
        through_ms: u64,
    ) -> Result<Vec<(u64, f64)>, ExchangeError> {
        let id = id_of(symbol)?;
        let mut out = Vec::new();
        // Newest first: each page ends before the previous one's oldest row.
        let mut end = through_ms;
        while end > after_ms {
            let params = [
                ("category", "linear".to_string()),
                ("symbol", id.clone()),
                ("startTime", (after_ms + 1).to_string()),
                ("endTime", end.to_string()),
                ("limit", FUNDING_PAGE.to_string()),
            ];
            let page = parse_funding(
                &self
                    .public_get("/v5/market/funding/history", &params)
                    .await?,
            )?;
            let Some(oldest) = page.iter().map(|r| r.0).min() else {
                break;
            };
            let full = page.len() >= FUNDING_PAGE;
            out.extend(
                page.into_iter()
                    .filter(|r| r.0 > after_ms && r.0 <= through_ms),
            );
            if !full {
                break;
            }
            end = oldest - 1;
        }
        out.sort_by_key(|r| r.0);
        out.dedup_by_key(|r| r.0);
        Ok(out)
    }

    async fn mark_candles(
        &self,
        symbol: &str,
        span: MarkSpan,
        from_ms: u64,
        through_ms: u64,
    ) -> Result<Vec<MarkCandle>, ExchangeError> {
        let id = id_of(symbol)?;
        let mut out = Vec::new();
        let mut start = from_ms;
        while start <= through_ms {
            let end = (start + span.ms() * (MARK_PAGE - 1)).min(through_ms);
            let params = [
                ("category", "linear".to_string()),
                ("symbol", id.clone()),
                ("interval", span.code().to_string()),
                ("start", start.to_string()),
                ("end", end.to_string()),
                ("limit", MARK_PAGE.to_string()),
            ];
            out.extend(parse_marks(
                &self
                    .public_get("/v5/market/mark-price-kline", &params)
                    .await?,
            )?);
            start = end + span.ms();
        }
        out.sort_by(|a, b| a[0].total_cmp(&b[0]));
        out.dedup_by_key(|c| c[0] as u64);
        Ok(out)
    }

    async fn margin_tiers(&self, symbol: &str) -> Result<Vec<MarginTier>, ExchangeError> {
        let params = [
            ("category", "linear".to_string()),
            ("symbol", id_of(symbol)?),
        ];
        parse_tiers(&self.public_get("/v5/market/risk-limit", &params).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bybit_rows_parse_and_malformed_ones_are_errors() {
        let funding = json!({"list": [{"symbol": "ENAUSDT", "fundingRate": "-0.0005",
            "fundingRateTimestamp": "1798257600000"}]});
        assert_eq!(
            parse_funding(&funding).unwrap(),
            vec![(1_798_257_600_000, -0.0005)]
        );
        assert!(parse_funding(&json!({"list": [{"fundingRate": "x"}]})).is_err());
        let marks = json!({"list": [["1798257600000", "0.12815", "0.12824", "0.1272", "0.12752"]]});
        assert_eq!(
            parse_marks(&marks).unwrap(),
            vec![[1_798_257_600_000.0, 0.12815, 0.12824, 0.1272, 0.12752]]
        );
        assert!(parse_marks(&json!({"list": [["1", "2"]]})).is_err());
        assert!(parse_tiers(&json!({"list": []})).is_err());
    }

    #[test]
    fn the_margin_follows_the_tier_of_the_position_value() {
        let tiers = parse_tiers(&json!({"list": [
            {"riskLimitValue": "200000", "maintenanceMargin": "0.01", "mmDeduction": "20"},
            {"riskLimitValue": "20000", "maintenanceMargin": "0.009", "mmDeduction": ""}
        ]}))
        .unwrap();
        assert!((maintenance_margin(&tiers, 100.0) - 0.9).abs() < 1e-12);
        assert!((maintenance_margin(&tiers, 100_000.0) - 980.0).abs() < 1e-9);
        assert!((maintenance_margin(&tiers, 1_000_000.0) - 9_980.0).abs() < 1e-9);
    }
}
