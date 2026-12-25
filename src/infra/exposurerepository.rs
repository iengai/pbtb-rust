use crate::domain::error::DomainError;
use crate::domain::exposure::{Exposure, ExposureRepository};
use crate::infra::aws_error::{repo_err, sdk_err};
use async_trait::async_trait;
use aws_sdk_s3::Client;
use aws_sdk_s3::primitives::ByteStream;
use std::collections::HashMap;

/// `<prefix>/{user_id}/#exposure.json` in the chart bucket, beside the tenant's
/// return series. A bot id cannot hold a `#`, so no bot's series has this key.
fn exposure_key(prefix: &str, user_id: &str) -> String {
    format!("{}/{user_id}/#exposure.json", prefix.trim_matches('/'))
}

/// One object per tenant, written by the collector and read by the API.
pub struct S3ExposureRepository {
    client: Client,
    bucket_name: String,
    key_prefix: String,
}

impl S3ExposureRepository {
    pub fn new(client: Client, bucket_name: String, key_prefix: String) -> Self {
        Self {
            client,
            bucket_name,
            key_prefix,
        }
    }
}

#[async_trait]
impl ExposureRepository for S3ExposureRepository {
    async fn get(&self, user_id: &str) -> Result<HashMap<String, Exposure>, DomainError> {
        let output = match self
            .client
            .get_object()
            .bucket(&self.bucket_name)
            .key(exposure_key(&self.key_prefix, user_id))
            .send()
            .await
        {
            Ok(o) => o,
            Err(e) if e.as_service_error().is_some_and(|se| se.is_no_such_key()) => {
                return Ok(HashMap::new());
            }
            Err(e) => return Err(sdk_err("Failed to read the exposures from S3", e)),
        };
        let bytes = output
            .body
            .collect()
            .await
            .map_err(|e| repo_err("Failed to read the exposures body", e))?
            .into_bytes();
        serde_json::from_slice(&bytes)
            .map_err(|e| repo_err("Failed to parse the exposures JSON", e))
    }

    async fn put(
        &self,
        user_id: &str,
        exposures: &HashMap<String, Exposure>,
    ) -> Result<(), DomainError> {
        let body = serde_json::to_vec(exposures)
            .map_err(|e| repo_err("Failed to serialize the exposures", e))?;
        self.client
            .put_object()
            .bucket(&self.bucket_name)
            .key(exposure_key(&self.key_prefix, user_id))
            .body(ByteStream::from(body))
            .content_type("application/json")
            .send()
            .await
            .map_err(|e| sdk_err("Failed to write the exposures to S3", e))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::bot::Bot;

    #[test]
    fn the_key_is_the_tenants_and_no_bots() {
        assert_eq!(exposure_key("/charts/", "u-1"), "charts/u-1/#exposure.json");
        assert!(Bot::validate_name("#exposure").is_err());
    }
}
