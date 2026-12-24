//! The AWS side: S3 for the zip, SSM Parameter Store for the Dropbox credential. Both are
//! read-only; nothing is ever written back.

use crate::credential::ParameterStore;
use crate::dossier_main::ZipSource;
use crate::secret::Secret;
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;

/// Largest compressed zip the Lambda downloads (it is held in memory).
pub const MAX_ZIP_BYTES: u64 = 256 * 1024 * 1024;

pub struct S3ZipSource {
    client: aws_sdk_s3::Client,
}

impl S3ZipSource {
    pub fn new(client: aws_sdk_s3::Client) -> Self {
        S3ZipSource { client }
    }
}

#[async_trait]
impl ZipSource for S3ZipSource {
    async fn fetch_zip(&self, bucket: &str, key: &str) -> Result<Vec<u8>> {
        let object = self
            .client
            .get_object()
            .bucket(bucket)
            .key(key)
            .send()
            .await
            .map_err(|e| {
                anyhow!(
                    "S3 GetObject failed: {}",
                    aws_sdk_s3::error::DisplayErrorContext(e)
                )
            })?;
        if let Some(length) = object.content_length {
            if length < 0 || length as u64 > MAX_ZIP_BYTES {
                anyhow::bail!(
                    "the zip is {length} bytes; at most {MAX_ZIP_BYTES} bytes are accepted"
                );
            }
        } else {
            anyhow::bail!("S3 did not report the size of the zip");
        }
        let bytes = object
            .body
            .collect()
            .await
            .context("unable to read the S3 object body")?;
        Ok(bytes.into_bytes().to_vec())
    }
}

pub struct SsmParameterStore {
    client: aws_sdk_ssm::Client,
}

impl SsmParameterStore {
    pub fn new(client: aws_sdk_ssm::Client) -> Self {
        SsmParameterStore { client }
    }
}

#[async_trait]
impl ParameterStore for SsmParameterStore {
    async fn get_decrypted(&self, name: &str) -> Result<Secret> {
        let output = self
            .client
            .get_parameter()
            .name(name)
            .with_decryption(true)
            .send()
            .await
            .map_err(|e| {
                anyhow!(
                    "SSM GetParameter for {name} failed: {}",
                    aws_sdk_ssm::error::DisplayErrorContext(e)
                )
            })?;
        output
            .parameter
            .and_then(|p| p.value)
            .map(Secret::new)
            .ok_or_else(|| anyhow!("SSM parameter {name} has no value"))
    }
}
