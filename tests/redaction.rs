//! No token or secret may reach the logs or an error, on success or on failure. The whole
//! invocation runs against a loopback mock of Dropbox with every log level captured.

use anyhow::Result;
use async_trait::async_trait;
use s3dropbox_lambda::app::handle_event;
use s3dropbox_lambda::credential::ParameterStore;
use s3dropbox_lambda::dossier_main::ZipSource;
use s3dropbox_lambda::dropbox_http::{HttpDropbox, HttpTokenRefresher, RetryPolicy};
use s3dropbox_lambda::event::S3Event;
use s3dropbox_lambda::secret::Secret;
use serde_json::json;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing_subscriber::fmt::MakeWriter;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const APP_KEY: &str = "APPKEY-0f3a9c";
const APP_SECRET: &str = "APPSECRET-7d21be";
const REFRESH: &str = "REFRESHTOKEN-55aa90";
const ACCESS: &str = "ACCESSTOKEN-c0ffee";
const ALL_SECRETS: [&str; 4] = [APP_KEY, APP_SECRET, REFRESH, ACCESS];

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl Capture {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

struct Params;

#[async_trait]
impl ParameterStore for Params {
    async fn get_decrypted(&self, _name: &str) -> Result<Secret> {
        Ok(Secret::new(
            json!({"app_key": APP_KEY, "app_secret": APP_SECRET, "refresh_token": REFRESH, "access_token": "stale-xyz"}).to_string(),
        ))
    }
}

struct Zip;

#[async_trait]
impl ZipSource for Zip {
    async fn fetch_zip(&self, _: &str, _: &str) -> Result<Vec<u8>> {
        Ok(include_bytes!("resources/test-files.zip").to_vec())
    }
}

fn event() -> S3Event {
    serde_json::from_str(r#"{"Records":[{"s3":{"bucket":{"name":"b"},"object":{"key":"k.zip"}}}]}"#)
        .unwrap()
}

fn retry() -> RetryPolicy {
    RetryPolicy {
        max_attempts: 2,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(2),
    }
}

async fn run(server: &MockServer) -> (Result<()>, String) {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let http = reqwest::Client::new();
    let refresher = HttpTokenRefresher::with_endpoint(
        http.clone(),
        &format!("{}/oauth2/token", server.uri()),
        retry(),
    );
    let uri = server.uri();
    let result = handle_event(
        "/dossier/dropbox/credential",
        &event(),
        &Params,
        &refresher,
        &Zip,
        |token| HttpDropbox::with_endpoints(http, token, &uri, &uri, retry()),
    )
    .await
    .map(|_| ());
    drop(_guard);
    let mut text = capture.text();
    if let Err(e) = &result {
        text.push_str(&format!("\n{e:#}\n{e:?}"));
    }
    (result, text)
}

fn assert_no_secrets(text: &str) {
    for secret in ALL_SECRETS {
        assert!(!text.contains(secret), "{secret} leaked into: {text}");
    }
}

#[tokio::test]
async fn a_successful_run_logs_no_secret() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth2/token"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"access_token": ACCESS, "expires_in": 14400})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/2/files/download"))
        .respond_with(
            ResponseTemplate::new(409).set_body_json(json!({"error_summary": "path/not_found/."})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/2/files/upload_session/start"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"session_id": "S"})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/2/files/upload_session/finish_batch_v2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"entries": [{".tag":"success"},{".tag":"success"},{".tag":"success"},{".tag":"success"}]}),
        ))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/2/files/upload"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": ".manifest"})))
        .mount(&server)
        .await;

    let (result, logs) = run(&server).await;
    result.unwrap();
    assert!(
        logs.contains("Refreshing Dropbox access token"),
        "log capture is working: {logs}"
    );
    assert_no_secrets(&logs);
}

#[tokio::test]
async fn a_failed_token_refresh_leaks_no_secret_even_if_the_server_echoes_them() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth2/token"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": "invalid_grant",
            "error_description": format!("{APP_KEY} {APP_SECRET} {REFRESH} {ACCESS}")
        })))
        .mount(&server)
        .await;
    let (result, logs) = run(&server).await;
    assert!(result.is_err());
    assert_no_secrets(&logs);
}

#[tokio::test]
async fn a_failing_dropbox_call_leaks_no_token_even_if_the_server_echoes_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth2/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"access_token": ACCESS})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/2/files/download"))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_json(json!({"error_summary": format!("bad {ACCESS}")})),
        )
        .mount(&server)
        .await;
    let (result, logs) = run(&server).await;
    assert!(result.is_err());
    assert!(logs.contains("[REDACTED]"), "{logs}");
    assert_no_secrets(&logs);
}
