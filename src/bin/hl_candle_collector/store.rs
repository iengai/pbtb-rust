//! The market-data bucket: the candles, one object per coin and UTC day written
//! once, and the turnover table, one object rewritten by every run from the
//! market recorder's tickers.

use anyhow::{Context, Result};
use aws_sdk_s3::Client;
use aws_sdk_s3::primitives::ByteStream;
use serde_json::Value;

use crate::config::{CandlesConfig, TurnoverConfig};
use crate::days::ymd;
use crate::turnover::TurnoverTable;

pub fn day_key(prefix: &str, coin: &str, day: i64) -> String {
    format!("{}/{coin}/{}.json", prefix.trim_end_matches('/'), ymd(day))
}

/// The prefix of one day's recorded tickers.
pub fn tickers_prefix(prefix: &str, day: i64) -> String {
    format!("{}/dt={}/", prefix.trim_end_matches('/'), ymd(day))
}

pub struct CandleStore {
    client: Client,
    bucket: String,
    prefix: String,
}

impl CandleStore {
    pub fn new(client: Client, cfg: &CandlesConfig) -> Self {
        Self {
            client,
            bucket: cfg.bucket_name.clone(),
            prefix: cfg.key_prefix.clone(),
        }
    }

    /// Whether the day is stored. Needs `s3:ListBucket`, or an absent key
    /// reads as 403 rather than 404.
    pub async fn has_day(&self, coin: &str, day: i64) -> Result<bool> {
        match self
            .client
            .head_object()
            .bucket(&self.bucket)
            .key(day_key(&self.prefix, coin, day))
            .send()
            .await
        {
            Ok(_) => Ok(true),
            Err(e) if e.as_service_error().is_some_and(|se| se.is_not_found()) => Ok(false),
            Err(e) => Err(anyhow::Error::new(e).context("head candle object")),
        }
    }

    /// Whether any day of `coin` is stored.
    pub async fn has_any(&self, coin: &str) -> Result<bool> {
        let out = self
            .client
            .list_objects_v2()
            .bucket(&self.bucket)
            .prefix(format!("{}/{coin}/", self.prefix.trim_end_matches('/')))
            .max_keys(1)
            .send()
            .await
            .context("list candle objects")?;
        Ok(out.key_count().unwrap_or(0) > 0)
    }

    pub async fn put_day(&self, coin: &str, day: i64, rows: &[Value]) -> Result<()> {
        let body = serde_json::to_vec(rows).context("serialize candles")?;
        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(day_key(&self.prefix, coin, day))
            .body(ByteStream::from(body))
            .content_type("application/json")
            .send()
            .await
            .context("put candle object")?;
        Ok(())
    }
}

pub struct TurnoverStore {
    client: Client,
    bucket: String,
    tickers_prefix: String,
    key: String,
}

impl TurnoverStore {
    pub fn new(client: Client, bucket: &str, cfg: &TurnoverConfig) -> Self {
        Self {
            client,
            bucket: bucket.to_string(),
            tickers_prefix: cfg.tickers_prefix.clone(),
            key: cfg.key.clone(),
        }
    }

    /// The first tickers object of `day`, still gzipped; `None` when the day
    /// has none. Keys start with the time of their first row and S3 lists in
    /// key order, so the first key is the day's earliest object.
    pub async fn first_tickers(&self, day: i64) -> Result<Option<Vec<u8>>> {
        let listed = self
            .client
            .list_objects_v2()
            .bucket(&self.bucket)
            .prefix(tickers_prefix(&self.tickers_prefix, day))
            .max_keys(1)
            .send()
            .await
            .context("list tickers objects")?;
        let Some(key) = listed.contents().first().and_then(|o| o.key()) else {
            return Ok(None);
        };
        let object = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await
            .with_context(|| format!("get {key}"))?;
        let body = object
            .body
            .collect()
            .await
            .with_context(|| format!("read {key}"))?;
        Ok(Some(body.to_vec()))
    }

    pub async fn put_table(&self, table: &TurnoverTable) -> Result<()> {
        let body = serde_json::to_vec(table).context("serialize the turnover table")?;
        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(&self.key)
            .body(ByteStream::from(body))
            .content_type("application/json")
            .send()
            .await
            .context("put the turnover table")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_is_keyed_by_coin_and_date() {
        assert_eq!(
            day_key("hyperliquid/1m/", "BTC", 20_720),
            "hyperliquid/1m/BTC/2026-09-24.json"
        );
    }

    #[test]
    fn a_day_of_tickers_is_listed_under_its_date() {
        assert_eq!(
            tickers_prefix("live/bybit/tickers", 20_720),
            "live/bybit/tickers/dt=2026-09-24/"
        );
    }
}
