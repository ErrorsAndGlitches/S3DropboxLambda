//! Test doubles shared by the integration tests. Nothing here touches a network.
#![allow(dead_code)]

use async_trait::async_trait;
use s3dropbox_lambda::dropbox::{DbxError, DropboxApi, FinishEntry, FinishResult, FolderPage};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

pub fn page(entries: &[&str], cursor: &str, has_more: bool) -> FolderPage {
    FolderPage {
        entries: entries.iter().map(|s| s.to_string()).collect(),
        cursor: cursor.to_string(),
        has_more,
    }
}

#[derive(Default)]
struct Script {
    /// Calls in order, e.g. `delete /a.pdf`, `list_folder /a`, `finish_batch 2`.
    calls: Vec<String>,
    finish_batches: Vec<Vec<FinishEntry>>,
    uploads: Vec<(String, Vec<u8>)>,
    list_results: HashMap<String, VecDeque<Result<FolderPage, DbxError>>>,
    continue_results: HashMap<String, VecDeque<Result<FolderPage, DbxError>>>,
    finish_results: VecDeque<Result<Vec<FinishResult>, DbxError>>,
    delete_not_found: Vec<String>,
    download: Option<Result<Vec<u8>, DbxError>>,
    sessions: usize,
}

/// A scriptable [`DropboxApi`] that records what it was asked to do.
#[derive(Default)]
pub struct MockApi {
    script: Mutex<Script>,
}

impl MockApi {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_list_folder(&self, path: &str, result: Result<FolderPage, DbxError>) -> &Self {
        self.script
            .lock()
            .unwrap()
            .list_results
            .entry(path.to_string())
            .or_default()
            .push_back(result);
        self
    }

    pub fn on_list_continue(&self, cursor: &str, result: Result<FolderPage, DbxError>) -> &Self {
        self.script
            .lock()
            .unwrap()
            .continue_results
            .entry(cursor.to_string())
            .or_default()
            .push_back(result);
        self
    }

    pub fn on_finish_batch(&self, result: Result<Vec<FinishResult>, DbxError>) -> &Self {
        self.script.lock().unwrap().finish_results.push_back(result);
        self
    }

    pub fn delete_reports_not_found(&self, path: &str) -> &Self {
        self.script
            .lock()
            .unwrap()
            .delete_not_found
            .push(path.to_string());
        self
    }

    pub fn on_download(&self, result: Result<Vec<u8>, DbxError>) -> &Self {
        self.script.lock().unwrap().download = Some(result);
        self
    }

    pub fn calls(&self) -> Vec<String> {
        self.script.lock().unwrap().calls.clone()
    }

    pub fn finish_batches(&self) -> Vec<Vec<FinishEntry>> {
        self.script.lock().unwrap().finish_batches.clone()
    }

    pub fn uploads(&self) -> Vec<(String, Vec<u8>)> {
        self.script.lock().unwrap().uploads.clone()
    }
}

#[async_trait]
impl DropboxApi for MockApi {
    async fn upload_session_start(&self, data: &[u8]) -> Result<String, DbxError> {
        let mut s = self.script.lock().unwrap();
        s.calls.push(format!("start {} bytes", data.len()));
        s.sessions += 1;
        Ok(format!("session-{}", s.sessions))
    }

    async fn upload_session_finish_batch(
        &self,
        entries: &[FinishEntry],
    ) -> Result<Vec<FinishResult>, DbxError> {
        let mut s = self.script.lock().unwrap();
        s.calls.push(format!("finish_batch {}", entries.len()));
        s.finish_batches.push(entries.to_vec());
        match s.finish_results.pop_front() {
            Some(result) => result,
            None => Ok(vec![FinishResult::Committed; entries.len()]),
        }
    }

    async fn delete(&self, path: &str) -> Result<(), DbxError> {
        let mut s = self.script.lock().unwrap();
        s.calls.push(format!("delete {path}"));
        if s.delete_not_found.iter().any(|p| p == path) {
            Err(DbxError::NotFound(path.to_string()))
        } else {
            Ok(())
        }
    }

    async fn list_folder(&self, path: &str) -> Result<FolderPage, DbxError> {
        let mut s = self.script.lock().unwrap();
        s.calls.push(format!("list_folder {path}"));
        s.list_results
            .get_mut(path)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| Ok(page(&[], "unscripted", false)))
    }

    async fn list_folder_continue(&self, cursor: &str) -> Result<FolderPage, DbxError> {
        let mut s = self.script.lock().unwrap();
        s.calls.push(format!("list_folder_continue {cursor}"));
        s.continue_results
            .get_mut(cursor)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| {
                Err(DbxError::Other(format!(
                    "no scripted page for cursor {cursor}"
                )))
            })
    }

    async fn download(&self, path: &str) -> Result<Vec<u8>, DbxError> {
        let mut s = self.script.lock().unwrap();
        s.calls.push(format!("download {path}"));
        s.download
            .take()
            .unwrap_or_else(|| Err(DbxError::NotFound(path.to_string())))
    }

    async fn upload_overwrite(&self, path: &str, data: &[u8]) -> Result<(), DbxError> {
        let mut s = self.script.lock().unwrap();
        s.calls.push(format!("upload {path}"));
        s.uploads.push((path.to_string(), data.to_vec()));
        Ok(())
    }
}
