//! Publishes PDFs and the manifest through a [`DropboxApi`], keeping the folder hierarchy.

use crate::dropbox::{DbxError, DropboxApi, FinishEntry, FinishResult};
use crate::manifest::{Manifest, MANIFEST_FILENAME};
use crate::zip_artifact::ZipFileEntry;
use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;

const ROOT_FOLDER: &str = "/";

/// Dropbox accepts at most 1000 entries per finish batch.
pub const MAX_FINISH_BATCH: usize = 1000;

/// Dropbox accepts at most 150 MiB in one upload request; larger files are not supported.
pub const MAX_UPLOAD_BYTES: usize = 150 * 1024 * 1024;

/// What `dossier_main::update` needs from the destination.
#[async_trait]
pub trait Publisher: Send + Sync {
    async fn delete_pdfs(&self, pdf_filenames: &[String]) -> Result<()>;
    async fn upload_pdfs(&self, pdf_entries: &[&ZipFileEntry]) -> Result<()>;
    async fn upload_manifest(&self, manifest: &Manifest) -> Result<()>;
}

pub struct DbxFiles<A> {
    api: A,
}

impl<A: DropboxApi> DbxFiles<A> {
    pub fn new(api: A) -> Self {
        DbxFiles { api }
    }

    pub fn api(&self) -> &A {
        &self.api
    }

    async fn delete_pdf(&self, pdf_filename: &str) -> Result<()> {
        tracing::info!("Deleting PDF file from Dbx: {pdf_filename}");
        let full_path = format!("/{pdf_filename}");
        self.delete_if_present(&full_path).await?;
        self.delete_empty_folders_upward(parent_of(&full_path))
            .await
    }

    /// Deleting something that is already gone is success: a retried run must not fail on
    /// the files its failed predecessor already removed.
    async fn delete_if_present(&self, path: &str) -> Result<()> {
        match self.api.delete(path).await {
            Ok(()) => Ok(()),
            Err(DbxError::NotFound(_)) => {
                tracing::info!("Already absent from Dbx: {path}");
                Ok(())
            }
            Err(e) => {
                Err(anyhow!(e)).with_context(|| format!("unable to delete {path} from Dropbox"))
            }
        }
    }

    /// Removes `folder` and then its parents while each one is empty. Stops at the root.
    async fn delete_empty_folders_upward(&self, start: String) -> Result<()> {
        let mut folder = start;
        loop {
            if folder == ROOT_FOLDER {
                tracing::info!("Not deleting root folder");
                return Ok(());
            }
            match self.folder_is_empty(&folder).await? {
                None => {
                    tracing::info!("Folder is already gone: {folder}");
                    return Ok(());
                }
                Some(false) => {
                    tracing::info!("Folder contains contents. Not deleting: {folder}");
                    return Ok(());
                }
                Some(true) => {
                    tracing::info!("Deleting folder in Dbx: {folder}");
                    self.delete_if_present(&folder).await?;
                    folder = parent_of(&folder);
                }
            }
        }
    }

    /// `None` when the folder does not exist. Follows the listing cursor across pages and
    /// stops at the first entry found.
    async fn folder_is_empty(&self, folder: &str) -> Result<Option<bool>> {
        let mut page = match self.api.list_folder(folder).await {
            Ok(page) => page,
            Err(DbxError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(anyhow!(e)).with_context(|| format!("unable to list {folder}")),
        };
        loop {
            if !page.entries.is_empty() {
                return Ok(Some(false));
            }
            if !page.has_more {
                return Ok(Some(true));
            }
            page = self
                .api
                .list_folder_continue(&page.cursor)
                .await
                .with_context(|| format!("unable to read the next page of {folder}"))?;
        }
    }
}

#[async_trait]
impl<A: DropboxApi> Publisher for DbxFiles<A> {
    async fn delete_pdfs(&self, pdf_filenames: &[String]) -> Result<()> {
        // Deletion is serial: the folder clean-up depends on the previous deletes.
        for filename in pdf_filenames {
            self.delete_pdf(filename).await?;
        }
        Ok(())
    }

    async fn upload_pdfs(&self, pdf_entries: &[&ZipFileEntry]) -> Result<()> {
        if pdf_entries.is_empty() {
            tracing::info!("No PDF files to upload to Dbx");
            return Ok(());
        }
        if let Some(big) = pdf_entries.iter().find(|e| e.data.len() > MAX_UPLOAD_BYTES) {
            bail!(
                "{} is {} bytes; Dropbox accepts at most {MAX_UPLOAD_BYTES} bytes per upload",
                big.filename,
                big.data.len()
            );
        }
        let mut finish_entries = Vec::with_capacity(pdf_entries.len());
        for entry in pdf_entries {
            tracing::info!("Uploading PDF file to Dbx: {}", entry.filename);
            let session_id = self
                .api
                .upload_session_start(&entry.data)
                .await
                .with_context(|| format!("unable to stage {} in Dropbox", entry.filename))?;
            finish_entries.push(FinishEntry {
                session_id,
                offset: entry.data.len() as u64,
                path: format!("/{}", entry.filename),
            });
        }
        // Each batch call returns only once Dropbox has committed (or rejected) every entry.
        for batch in finish_entries.chunks(MAX_FINISH_BATCH) {
            let results = self
                .api
                .upload_session_finish_batch(batch)
                .await
                .context("Dropbox did not complete the upload batch")?;
            if results.len() != batch.len() {
                bail!(
                    "Dropbox returned {} results for a batch of {} files",
                    results.len(),
                    batch.len()
                );
            }
            let failures: Vec<String> = batch
                .iter()
                .zip(results)
                .filter_map(|(entry, result)| match result {
                    FinishResult::Committed => None,
                    FinishResult::Failed(reason) => Some(format!("{}: {reason}", entry.path)),
                })
                .collect();
            if !failures.is_empty() {
                bail!(
                    "Dropbox rejected {} uploaded file(s): {}",
                    failures.len(),
                    failures.join("; ")
                );
            }
        }
        tracing::info!("Finished uploading {} PDF files to Dbx", pdf_entries.len());
        Ok(())
    }

    async fn upload_manifest(&self, manifest: &Manifest) -> Result<()> {
        tracing::info!(
            "Uploading manifest to Dbx with {} files",
            manifest.file_states.len()
        );
        self.api
            .upload_overwrite(&format!("/{MANIFEST_FILENAME}"), &manifest.to_json_bytes())
            .await
            .context("unable to upload the manifest to Dropbox")
    }
}

/// The Dropbox copy of the manifest. A missing file means nothing has been published yet,
/// so everything is uploaded.
pub async fn fetch_current_manifest<A: DropboxApi + ?Sized>(api: &A) -> Result<Manifest> {
    match api.download(&format!("/{MANIFEST_FILENAME}")).await {
        Ok(bytes) => Manifest::parse(&bytes).context("the manifest in Dropbox is not valid"),
        Err(DbxError::NotFound(_)) => {
            tracing::info!("No manifest in Dropbox; every PDF will be uploaded");
            Ok(Manifest::default())
        }
        Err(e) => Err(anyhow!(e)).context("unable to download the manifest from Dropbox"),
    }
}

/// Parent folder of an absolute path; `/` for a top-level entry (as `java.io.File.getParent`).
fn parent_of(path: &str) -> String {
    match path.rsplit_once('/') {
        Some(("", _)) | None => ROOT_FOLDER.to_string(),
        Some((parent, _)) => parent.to_string(),
    }
}

#[cfg(test)]
mod parent_tests {
    use super::parent_of;

    #[test]
    fn parents() {
        assert_eq!(parent_of("/clutch-doc.pdf"), "/");
        assert_eq!(parent_of("/folder/clutch-doc.pdf"), "/folder");
        assert_eq!(parent_of("/a/b/c.pdf"), "/a/b");
        assert_eq!(parent_of("/folder"), "/");
    }
}
