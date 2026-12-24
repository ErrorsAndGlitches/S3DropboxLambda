//! One Lambda invocation: event in, Dropbox updated.

use crate::credential::{AccessToken, DropboxCredential, ParameterStore, TokenRefresher};
use crate::dbx_files::{fetch_current_manifest, DbxFiles};
use crate::dossier_main::{update, UpdateSummary, ZipSource};
use crate::dropbox::DropboxApi;
use crate::event::{zip_location, S3Event};
use anyhow::{Context, Result};

/// Name of the environment variable that holds the SSM parameter *name* of the credential.
pub const CREDENTIAL_PARAM_ENV: &str = "DBX_CREDENTIAL_SSM_PARAM";

/// Reads the SSM parameter name from the environment.
pub fn credential_param_from_env() -> Result<String> {
    match std::env::var(CREDENTIAL_PARAM_ENV) {
        Ok(name) if !name.trim().is_empty() => Ok(name),
        _ => anyhow::bail!("environment variable {CREDENTIAL_PARAM_ENV} is not set"),
    }
}

/// Handles one S3 event. The credential is read from SSM and refreshed to a new access
/// token on every call; nothing is cached or written back.
pub async fn handle_event<P, T, S, A, F>(
    param_name: &str,
    event: &S3Event,
    params: &P,
    refresher: &T,
    source: &S,
    make_api: F,
) -> Result<UpdateSummary>
where
    P: ParameterStore + ?Sized,
    T: TokenRefresher + ?Sized,
    S: ZipSource + ?Sized,
    A: DropboxApi,
    F: FnOnce(AccessToken) -> A,
{
    let (bucket, key) = zip_location(event)?;
    tracing::info!("Dossier zip is s3://{bucket}/{key}");

    tracing::info!("Fetching Dropbox credential from SSM parameter {param_name}");
    let raw = params.get_decrypted(param_name).await?;
    let credential = DropboxCredential::parse(&raw)?;
    drop(raw);

    tracing::info!("Refreshing Dropbox access token");
    let token = refresher.refresh(&credential).await?;
    drop(credential);

    let files = DbxFiles::new(make_api(token));
    let current = fetch_current_manifest(files.api()).await?;
    let summary = update(source, &files, &current, &bucket, &key)
        .await
        .context("updating Dropbox failed")?;
    tracing::info!(
        "Dropbox updated: {} deleted, {} uploaded, {} files in manifest",
        summary.deleted,
        summary.uploaded,
        summary.manifest_files
    );
    Ok(summary)
}
