//! Where the daily market check is kept in the chart bucket: written by the
//! collector, read by the API. One object, overwritten by each day's check.

use crate::domain::error::DomainError;
use crate::domain::markettrend::{MarketTrend, MarketTrendRepository};
use crate::infra::aws_error::{repo_err, sdk_err};
use async_trait::async_trait;
use aws_sdk_s3::Client;
use aws_sdk_s3::primitives::ByteStream;

/// Under the chart prefix. No account id starts with an underscore, so it
/// never meets a tenant's own directory.
const KEY: &str = "_market/btc_trend.json";

pub struct S3MarketTrendStore {
    client: Client,
    bucket_name: String,
    key: String,
}

impl S3MarketTrendStore {
    pub fn new(client: Client, bucket_name: String, key_prefix: &str) -> Self {
        Self {
            client,
            bucket_name,
            key: format!("{}/{KEY}", key_prefix.trim_matches('/')),
        }
    }

    pub async fn put(&self, trend: &MarketTrend) -> Result<(), DomainError> {
        let body = serde_json::to_vec(trend)
            .map_err(|e| repo_err("Failed to serialize the market check", e))?;
        self.client
            .put_object()
            .bucket(&self.bucket_name)
            .key(&self.key)
            .body(ByteStream::from(body))
            .content_type("application/json")
            .send()
            .await
            .map_err(|e| sdk_err("Failed to write the market check to S3", e))?;
        Ok(())
    }
}

#[async_trait]
impl MarketTrendRepository for S3MarketTrendStore {
    async fn latest(&self) -> Result<Option<MarketTrend>, DomainError> {
        let output = match self
            .client
            .get_object()
            .bucket(&self.bucket_name)
            .key(&self.key)
            .send()
            .await
        {
            Ok(o) => o,
            Err(e) => {
                if e.as_service_error().is_some_and(|se| se.is_no_such_key()) {
                    return Ok(None);
                }
                return Err(sdk_err("Failed to read the market check from S3", e));
            }
        };
        let bytes = output
            .body
            .collect()
            .await
            .map_err(|e| repo_err("Failed to read the market check body", e))?
            .into_bytes();
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| repo_err("Failed to parse the market check", e))
    }
}
