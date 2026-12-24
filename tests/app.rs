//! One invocation end to end, with mocked SSM, token exchange, S3 and Dropbox.

use anyhow::{bail, Result};
use async_trait::async_trait;
use s3dropbox_lambda::app::{credential_param_from_env, handle_event, CREDENTIAL_PARAM_ENV};
use s3dropbox_lambda::credential::{
    AccessToken, DropboxCredential, ParameterStore, TokenRefresher,
};
use s3dropbox_lambda::dossier_main::ZipSource;
use s3dropbox_lambda::dry_run::DryRunDbx;
use s3dropbox_lambda::event::S3Event;
use s3dropbox_lambda::secret::Secret;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

const TEST_ZIP: &[u8] = include_bytes!("resources/test-files.zip");
const PARAM: &str = "/dossier/dropbox/credential";
const CREDENTIAL: &str =
    r#"{"app_key":"k","app_secret":"s","refresh_token":"r","access_token":"stale","expires_at":1}"#;

fn event(records: &[(&str, &str)]) -> S3Event {
    let records: Vec<String> = records
        .iter()
        .map(|(b, k)| format!(r#"{{"s3":{{"bucket":{{"name":"{b}"}},"object":{{"key":"{k}"}}}}}}"#))
        .collect();
    serde_json::from_str(&format!(r#"{{"Records":[{}]}}"#, records.join(","))).unwrap()
}

struct MockParams {
    value: Result<String, String>,
    reads: Mutex<Vec<String>>,
}

impl MockParams {
    fn ok(value: &str) -> Self {
        MockParams {
            value: Ok(value.to_string()),
            reads: Mutex::new(vec![]),
        }
    }
}

#[async_trait]
impl ParameterStore for MockParams {
    async fn get_decrypted(&self, name: &str) -> Result<Secret> {
        self.reads.lock().unwrap().push(name.to_string());
        match &self.value {
            Ok(v) => Ok(Secret::new(v.clone())),
            Err(e) => bail!("{e}"),
        }
    }
}

#[derive(Default)]
struct MockRefresher {
    calls: AtomicUsize,
    refresh_tokens: Mutex<Vec<String>>,
    fail: bool,
}

#[async_trait]
impl TokenRefresher for MockRefresher {
    async fn refresh(&self, credential: &DropboxCredential) -> Result<AccessToken> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        self.refresh_tokens
            .lock()
            .unwrap()
            .push(credential.refresh_token.expose().to_string());
        if self.fail {
            bail!("Dropbox refused the token refresh: HTTP 400 (invalid_grant)");
        }
        Ok(AccessToken::new(format!("access-{n}")))
    }
}

struct Zip(Mutex<Vec<(String, String)>>);

#[async_trait]
impl ZipSource for Zip {
    async fn fetch_zip(&self, bucket: &str, key: &str) -> Result<Vec<u8>> {
        self.0
            .lock()
            .unwrap()
            .push((bucket.to_string(), key.to_string()));
        Ok(TEST_ZIP.to_vec())
    }
}

#[tokio::test]
async fn publishes_the_zip_named_by_the_last_record() {
    let params = MockParams::ok(CREDENTIAL);
    let refresher = MockRefresher::default();
    let zip = Zip(Mutex::new(vec![]));
    let dbx = DryRunDbx::new(None);
    let ev = event(&[
        ("ignored", "old.zip"),
        ("out-bucket", "DossierLatexPdfs/dossier-latex-pdfs.zip"),
    ]);

    let summary = handle_event(PARAM, &ev, &params, &refresher, &zip, |_token| dbx.clone())
        .await
        .unwrap();

    assert_eq!(summary.uploaded, 4);
    assert_eq!(
        *zip.0.lock().unwrap(),
        vec![(
            "out-bucket".to_string(),
            "DossierLatexPdfs/dossier-latex-pdfs.zip".to_string()
        )]
    );
    assert_eq!(*params.reads.lock().unwrap(), vec![PARAM.to_string()]);
    assert_eq!(
        *refresher.refresh_tokens.lock().unwrap(),
        vec!["r".to_string()]
    );
    assert!(dbx.file("/.manifest").is_some());
}

#[tokio::test]
async fn every_invocation_reads_the_parameter_and_refreshes_the_token() {
    let params = MockParams::ok(CREDENTIAL);
    let refresher = MockRefresher::default();
    let zip = Zip(Mutex::new(vec![]));
    let dbx = DryRunDbx::new(None);
    let ev = event(&[("b", "k.zip")]);
    let tokens = Mutex::new(Vec::new());

    for _ in 0..2 {
        handle_event(PARAM, &ev, &params, &refresher, &zip, |t: AccessToken| {
            tokens.lock().unwrap().push(t.expose().to_string());
            dbx.clone()
        })
        .await
        .unwrap();
    }

    assert_eq!(
        params.reads.lock().unwrap().len(),
        2,
        "no caching of the parameter"
    );
    assert_eq!(
        refresher.calls.load(Ordering::SeqCst),
        2,
        "no caching of the token"
    );
    assert_eq!(*tokens.lock().unwrap(), vec!["access-1", "access-2"]);
}

#[tokio::test]
async fn a_malformed_credential_stops_before_any_token_exchange_or_dropbox_call() {
    let params = MockParams::ok(r#"{"app_key":"k"}"#);
    let refresher = MockRefresher::default();
    let made_api = AtomicBool::new(false);
    let err = handle_event(
        PARAM,
        &event(&[("b", "k.zip")]),
        &params,
        &refresher,
        &Zip(Mutex::new(vec![])),
        |_| {
            made_api.store(true, Ordering::SeqCst);
            DryRunDbx::new(None)
        },
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("app_secret"), "{err}");
    assert_eq!(refresher.calls.load(Ordering::SeqCst), 0);
    assert!(!made_api.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_refused_refresh_fails_the_invocation_without_touching_dropbox() {
    let refresher = MockRefresher {
        fail: true,
        ..Default::default()
    };
    let made_api = AtomicBool::new(false);
    let result = handle_event(
        PARAM,
        &event(&[("b", "k.zip")]),
        &MockParams::ok(CREDENTIAL),
        &refresher,
        &Zip(Mutex::new(vec![])),
        |_| {
            made_api.store(true, Ordering::SeqCst);
            DryRunDbx::new(None)
        },
    )
    .await;
    assert!(result.is_err());
    assert!(!made_api.load(Ordering::SeqCst));
}

#[tokio::test]
async fn an_unreadable_parameter_fails_the_invocation() {
    let params = MockParams {
        value: Err("ParameterNotFound".to_string()),
        reads: Mutex::new(vec![]),
    };
    let refresher = MockRefresher::default();
    let result = handle_event(
        PARAM,
        &event(&[("b", "k.zip")]),
        &params,
        &refresher,
        &Zip(Mutex::new(vec![])),
        |_| DryRunDbx::new(None),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(refresher.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_event_without_records_fails_before_reading_the_credential() {
    let params = MockParams::ok(CREDENTIAL);
    let result = handle_event(
        PARAM,
        &event(&[]),
        &params,
        &MockRefresher::default(),
        &Zip(Mutex::new(vec![])),
        |_| DryRunDbx::new(None),
    )
    .await;
    assert!(result.is_err());
    assert!(params.reads.lock().unwrap().is_empty());
}

#[test]
fn the_parameter_name_comes_from_the_environment() {
    // One test owns this variable; no other test in this binary reads it.
    std::env::remove_var(CREDENTIAL_PARAM_ENV);
    let err = credential_param_from_env().unwrap_err().to_string();
    assert!(err.contains("DBX_CREDENTIAL_SSM_PARAM"), "{err}");
    std::env::set_var(CREDENTIAL_PARAM_ENV, "/dossier/dropbox/credential");
    assert_eq!(
        credential_param_from_env().unwrap(),
        "/dossier/dropbox/credential"
    );
    std::env::set_var(CREDENTIAL_PARAM_ENV, "  ");
    assert!(credential_param_from_env().is_err());
    std::env::remove_var(CREDENTIAL_PARAM_ENV);
}
