//! The Dropbox operations the Lambda needs, behind a trait so tests (and the CLI dry run)
//! can replace the network client.

use async_trait::async_trait;

#[derive(Debug, thiserror::Error)]
pub enum DbxError {
    /// The path (file or folder) does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    #[error("{0}")]
    Other(String),
}

/// One file to commit once its content has been staged with `upload_session_start`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishEntry {
    pub session_id: String,
    /// Number of bytes uploaded to the session.
    pub offset: u64,
    /// Destination path, starting with `/`.
    pub path: String,
}

/// The outcome of committing one entry of a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishResult {
    Committed,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPage {
    /// Paths of the entries on this page.
    pub entries: Vec<String>,
    pub cursor: String,
    pub has_more: bool,
}

#[async_trait]
pub trait DropboxApi: Send + Sync {
    /// Stages `data` in a new, closed upload session and returns the session id.
    async fn upload_session_start(&self, data: &[u8]) -> Result<String, DbxError>;

    /// Commits every entry with overwrite semantics. Returns only when Dropbox has finished
    /// the commits, with one result per entry in the same order.
    async fn upload_session_finish_batch(
        &self,
        entries: &[FinishEntry],
    ) -> Result<Vec<FinishResult>, DbxError>;

    async fn delete(&self, path: &str) -> Result<(), DbxError>;

    async fn list_folder(&self, path: &str) -> Result<FolderPage, DbxError>;

    /// Next page of a listing that reported `has_more`.
    async fn list_folder_continue(&self, cursor: &str) -> Result<FolderPage, DbxError>;

    async fn download(&self, path: &str) -> Result<Vec<u8>, DbxError>;

    /// Creates or replaces the file at `path`.
    async fn upload_overwrite(&self, path: &str, data: &[u8]) -> Result<(), DbxError>;
}
