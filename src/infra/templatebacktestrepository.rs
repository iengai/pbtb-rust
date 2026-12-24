use crate::domain::error::DomainError;
use crate::domain::templatebacktest::{TemplateBacktestRepository, TemplateBacktestRow};
use crate::infra::aws_error::{repo_err, sdk_err};
use async_trait::async_trait;
use aws_sdk_s3::Client;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Reads `backtests/` in the config bucket.
pub struct S3TemplateBacktestRepository {
    client: Client,
    bucket_name: String,
}

impl S3TemplateBacktestRepository {
    pub fn new(client: Client, bucket_name: String) -> Self {
        Self {
            client,
            bucket_name,
        }
    }

    async fn read<T: DeserializeOwned>(&self, stem: &str) -> Result<Option<T>, DomainError> {
        let output = match self
            .client
            .get_object()
            .bucket(&self.bucket_name)
            .key(backtest_key(stem))
            .send()
            .await
        {
            Ok(o) => o,
            Err(e) => {
                if e.as_service_error().is_some_and(|se| se.is_no_such_key()) {
                    return Ok(None);
                }
                return Err(sdk_err("Failed to read a template backtest from S3", e));
            }
        };
        let bytes = output
            .body
            .collect()
            .await
            .map_err(|e| repo_err("Failed to read a template backtest body", e))?
            .into_bytes();
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| repo_err("Failed to parse a template backtest", e))
    }
}

fn backtest_key(stem: &str) -> String {
    format!("backtests/{stem}.json")
}

fn named_row(headline: Value) -> Option<TemplateBacktestRow> {
    let Some(name) = headline["name"].as_str() else {
        tracing::warn!("a row of backtests/index.json names no template; left out");
        return None;
    };
    Some(TemplateBacktestRow {
        template_name: name.to_owned(),
        headline,
    })
}

#[async_trait]
impl TemplateBacktestRepository for S3TemplateBacktestRepository {
    async fn index(&self) -> Result<Vec<TemplateBacktestRow>, DomainError> {
        let rows: Vec<Value> = self.read("index").await?.unwrap_or_default();
        Ok(rows.into_iter().filter_map(named_row).collect())
    }

    async fn get(&self, template_name: &str) -> Result<Option<Value>, DomainError> {
        self.read(template_name).await
    }
}
