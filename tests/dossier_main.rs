//! Ported from DossierMainSpec, plus end-to-end checks with the dry-run Dropbox.

mod common;

use anyhow::{bail, Result};
use async_trait::async_trait;
use common::MockApi;
use s3dropbox_lambda::dbx_files::{DbxFiles, Publisher};
use s3dropbox_lambda::dossier_main::{update, ZipSource};
use s3dropbox_lambda::dropbox::FinishResult;
use s3dropbox_lambda::dry_run::DryRunDbx;
use s3dropbox_lambda::manifest::{FileState, Manifest};
use s3dropbox_lambda::zip_artifact::ZipFileEntry;
use std::sync::Mutex;

const TEST_ZIP: &[u8] = include_bytes!("resources/test-files.zip");

struct TestZip {
    seen: Mutex<Vec<(String, String)>>,
}

impl TestZip {
    fn new() -> Self {
        TestZip {
            seen: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl ZipSource for TestZip {
    async fn fetch_zip(&self, bucket: &str, key: &str) -> Result<Vec<u8>> {
        self.seen
            .lock()
            .unwrap()
            .push((bucket.to_string(), key.to_string()));
        Ok(TEST_ZIP.to_vec())
    }
}

#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<String>>,
    uploaded: Mutex<Vec<String>>,
    deleted: Mutex<Vec<String>>,
    manifest: Mutex<Option<Manifest>>,
    fail_uploads: bool,
}

#[async_trait]
impl Publisher for Recorder {
    async fn delete_pdfs(&self, names: &[String]) -> Result<()> {
        self.events.lock().unwrap().push("delete".into());
        self.deleted.lock().unwrap().extend(names.iter().cloned());
        Ok(())
    }
    async fn upload_pdfs(&self, entries: &[&ZipFileEntry]) -> Result<()> {
        self.events.lock().unwrap().push("upload".into());
        if self.fail_uploads {
            bail!("upload failed");
        }
        self.uploaded
            .lock()
            .unwrap()
            .extend(entries.iter().map(|e| e.filename.clone()));
        Ok(())
    }
    async fn upload_manifest(&self, manifest: &Manifest) -> Result<()> {
        self.events.lock().unwrap().push("manifest".into());
        *self.manifest.lock().unwrap() = Some(manifest.clone());
        Ok(())
    }
}

fn current_manifest() -> Manifest {
    Manifest::new(vec![
        FileState::new("file-0.pdf", "file-0-md5sum"),
        FileState::new("file-1.pdf", "file-1-old-md5sum"),
        FileState::new("folder-2/file-2.pdf", "file-2-old-md5sum"),
        FileState::new("folder-4/sub-folder-4/file-4.pdf", "file-4-md5sum"),
    ])
}

fn expected_final_manifest() -> Manifest {
    Manifest::new(vec![
        FileState::new("file-0.pdf", "file-0-md5sum"),
        FileState::new("file-1.pdf", "file-1-md5sum"),
        FileState::new("folder-2/file-2.pdf", "file-2-md5sum"),
        FileState::new("folder-3/sub-folder-3/file-3.pdf", "file-3-md5sum"),
    ])
}

#[tokio::test]
async fn updates_dropbox_to_match_the_zip() {
    let source = TestZip::new();
    let publisher = Recorder::default();
    let summary = update(
        &source,
        &publisher,
        &current_manifest(),
        "DossierBucket",
        "DossierKey",
    )
    .await
    .unwrap();

    assert_eq!(
        *publisher.uploaded.lock().unwrap(),
        vec![
            "file-1.pdf",
            "folder-2/file-2.pdf",
            "folder-3/sub-folder-3/file-3.pdf"
        ]
    );
    assert_eq!(
        *publisher.deleted.lock().unwrap(),
        vec!["folder-4/sub-folder-4/file-4.pdf"]
    );
    assert_eq!(
        publisher.manifest.lock().unwrap().clone(),
        Some(expected_final_manifest())
    );
    assert_eq!(
        *publisher.events.lock().unwrap(),
        vec!["delete", "upload", "manifest"]
    );
    assert_eq!(
        (summary.deleted, summary.uploaded, summary.manifest_files),
        (1, 3, 4)
    );
    assert_eq!(
        *source.seen.lock().unwrap(),
        vec![("DossierBucket".to_string(), "DossierKey".to_string())]
    );
}

#[tokio::test]
async fn the_manifest_is_not_replaced_when_an_upload_fails() {
    let publisher = Recorder {
        fail_uploads: true,
        ..Default::default()
    };
    let result = update(&TestZip::new(), &publisher, &current_manifest(), "b", "k").await;
    assert!(result.is_err());
    assert_eq!(*publisher.events.lock().unwrap(), vec!["delete", "upload"]);
    assert!(publisher.manifest.lock().unwrap().is_none());
}

#[tokio::test]
async fn the_manifest_is_not_replaced_when_dropbox_rejects_a_file_in_the_batch() {
    // Scala logged "Finished uploading" and replaced the manifest without checking the
    // batch result, so a rejected file was lost until its sources next changed.
    let api = MockApi::new();
    api.on_finish_batch(Ok(vec![
        FinishResult::Committed,
        FinishResult::Failed("insufficient_space".to_string()),
        FinishResult::Committed,
    ]));
    let files = DbxFiles::new(api);
    let result = update(&TestZip::new(), &files, &current_manifest(), "b", "k").await;
    let err = result.unwrap_err();
    assert!(format!("{err:#}").contains("insufficient_space"), "{err:#}");
    assert!(
        files.api().uploads().is_empty(),
        "manifest must not be uploaded"
    );
}

#[tokio::test]
async fn a_missing_zip_is_an_error_and_nothing_is_published() {
    struct NoZip;
    #[async_trait]
    impl ZipSource for NoZip {
        async fn fetch_zip(&self, _: &str, _: &str) -> Result<Vec<u8>> {
            bail!("NoSuchKey")
        }
    }
    let publisher = Recorder::default();
    assert!(update(&NoZip, &publisher, &Manifest::default(), "b", "k")
        .await
        .is_err());
    assert!(publisher.events.lock().unwrap().is_empty());
}

#[tokio::test]
async fn end_to_end_with_the_dry_run_dropbox() {
    let current = current_manifest();
    let dbx = DryRunDbx::new(Some(&current));
    let files = DbxFiles::new(dbx.clone());
    update(&TestZip::new(), &files, &current, "b", "k")
        .await
        .unwrap();

    assert_eq!(
        dbx.paths(),
        vec![
            "/.manifest",
            "/file-0.pdf",
            "/file-1.pdf",
            "/folder-2/file-2.pdf",
            "/folder-3/sub-folder-3/file-3.pdf"
        ]
    );
    // folder-4 held only the deleted file, so the empty folders are gone too
    assert!(dbx
        .ops()
        .contains(&"delete /folder-4/sub-folder-4".to_string()));
    assert!(dbx.ops().contains(&"delete /folder-4".to_string()));
    let stored = Manifest::parse(&dbx.file("/.manifest").unwrap()).unwrap();
    assert_eq!(stored, expected_final_manifest());
}

#[tokio::test]
async fn a_second_run_with_the_new_manifest_changes_nothing_but_the_manifest() {
    let dbx = DryRunDbx::new(Some(&expected_final_manifest()));
    let files = DbxFiles::new(dbx.clone());
    let summary = update(
        &TestZip::new(),
        &files,
        &expected_final_manifest(),
        "b",
        "k",
    )
    .await
    .unwrap();
    assert_eq!((summary.deleted, summary.uploaded), (0, 0));
    assert_eq!(
        dbx.ops(),
        vec!["upload /.manifest (364 bytes)".replace(
            "364",
            &expected_final_manifest().to_json_bytes().len().to_string()
        )]
    );
}

#[tokio::test]
async fn first_run_without_a_dropbox_manifest_uploads_everything() {
    let dbx = DryRunDbx::new(None);
    let files = DbxFiles::new(dbx.clone());
    let summary = update(&TestZip::new(), &files, &Manifest::default(), "b", "k")
        .await
        .unwrap();
    assert_eq!((summary.deleted, summary.uploaded), (0, 4));
}

#[tokio::test]
async fn a_rejected_zip_changes_nothing_in_dropbox() {
    // The manifest names a PDF the zip does not contain, so the run must stop before deletes.
    struct BadZip;
    #[async_trait]
    impl ZipSource for BadZip {
        async fn fetch_zip(&self, _: &str, _: &str) -> Result<Vec<u8>> {
            use std::io::Write;
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            let o = zip::write::SimpleFileOptions::default();
            w.start_file(".manifest", o).unwrap();
            w.write_all(br#"{"fileStates":[{"filename":"missing.pdf","md5sum":"m"}]}"#)
                .unwrap();
            Ok(w.finish().unwrap().into_inner())
        }
    }
    let publisher = Recorder::default();
    assert!(update(&BadZip, &publisher, &current_manifest(), "b", "k")
        .await
        .is_err());
    assert!(publisher.events.lock().unwrap().is_empty());
}
