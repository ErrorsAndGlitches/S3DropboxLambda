//! The AWS side: S3 for the zip, SSM Parameter Store for the Dropbox credential. Both are
//! read-only; nothing is ever written back.

use crate::credential::ParameterStore;
use crate::dossier_main::ZipSource;
use crate::secret::Secret;
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;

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
