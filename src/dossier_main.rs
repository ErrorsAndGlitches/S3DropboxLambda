//! The update itself: zip in, Dropbox brought in line with the zip's manifest.

use crate::dbx_files::Publisher;
use crate::manifest::Manifest;
use crate::zip_artifact::DossierArtifact;
use anyhow::{bail, Context, Result};
use async_trait::async_trait;

/// Where the zip comes from (S3 in the Lambda, a local file in the CLI).
#[async_trait]
pub trait ZipSource: Send + Sync {
    async fn fetch_zip(&self, bucket: &str, key: &str) -> Result<Vec<u8>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateSummary {
    pub deleted: usize,
    pub uploaded: usize,
    pub manifest_files: usize,
}

/// Deletes PDFs missing from the new manifest, uploads the new or changed ones, then
/// replaces the manifest. The manifest goes last and only after every upload is confirmed,
/// so a failed run leaves the old manifest and is redone in full by the next run.
pub async fn update<S, P>(
    source: &S,
    publisher: &P,
    current_manifest: &Manifest,
    bucket: &str,
    key: &str,
) -> Result<UpdateSummary>
where
    S: ZipSource + ?Sized,
    P: Publisher + ?Sized,
{
    let bytes = source
        .fetch_zip(bucket, key)
        .await
        .with_context(|| format!("unable to fetch s3://{bucket}/{key}"))?;
    let artifact = DossierArtifact::from_zip(&bytes)?;
    drop(bytes);

    let to_remove = artifact.filenames_to_remove(current_manifest);
    let to_update = artifact.zip_file_entries_to_update(current_manifest);
    // Invariant from DossierArtifact::from_entries; checked so a future break fails loudly.
    let changed = artifact.manifest().files_to_update(current_manifest).len();
    if to_update.len() != changed {
        bail!(
            "{changed} changed manifest entries but {} matching PDFs; refusing to publish",
            to_update.len()
        );
    }

    publisher.delete_pdfs(&to_remove).await?;
    publisher.upload_pdfs(&to_update).await?;
    publisher.upload_manifest(artifact.manifest()).await?;

    Ok(UpdateSummary {
        deleted: to_remove.len(),
        uploaded: to_update.len(),
        manifest_files: artifact.manifest().file_states.len(),
    })
}
