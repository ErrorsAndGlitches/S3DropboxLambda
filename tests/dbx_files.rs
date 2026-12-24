//! Ported from DbxFilesSpec, plus tests for the defects the port fixes.

mod common;

use common::{page, MockApi};
use s3dropbox_lambda::dbx_files::{fetch_current_manifest, DbxFiles, Publisher};
use s3dropbox_lambda::dropbox::{DbxError, FinishEntry, FinishResult};
use s3dropbox_lambda::manifest::{FileState, Manifest};
use s3dropbox_lambda::zip_artifact::ZipFileEntry;

const PDF: &str = "clutch-doc.pdf";

fn pdf_entry() -> ZipFileEntry {
    ZipFileEntry::new(PDF, vec![1u8])
}

// ---- upload -------------------------------------------------------------------------

#[tokio::test]
async fn upload_commits_all_pdfs_in_one_batch_at_their_paths() {
    let api = MockApi::new();
    let files = DbxFiles::new(api);
    let entry = pdf_entry();
    files.upload_pdfs(&[&entry, &entry]).await.unwrap();

    let batches = files.api().finish_batches();
    assert_eq!(batches.len(), 1);
    let expected = |n: usize| FinishEntry {
        session_id: format!("session-{n}"),
        offset: 1,
        path: "/clutch-doc.pdf".to_string(),
    };
    assert_eq!(batches[0], vec![expected(1), expected(2)]);
}

#[tokio::test]
async fn upload_with_nothing_to_upload_calls_nothing() {
    let files = DbxFiles::new(MockApi::new());
    files.upload_pdfs(&[]).await.unwrap();
    assert!(files.api().calls().is_empty());
}

#[tokio::test]
async fn a_rejected_file_in_the_batch_fails_the_upload() {
    // The Scala code ignored the batch result, so a rejected file went unnoticed.
    let api = MockApi::new();
    api.on_finish_batch(Ok(vec![
        FinishResult::Committed,
        FinishResult::Failed("too_many_write_operations".to_string()),
    ]));
    let files = DbxFiles::new(api);
    let a = ZipFileEntry::new("a.pdf", vec![1u8]);
    let b = ZipFileEntry::new("dir/b.pdf", vec![2u8]);
    let err = files.upload_pdfs(&[&a, &b]).await.unwrap_err().to_string();
    assert!(
        err.contains("/dir/b.pdf") && err.contains("too_many_write_operations"),
        "{err}"
    );
    assert!(!err.contains("/a.pdf"), "{err}");
}

#[tokio::test]
async fn a_failed_batch_call_fails_the_upload() {
    let api = MockApi::new();
    api.on_finish_batch(Err(DbxError::Other("HTTP 500".to_string())));
    let files = DbxFiles::new(api);
    let entry = pdf_entry();
    assert!(files.upload_pdfs(&[&entry]).await.is_err());
}

#[tokio::test]
async fn a_short_result_list_fails_the_upload() {
    let api = MockApi::new();
    api.on_finish_batch(Ok(vec![FinishResult::Committed]));
    let files = DbxFiles::new(api);
    let entry = pdf_entry();
    assert!(files.upload_pdfs(&[&entry, &entry]).await.is_err());
}

#[tokio::test]
async fn large_uploads_are_split_into_batches_of_at_most_1000() {
    let files = DbxFiles::new(MockApi::new());
    let entries: Vec<ZipFileEntry> = (0..2500)
        .map(|i| ZipFileEntry::new(format!("f{i}.pdf"), vec![0u8]))
        .collect();
    let refs: Vec<&ZipFileEntry> = entries.iter().collect();
    files.upload_pdfs(&refs).await.unwrap();
    let sizes: Vec<usize> = files.api().finish_batches().iter().map(Vec::len).collect();
    assert_eq!(sizes, vec![1000, 1000, 500]);
}

#[tokio::test]
async fn later_batches_are_not_sent_after_one_fails() {
    let api = MockApi::new();
    api.on_finish_batch(Ok(vec![FinishResult::Failed("x".to_string()); 1000]));
    let files = DbxFiles::new(api);
    let entries: Vec<ZipFileEntry> = (0..1500)
        .map(|i| ZipFileEntry::new(format!("f{i}.pdf"), vec![0u8]))
        .collect();
    let refs: Vec<&ZipFileEntry> = entries.iter().collect();
    assert!(files.upload_pdfs(&refs).await.is_err());
    assert_eq!(files.api().finish_batches().len(), 1);
}

// ---- delete -------------------------------------------------------------------------

#[tokio::test]
async fn delete_removes_the_file() {
    let files = DbxFiles::new(MockApi::new());
    files.delete_pdfs(&[PDF.to_string()]).await.unwrap();
    assert_eq!(files.api().calls(), vec!["delete /clutch-doc.pdf"]);
}

#[tokio::test]
async fn delete_in_a_folder_removes_the_empty_folder() {
    let api = MockApi::new();
    api.on_list_folder("/folder", Ok(page(&[], "cursor", false)));
    let files = DbxFiles::new(api);
    files.delete_pdfs(&[format!("folder/{PDF}")]).await.unwrap();
    assert_eq!(
        files.api().calls(),
        vec![
            "delete /folder/clutch-doc.pdf",
            "list_folder /folder",
            "delete /folder"
        ]
    );
}

#[tokio::test]
async fn delete_keeps_a_folder_that_is_non_empty_on_a_later_page() {
    // The first page is empty but has more; the second page holds a file. The Scala code
    // re-listed the same first page forever instead of following the cursor.
    let api = MockApi::new();
    api.on_list_folder("/folder", Ok(page(&[], "cursor", true)));
    api.on_list_continue(
        "cursor",
        Ok(page(&["/folder/other-clutch-doc.pdf"], "cursor-2", false)),
    );
    let files = DbxFiles::new(api);
    files.delete_pdfs(&[format!("folder/{PDF}")]).await.unwrap();
    assert_eq!(
        files.api().calls(),
        vec![
            "delete /folder/clutch-doc.pdf",
            "list_folder /folder",
            "list_folder_continue cursor"
        ]
    );
}

#[tokio::test]
async fn delete_follows_every_cursor_until_the_last_page_before_deleting_a_folder() {
    let api = MockApi::new();
    api.on_list_folder("/folder", Ok(page(&[], "c1", true)));
    api.on_list_continue("c1", Ok(page(&[], "c2", true)));
    api.on_list_continue("c2", Ok(page(&[], "c3", false)));
    let files = DbxFiles::new(api);
    files.delete_pdfs(&[format!("folder/{PDF}")]).await.unwrap();
    assert_eq!(
        files.api().calls(),
        vec![
            "delete /folder/clutch-doc.pdf",
            "list_folder /folder",
            "list_folder_continue c1",
            "list_folder_continue c2",
            "delete /folder"
        ]
    );
}

#[tokio::test]
async fn delete_removes_empty_parents_up_to_but_not_including_the_root() {
    let files = DbxFiles::new(MockApi::new()); // unscripted folders list as empty
    files.delete_pdfs(&["a/b/c.pdf".to_string()]).await.unwrap();
    assert_eq!(
        files.api().calls(),
        vec![
            "delete /a/b/c.pdf",
            "list_folder /a/b",
            "delete /a/b",
            "list_folder /a",
            "delete /a"
        ]
    );
}

#[tokio::test]
async fn delete_stops_climbing_at_the_first_non_empty_parent() {
    let api = MockApi::new();
    api.on_list_folder("/a/b", Ok(page(&[], "c", false)));
    api.on_list_folder("/a", Ok(page(&["/a/other"], "c", false)));
    let files = DbxFiles::new(api);
    files.delete_pdfs(&["a/b/c.pdf".to_string()]).await.unwrap();
    assert_eq!(
        files.api().calls(),
        vec![
            "delete /a/b/c.pdf",
            "list_folder /a/b",
            "delete /a/b",
            "list_folder /a"
        ]
    );
}

#[tokio::test]
async fn delete_of_an_already_absent_file_is_not_an_error() {
    // A retried run must not fail on files its failed predecessor already removed.
    let api = MockApi::new();
    api.delete_reports_not_found("/folder/clutch-doc.pdf");
    api.on_list_folder("/folder", Ok(page(&[], "c", false)));
    let files = DbxFiles::new(api);
    files.delete_pdfs(&[format!("folder/{PDF}")]).await.unwrap();
    assert!(files.api().calls().contains(&"delete /folder".to_string()));
}

#[tokio::test]
async fn delete_skips_a_folder_that_no_longer_exists() {
    let api = MockApi::new();
    api.on_list_folder("/folder", Err(DbxError::NotFound("/folder".to_string())));
    let files = DbxFiles::new(api);
    files.delete_pdfs(&[format!("folder/{PDF}")]).await.unwrap();
    assert!(!files.api().calls().contains(&"delete /folder".to_string()));
}

#[tokio::test]
async fn delete_fails_on_other_errors() {
    struct Failing;
    #[async_trait::async_trait]
    impl s3dropbox_lambda::dropbox::DropboxApi for Failing {
        async fn upload_session_start(&self, _: &[u8]) -> Result<String, DbxError> {
            unreachable!()
        }
        async fn upload_session_finish_batch(
            &self,
            _: &[FinishEntry],
        ) -> Result<Vec<FinishResult>, DbxError> {
            unreachable!()
        }
        async fn delete(&self, _: &str) -> Result<(), DbxError> {
            Err(DbxError::Other("HTTP 403".into()))
        }
        async fn list_folder(
            &self,
            _: &str,
        ) -> Result<s3dropbox_lambda::dropbox::FolderPage, DbxError> {
            unreachable!()
        }
        async fn list_folder_continue(
            &self,
            _: &str,
        ) -> Result<s3dropbox_lambda::dropbox::FolderPage, DbxError> {
            unreachable!()
        }
        async fn download(&self, _: &str) -> Result<Vec<u8>, DbxError> {
            unreachable!()
        }
        async fn upload_overwrite(&self, _: &str, _: &[u8]) -> Result<(), DbxError> {
            unreachable!()
        }
    }
    let files = DbxFiles::new(Failing);
    assert!(files.delete_pdfs(&["x.pdf".to_string()]).await.is_err());
}

// ---- manifest -----------------------------------------------------------------------

#[tokio::test]
async fn manifest_upload_overwrites_at_the_root_manifest_path() {
    let files = DbxFiles::new(MockApi::new());
    files
        .upload_manifest(&Manifest::new(vec![FileState::new("filename", "md5sum")]))
        .await
        .unwrap();
    let uploads = files.api().uploads();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].0, "/.manifest");
    assert_eq!(uploads[0].1.len(), 58);
}

#[tokio::test]
async fn current_manifest_is_read_from_dropbox() {
    let api = MockApi::new();
    api.on_download(Ok(
        br#"{"fileStates":[{"filename":"a.pdf","md5sum":"m"}]}"#.to_vec()
    ));
    assert_eq!(
        fetch_current_manifest(&api).await.unwrap(),
        Manifest::new(vec![FileState::new("a.pdf", "m")])
    );
    assert_eq!(api.calls(), vec!["download /.manifest"]);
}

#[tokio::test]
async fn a_missing_manifest_means_upload_everything() {
    let api = MockApi::new(); // download defaults to not found
    assert_eq!(
        fetch_current_manifest(&api).await.unwrap(),
        Manifest::default()
    );
}

#[tokio::test]
async fn a_corrupt_manifest_in_dropbox_is_an_error() {
    let api = MockApi::new();
    api.on_download(Ok(b"{broken".to_vec()));
    assert!(fetch_current_manifest(&api).await.is_err());
}

#[tokio::test]
async fn other_download_errors_are_not_treated_as_missing() {
    let api = MockApi::new();
    api.on_download(Err(DbxError::Other("HTTP 401".to_string())));
    assert!(fetch_current_manifest(&api).await.is_err());
}

#[tokio::test]
async fn a_file_over_the_dropbox_request_limit_is_rejected_before_anything_is_sent() {
    let files = DbxFiles::new(MockApi::new());
    let big = ZipFileEntry::new(
        "big.pdf",
        vec![0u8; s3dropbox_lambda::dbx_files::MAX_UPLOAD_BYTES + 1],
    );
    let small = pdf_entry();
    let err = files.upload_pdfs(&[&small, &big]).await.unwrap_err();
    assert!(err.to_string().contains("big.pdf"), "{err}");
    assert!(files.api().calls().is_empty());
}
