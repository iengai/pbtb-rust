//! Bybit's public candles and funding rates, read without a key.

use std::time::Duration;

use crate::domain::error::{DomainError, Retryability};
use crate::domain::funding::{FundingRate, FundingRateRepository};
use crate::domain::kline::{Kline, KlineQuery, KlineRepository};
use async_trait::async_trait;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

const BASE_URL: &str = "https://api.bybit.com";
/// Shorter than the API function's own limit, so a hang ends as an answer.
const TIMEOUT: Duration = Duration::from_secs(8);
/// Bybit's "params error", which an unlisted symbol gets.
const PARAMS_ERROR: i64 = 10001;

#[derive(Debug, thiserror::Error)]
enum Fault {
    #[error("{0}")]
    Http(#[from] reqwest::Error),
    #[error("HTTP {0}")]
    Status(reqwest::StatusCode),
    #[error("{0}")]
    Body(#[from] serde_json::Error),
    #[error("retCode {0}: {1}")]
    Refused(i64, String),
    #[error("a row of an unknown shape")]
    Row,
}

impl From<Fault> for DomainError {
    fn from(fault: Fault) -> Self {
        let retry = match fault {
            Fault::Http(_) | Fault::Status(_) | Fault::Refused(..) => Retryability::Transient,
            Fault::Body(_) | Fault::Row => Retryability::Permanent,
        };
        DomainError::repository_with("Failed to read market data from Bybit", retry, fault)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    ret_code: i64,
    #[serde(default)]
    ret_msg: String,
    /// Holds no list on a refusal.
    #[serde(default)]
    result: Value,
}

#[derive(Deserialize)]
struct Page<T> {
    list: Vec<T>,
}

/// The rows of an answer; `None` for a symbol Bybit does not list.
fn rows<T: DeserializeOwned>(body: &str) -> Result<Option<Vec<T>>, Fault> {
    let answer: Envelope = serde_json::from_str(body)?;
    match answer.ret_code {
        0 => Ok(Some(serde_json::from_value::<Page<T>>(answer.result)?.list)),
        PARAMS_ERROR => Ok(None),
        code => Err(Fault::Refused(code, answer.ret_msg)),
    }
}

/// Bybit's rows, `[start ms, open, high, low, close, volume, turnover]` newest
/// first, as candles oldest first.
fn candles(rows: Vec<Vec<String>>) -> Result<Vec<Kline>, Fault> {
    let candle = |row: &Vec<String>| {
        let number = |i: usize| row.get(i)?.parse::<f64>().ok();
        Some(Kline {
            start_ms: row.first()?.parse().ok()?,
            open: number(1)?,
            high: number(2)?,
            low: number(3)?,
            close: number(4)?,
            volume: number(5)?,
        })
    };
    rows.iter()
        .rev()
        .map(|row| candle(row).ok_or(Fault::Row))
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ticker {
    mark_price: String,
    /// Empty on a contract that settles no funding, as a dated one.
    funding_rate: String,
    next_funding_time: String,
    #[serde(default)]
    funding_interval_hour: String,
}

fn funding(t: &Ticker) -> Result<Option<FundingRate>, Fault> {
    if t.funding_rate.is_empty() {
        return Ok(None);
    }
    let rate = || {
        Some(FundingRate {
            rate: t.funding_rate.parse().ok()?,
            next_ms: t.next_funding_time.parse().ok()?,
            interval_hours: t.funding_interval_hour.parse().ok(),
            mark: t.mark_price.parse().ok()?,
        })
    };
    rate().map(Some).ok_or(Fault::Row)
}

pub struct BybitMarket {
    http: reqwest::Client,
}

impl BybitMarket {
    pub fn new() -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder().timeout(TIMEOUT).build()?;
        Ok(Self { http })
    }

    async fn read<T: DeserializeOwned>(
        &self,
        path: &str,
        params: &[(&str, String)],
    ) -> Result<Option<Vec<T>>, Fault> {
        let response = self
            .http
            .get(format!("{BASE_URL}{path}"))
            .query(&[("category", "linear")])
            .query(params)
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(Fault::Status(response.status()));
        }
        rows(&response.text().await?)
    }
}

#[async_trait]
impl KlineRepository for BybitMarket {
    async fn klines(&self, q: &KlineQuery) -> Result<Option<Vec<Kline>>, DomainError> {
        let mut params = vec![
            ("symbol", q.symbol.clone()),
            ("interval", q.interval.as_str().to_string()),
            ("limit", q.limit.to_string()),
        ];
        params.extend(q.end_ms.map(|ms| ("end", ms.to_string())));
        let rows = self.read("/v5/market/kline", &params).await?;
        Ok(rows.map(candles).transpose()?)
    }
}

#[async_trait]
impl FundingRateRepository for BybitMarket {
    async fn funding_rate(&self, symbol: &str) -> Result<Option<FundingRate>, DomainError> {
        let params = [("symbol", symbol.to_string())];
        let rows = self.read("/v5/market/tickers", &params).await?;
        match rows.as_deref() {
            Some([ticker, ..]) => Ok(funding(ticker)?),
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candles_come_oldest_first() {
        let body = r#"{"retCode":0,"retMsg":"OK","result":{"list":[
            ["120000","2","3","1","2.5","10","25"],["60000","1","2","0.5","2","4","6"]]}}"#;
        let got = candles(rows(body).unwrap().unwrap()).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].start_ms, got[0].close), (60_000, 2.0));
        assert_eq!((got[1].high, got[1].volume), (3.0, 10.0));
    }

    #[test]
    fn an_unlisted_symbol_is_an_absence_and_a_refusal_a_fault() {
        let refused = |code| {
            rows::<Vec<String>>(&format!(
                r#"{{"retCode":{code},"retMsg":"no","result":{{}}}}"#
            ))
        };
        assert!(matches!(refused(10001), Ok(None)));
        assert!(matches!(refused(10006), Err(Fault::Refused(10006, _))));
        assert!(matches!(
            candles(vec![vec!["1".into(), "2".into()]]),
            Err(Fault::Row)
        ));
    }
    #[test]
    fn a_ticker_says_what_funding_costs_next() {
        let ticker = |rate: &str| {
            let body = format!(
                r#"{{"retCode":0,"result":{{"category":"linear","list":[{{"symbol":"REDUSDT",
                "markPrice":"0.134","fundingRate":"{rate}","nextFundingTime":"1798646400000",
                "fundingIntervalHour":"8"}}]}}}}"#
            );
            funding(&rows::<Ticker>(&body).unwrap().unwrap()[0])
        };
        let got = ticker("-0.031").unwrap().unwrap();
        assert_eq!((got.rate, got.mark), (-0.031, 0.134));
        assert_eq!(got.next_ms, 1_798_646_400_000);
        assert_eq!(got.interval_hours, Some(8.0));
        assert_eq!(ticker("").unwrap(), None);
        assert!(matches!(ticker("x"), Err(Fault::Row)));
    }
}
