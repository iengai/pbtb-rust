//! Bybit's public candles, read without a key.

use std::time::Duration;

use crate::domain::error::{DomainError, Retryability};
use crate::domain::kline::{Kline, KlineQuery, KlineRepository};
use async_trait::async_trait;
use serde::Deserialize;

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
    #[error("a candle of an unknown shape")]
    Row,
}

impl From<Fault> for DomainError {
    fn from(fault: Fault) -> Self {
        let retry = match fault {
            Fault::Http(_) | Fault::Status(_) | Fault::Refused(..) => Retryability::Transient,
            Fault::Body(_) | Fault::Row => Retryability::Permanent,
        };
        DomainError::repository_with("Failed to read candles from Bybit", retry, fault)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    ret_code: i64,
    #[serde(default)]
    ret_msg: String,
    #[serde(default)]
    result: Page,
}

#[derive(Default, Deserialize)]
struct Page {
    /// `[start ms, open, high, low, close, volume, turnover]`, newest first.
    #[serde(default)]
    list: Vec<Vec<String>>,
}

fn parse(body: &str) -> Result<Option<Vec<Kline>>, Fault> {
    let answer: Envelope = serde_json::from_str(body)?;
    match answer.ret_code {
        0 => {}
        PARAMS_ERROR => return Ok(None),
        code => return Err(Fault::Refused(code, answer.ret_msg)),
    }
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
    let list = answer.result.list.iter().rev();
    list.map(|row| candle(row).ok_or(Fault::Row))
        .collect::<Result<_, _>>()
        .map(Some)
}

pub struct BybitKlines {
    http: reqwest::Client,
}

impl BybitKlines {
    pub fn new() -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder().timeout(TIMEOUT).build()?;
        Ok(Self { http })
    }

    async fn fetch(&self, q: &KlineQuery) -> Result<Option<Vec<Kline>>, Fault> {
        let mut params = vec![
            ("category", "linear".to_string()),
            ("symbol", q.symbol.clone()),
            ("interval", q.interval.as_str().to_string()),
            ("limit", q.limit.to_string()),
        ];
        params.extend(q.end_ms.map(|ms| ("end", ms.to_string())));
        let response = self
            .http
            .get(format!("{BASE_URL}/v5/market/kline"))
            .query(&params)
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(Fault::Status(response.status()));
        }
        parse(&response.text().await?)
    }
}

#[async_trait]
impl KlineRepository for BybitKlines {
    async fn klines(&self, query: &KlineQuery) -> Result<Option<Vec<Kline>>, DomainError> {
        Ok(self.fetch(query).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candles_come_oldest_first() {
        let body = r#"{"retCode":0,"retMsg":"OK","result":{"list":[
            ["120000","2","3","1","2.5","10","25"],["60000","1","2","0.5","2","4","6"]]}}"#;
        let got = parse(body).unwrap().unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].start_ms, got[0].close), (60_000, 2.0));
        assert_eq!((got[1].high, got[1].volume), (3.0, 10.0));
    }

    #[test]
    fn an_unlisted_symbol_is_an_absence_and_a_refusal_a_fault() {
        let refused = |code| {
            parse(&format!(
                r#"{{"retCode":{code},"retMsg":"no","result":{{}}}}"#
            ))
        };
        assert!(matches!(refused(10001), Ok(None)));
        assert!(matches!(refused(10006), Err(Fault::Refused(10006, _))));
        assert!(matches!(
            parse(r#"{"retCode":0,"result":{"list":[["1","2"]]}}"#),
            Err(Fault::Row)
        ));
    }
}
