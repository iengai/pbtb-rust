//! Bybit's public candles and tickers, read without a key.

use std::time::Duration;

use crate::domain::error::{DomainError, Retryability};
use crate::domain::kline::{Kline, KlineQuery, KlineRepository};
use crate::domain::ticker::{Funding, Ticker, TickerRepository};
use async_trait::async_trait;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

const BASE_URL: &str = "https://api.bybit.com";
/// Shorter than the API function's own limit, so a hang ends as an answer.
const TIMEOUT: Duration = Duration::from_secs(8);
/// The spot figure is an extra, which the contract's own do not wait long for;
/// it leaves room for the waits of `RATE_LIMIT_WAITS`.
const SPOT_TIMEOUT: Duration = Duration::from_millis(2500);
/// Bybit's "params error", which an unlisted symbol gets.
const PARAMS_ERROR: i64 = 10001;
/// Bybit's "too many visits" and "over the IP limit".
const RATE_LIMITED: [i64; 2] = [10006, 10018];
/// The waits before asking again after such an answer. The API function goes out
/// by an address it shares with other AWS customers, and Bybit counts requests
/// by address, so others can spend the limit for a moment.
const RATE_LIMIT_WAITS: [Duration; 2] = [Duration::from_millis(400), Duration::from_millis(1200)];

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
            turnover: number(6)?,
        })
    };
    rows.iter()
        .rev()
        .map(|row| candle(row).ok_or(Fault::Row))
        .collect()
}

/// Bybit writes a figure it does not have as an empty string.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct TickerRow {
    last_price: String,
    mark_price: String,
    index_price: String,
    price_24h_pcnt: String,
    high_price_24h: String,
    low_price_24h: String,
    volume_24h: String,
    turnover_24h: String,
    open_interest: String,
    open_interest_value: String,
    bid1_price: String,
    ask1_price: String,
    /// Empty on a contract that settles no funding, as a dated one.
    funding_rate: String,
    next_funding_time: String,
    funding_interval_hour: String,
}

#[derive(Deserialize)]
struct SpotRow {
    #[serde(rename = "turnover24h")]
    turnover_24h: String,
}

/// The spot symbol of a contract's coin. A contract on a cheap coin counts it
/// by the thousand or more, as `1000PEPEUSDT` and `SHIB1000USDT`; spot does not.
fn spot_symbol(contract: &str) -> String {
    let coin = contract.strip_suffix("USDT").unwrap_or(contract);
    let thousands = |digits: &str| digits.len() >= 4 && digits.trim_end_matches('0') == "1";
    let digits = coin.len() - coin.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let bare = if thousands(&coin[..digits]) {
        &coin[digits..]
    } else {
        coin.strip_suffix("1000").unwrap_or(coin)
    };
    if bare.is_empty() {
        return contract.to_string();
    }
    format!("{bare}{}", &contract[coin.len()..])
}

fn ticker(row: &TickerRow) -> Result<Ticker, Fault> {
    let figure = |text: &str| match text {
        "" => Ok(None),
        text => text.parse::<f64>().map(Some).map_err(|_| Fault::Row),
    };
    let price = |text: &str| figure(text)?.ok_or(Fault::Row);
    let funding = figure(&row.funding_rate)?
        .map(|rate| {
            Ok::<_, Fault>(Funding {
                rate,
                next_ms: row.next_funding_time.parse().map_err(|_| Fault::Row)?,
                interval_hours: figure(&row.funding_interval_hour)?,
            })
        })
        .transpose()?;
    Ok(Ticker {
        last: price(&row.last_price)?,
        mark: price(&row.mark_price)?,
        index: figure(&row.index_price)?,
        change_24h: figure(&row.price_24h_pcnt)?,
        high_24h: figure(&row.high_price_24h)?,
        low_24h: figure(&row.low_price_24h)?,
        volume_24h: figure(&row.volume_24h)?,
        turnover_24h: figure(&row.turnover_24h)?,
        spot_turnover_24h: None,
        open_interest: figure(&row.open_interest)?,
        open_interest_value: figure(&row.open_interest_value)?,
        bid: figure(&row.bid1_price)?,
        ask: figure(&row.ask1_price)?,
        funding,
    })
}

/// The answer of `ask`, asked again while it is that the limit is spent.
async fn past_rate_limit<T, F, A>(ask: F) -> Result<T, Fault>
where
    F: Fn() -> A,
    A: Future<Output = Result<T, Fault>>,
{
    for wait in RATE_LIMIT_WAITS {
        match ask().await {
            Err(Fault::Refused(code, _)) if RATE_LIMITED.contains(&code) => {
                tokio::time::sleep(wait).await
            }
            answer => return answer,
        }
    }
    ask().await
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
        category: &str,
        params: &[(&str, String)],
    ) -> Result<Option<Vec<T>>, Fault> {
        past_rate_limit(|| self.ask(path, category, params)).await
    }

    async fn ask<T: DeserializeOwned>(
        &self,
        path: &str,
        category: &str,
        params: &[(&str, String)],
    ) -> Result<Option<Vec<T>>, Fault> {
        let response = self
            .http
            .get(format!("{BASE_URL}{path}"))
            .query(&[("category", category)])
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
        let rows = self.read("/v5/market/kline", "linear", &params).await?;
        Ok(rows.map(candles).transpose()?)
    }
}

#[async_trait]
impl TickerRepository for BybitMarket {
    async fn ticker(&self, symbol: &str) -> Result<Option<Ticker>, DomainError> {
        let contract = [("symbol", symbol.to_string())];
        let spot = [("symbol", spot_symbol(symbol))];
        let path = "/v5/market/tickers";
        let (rows, spot) = tokio::join!(
            self.read::<TickerRow>(path, "linear", &contract),
            tokio::time::timeout(SPOT_TIMEOUT, self.read::<SpotRow>(path, "spot", &spot)),
        );
        let rows = rows?.unwrap_or_default();
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let spot_turnover_24h = match spot {
            Ok(Ok(rows)) => rows.and_then(|rows| rows.first()?.turnover_24h.parse().ok()),
            Ok(Err(e)) => {
                tracing::warn!(%symbol, error = %e, "spot ticker not read");
                None
            }
            Err(_) => {
                tracing::warn!(%symbol, "spot ticker not read in time");
                None
            }
        };
        Ok(Some(Ticker {
            spot_turnover_24h,
            ..ticker(row)?
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn candles_come_oldest_first() {
        let body = r#"{"retCode":0,"retMsg":"OK","result":{"list":[
            ["120000","2","3","1","2.5","10","25"],["60000","1","2","0.5","2","4","6"]]}}"#;
        let got = candles(rows(body).unwrap().unwrap()).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].start_ms, got[0].close), (60_000, 2.0));
        assert_eq!(
            (got[1].high, got[1].volume, got[1].turnover),
            (3.0, 10.0, 25.0)
        );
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

    #[tokio::test]
    async fn a_spent_limit_is_asked_past_and_other_faults_are_not() {
        let ask = async |refusals: usize, code: i64| {
            let asked = AtomicUsize::new(0);
            let answer = past_rate_limit(|| async {
                if asked.fetch_add(1, Ordering::Relaxed) < refusals {
                    return Err(Fault::Refused(code, "no".into()));
                }
                Ok(())
            })
            .await;
            (answer.is_ok(), asked.into_inner())
        };
        assert_eq!(ask(0, 10006).await, (true, 1));
        assert_eq!(ask(2, 10006).await, (true, 3));
        assert_eq!(ask(9, 10018).await, (false, 3));
        assert_eq!(ask(9, 10016).await, (false, 1));
    }

    #[test]
    fn a_ticker_reads_every_figure_and_an_empty_one_as_none() {
        let read = |rate: &str, bid: &str| {
            let body = format!(
                r#"{{"retCode":0,"result":{{"category":"linear","list":[{{"symbol":"REDUSDT",
                "lastPrice":"0.135","indexPrice":"0.1345","markPrice":"0.134",
                "prevPrice24h":"0.1","price24hPcnt":"0.35","highPrice24h":"0.14",
                "lowPrice24h":"0.09","openInterest":"1000","openInterestValue":"134",
                "turnover24h":"250.5","volume24h":"2000","fundingRate":"{rate}",
                "nextFundingTime":"1798646400000","fundingIntervalHour":"8",
                "bid1Price":"{bid}","ask1Price":"0.1351"}}]}}}}"#
            );
            ticker(&rows::<TickerRow>(&body).unwrap().unwrap()[0])
        };
        let whole = Ticker {
            last: 0.135,
            mark: 0.134,
            index: Some(0.1345),
            change_24h: Some(0.35),
            high_24h: Some(0.14),
            low_24h: Some(0.09),
            volume_24h: Some(2000.0),
            turnover_24h: Some(250.5),
            spot_turnover_24h: None,
            open_interest: Some(1000.0),
            open_interest_value: Some(134.0),
            bid: Some(0.1349),
            ask: Some(0.1351),
            funding: Some(Funding {
                rate: -0.031,
                next_ms: 1_798_646_400_000,
                interval_hours: Some(8.0),
            }),
        };
        assert_eq!(read("-0.031", "0.1349").unwrap(), whole);
        let bare = Ticker {
            bid: None,
            funding: None,
            ..whole
        };
        assert_eq!(read("", "").unwrap(), bare);
        assert!(matches!(read("x", ""), Err(Fault::Row)));
        assert!(matches!(ticker(&TickerRow::default()), Err(Fault::Row)));
    }

    #[test]
    fn a_contract_by_the_thousand_has_its_coins_own_spot_market() {
        for (contract, spot) in [
            ("SOLUSDT", "SOLUSDT"),
            ("1000PEPEUSDT", "PEPEUSDT"),
            ("1000000MOGUSDT", "MOGUSDT"),
            ("SHIB1000USDT", "SHIBUSDT"),
            ("1INCHUSDT", "1INCHUSDT"),
            ("币安人生USDT", "币安人生USDT"),
            ("1000USDT", "1000USDT"),
            ("USDT", "USDT"),
        ] {
            assert_eq!(spot_symbol(contract), spot);
        }
    }
}
