//! Where finished objects go: S3 in the container, a directory when run by hand.

use std::path::PathBuf;

use async_trait::async_trait;

#[async_trait]
pub trait Put: Send + Sync {
    async fn put(&self, key: &str, body: Vec<u8>) -> anyhow::Result<()>;
}

/// `s3://<bucket>/<key>`; the key already carries the prefix.
pub struct S3Put {
    pub client: aws_sdk_s3::Client,
    pub bucket: String,
}

#[async_trait]
impl Put for S3Put {
    async fn put(&self, key: &str, body: Vec<u8>) -> anyhow::Result<()> {
        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .content_type("application/gzip")
            .body(body.into())
            .send()
            .await?;
        Ok(())
    }
}

/// `<root>/<key>`, creating directories as needed.
pub struct DirPut(pub PathBuf);

#[async_trait]
impl Put for DirPut {
    async fn put(&self, key: &str, body: Vec<u8>) -> anyhow::Result<()> {
        let path = self.0.join(key);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(path, body).await?;
        Ok(())
    }
}
