//! An in-memory stand-in for Dropbox, used by the local CLI and by tests. It models files
//! and folders, records every operation, and never touches the network.

use crate::dropbox::{DbxError, DropboxApi, FinishEntry, FinishResult, FolderPage};
use crate::manifest::{Manifest, MANIFEST_FILENAME};
use async_trait::async_trait;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct State {
    files: BTreeMap<String, Vec<u8>>,
    folders: BTreeSet<String>,
    sessions: HashMap<String, Vec<u8>>,
    ops: Vec<String>,
}

impl State {
    fn add_file(&mut self, path: &str, data: Vec<u8>) {
        let mut folder = String::new();
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        for part in &parts[..parts.len().saturating_sub(1)] {
            folder.push('/');
            folder.push_str(part);
            self.folders.insert(folder.clone());
        }
        self.files.insert(path.to_string(), data);
    }
}

fn parent(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some(("", _)) | None => "/",
        Some((p, _)) => p,
    }
}

/// Cheap to clone; clones share one state, so a test can keep a handle to inspect.
#[derive(Clone, Default)]
pub struct DryRunDbx {
    state: Arc<Mutex<State>>,
}

impl DryRunDbx {
    /// Starts with the PDFs named by `current` (empty files) and its manifest present, or an
    /// empty app folder when `current` is `None`.
    pub fn new(current: Option<&Manifest>) -> Self {
        let dry = DryRunDbx::default();
        if let Some(manifest) = current {
            let mut state = dry.state.lock().unwrap();
            for file in &manifest.file_states {
                state.add_file(&format!("/{}", file.filename), Vec::new());
            }
            state.add_file(&format!("/{MANIFEST_FILENAME}"), manifest.to_json_bytes());
        }
        dry
    }

    /// Operations performed so far, in order, as readable lines.
    pub fn ops(&self) -> Vec<String> {
        self.state.lock().unwrap().ops.clone()
    }

    pub fn file(&self, path: &str) -> Option<Vec<u8>> {
        self.state.lock().unwrap().files.get(path).cloned()
    }

    pub fn paths(&self) -> Vec<String> {
        self.state.lock().unwrap().files.keys().cloned().collect()
    }
}

#[async_trait]
impl DropboxApi for DryRunDbx {
    async fn upload_session_start(&self, data: &[u8]) -> Result<String, DbxError> {
        let mut state = self.state.lock().unwrap();
        let id = format!("dry-run-session-{}", state.sessions.len());
        state.sessions.insert(id.clone(), data.to_vec());
        Ok(id)
    }

    async fn upload_session_finish_batch(
        &self,
        entries: &[FinishEntry],
    ) -> Result<Vec<FinishResult>, DbxError> {
        let mut state = self.state.lock().unwrap();
        let mut results = Vec::new();
        for entry in entries {
            match state.sessions.remove(&entry.session_id) {
                Some(data) if data.len() as u64 == entry.offset => {
                    state
                        .ops
                        .push(format!("upload {} ({} bytes)", entry.path, data.len()));
                    state.add_file(&entry.path, data);
                    results.push(FinishResult::Committed);
                }
                _ => results.push(FinishResult::Failed(
                    "unknown session or wrong offset".to_string(),
                )),
            }
        }
        Ok(results)
    }

    async fn delete(&self, path: &str) -> Result<(), DbxError> {
        let mut state = self.state.lock().unwrap();
        state.ops.push(format!("delete {path}"));
        if state.files.remove(path).is_some() {
            return Ok(());
        }
        if state.folders.remove(path) {
            let prefix = format!("{path}/");
            state.files.retain(|p, _| !p.starts_with(&prefix));
            state.folders.retain(|p| !p.starts_with(&prefix));
            return Ok(());
        }
        Err(DbxError::NotFound(path.to_string()))
    }

    async fn list_folder(&self, path: &str) -> Result<FolderPage, DbxError> {
        let state = self.state.lock().unwrap();
        if !state.folders.contains(path) {
            return Err(DbxError::NotFound(path.to_string()));
        }
        let entries = state
            .files
            .keys()
            .chain(state.folders.iter())
            .filter(|p| parent(p) == path)
            .cloned()
            .collect();
        Ok(FolderPage {
            entries,
            cursor: String::new(),
            has_more: false,
        })
    }

    async fn list_folder_continue(&self, _cursor: &str) -> Result<FolderPage, DbxError> {
        Err(DbxError::Other(
            "the dry-run listing has a single page".to_string(),
        ))
    }

    async fn download(&self, path: &str) -> Result<Vec<u8>, DbxError> {
        self.state
            .lock()
            .unwrap()
            .files
            .get(path)
            .cloned()
            .ok_or_else(|| DbxError::NotFound(path.to_string()))
    }

    async fn upload_overwrite(&self, path: &str, data: &[u8]) -> Result<(), DbxError> {
        let mut state = self.state.lock().unwrap();
        state
            .ops
            .push(format!("upload {path} ({} bytes)", data.len()));
        state.add_file(path, data.to_vec());
        Ok(())
    }
}
