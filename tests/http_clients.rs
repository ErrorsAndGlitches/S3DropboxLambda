//! The Dropbox HTTP client and the token exchange, against a local mock server on the
//! loopback interface. No request leaves the machine.

use s3dropbox_lambda::credential::{AccessToken, DropboxCredential, TokenRefresher};
use s3dropbox_lambda::dropbox::{DbxError, DropboxApi, FinishEntry, FinishResult};
use s3dropbox_lambda::dropbox_http::{HttpDropbox, HttpTokenRefresher, RetryPolicy};
use s3dropbox_lambda::secret::Secret;
use serde_json::json;
use std::time::Duration;
use wiremock::matchers::{body_bytes, body_json, body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "ACCESS-TOKEN-VALUE";

fn quick_retry() -> RetryPolicy {
    RetryPolicy {
        max_attempts: 3,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(5),
    }
}

fn dbx(server: &MockServer) -> HttpDropbox {
    HttpDropbox::with_endpoints(
        reqwest::Client::new(),
        AccessToken::new(TOKEN),
        &server.uri(),
        &server.uri(),
        quick_retry(),
    )
}

fn credential(key: &str, secret: &str, refresh: &str) -> DropboxCredential {
    DropboxCredential::parse(&Secret::new(
        json!({"app_key": key, "app_secret": secret, "refresh_token": refresh}).to_string(),
    ))
    .unwrap()
}

// ---- token exchange -----------------------------------------------------------------

#[tokio::test]
async fn refresh_posts_the_refresh_token_with_basic_auth_and_returns_the_access_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth2/token"))
        .and(header("authorization", "Basic azpz")) // base64("k:s")
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains("refresh_token=REFRESH-1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"access_token": "new-access", "expires_in": 14400})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let refresher = HttpTokenRefresher::with_endpoint(
        reqwest::Client::new(),
        &format!("{}/oauth2/token", server.uri()),
        quick_retry(),
    );
    let token = refresher
        .refresh(&credential("k", "s", "REFRESH-1"))
        .await
        .unwrap();
    assert_eq!(token.expose(), "new-access");
}

#[tokio::test]
async fn a_refused_refresh_reports_the_oauth_error_code_only() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": "invalid_grant",
            "error_description": "refresh token REFRESH-SECRET is bad for app SECRET-APP-SECRET"
        })))
        .mount(&server)
        .await;
    let refresher =
        HttpTokenRefresher::with_endpoint(reqwest::Client::new(), &server.uri(), quick_retry());
    let err = refresher
        .refresh(&credential(
            "KEY-VALUE",
            "SECRET-APP-SECRET",
            "REFRESH-SECRET",
        ))
        .await
        .unwrap_err();
    let text = format!("{err:#} {err:?}");
    assert!(
        text.contains("HTTP 400") && text.contains("invalid_grant"),
        "{text}"
    );
    for secret in ["KEY-VALUE", "SECRET-APP-SECRET", "REFRESH-SECRET"] {
        assert!(!text.contains(secret), "leaked {secret}: {text}");
    }
}

#[tokio::test]
async fn an_error_body_that_is_not_a_short_code_is_not_repeated() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(400).set_body_string("<html>REFRESH-SECRET and more</html>"),
        )
        .mount(&server)
        .await;
    let refresher =
        HttpTokenRefresher::with_endpoint(reqwest::Client::new(), &server.uri(), quick_retry());
    let err = refresher
        .refresh(&credential("k", "s", "REFRESH-SECRET"))
        .await
        .unwrap_err();
    assert!(!format!("{err:#}").contains("REFRESH-SECRET"));
}

#[tokio::test]
async fn refresh_retries_a_server_error_then_succeeds() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"access_token": "ok"})))
        .mount(&server)
        .await;
    let refresher =
        HttpTokenRefresher::with_endpoint(reqwest::Client::new(), &server.uri(), quick_retry());
    assert_eq!(
        refresher
            .refresh(&credential("k", "s", "r"))
            .await
            .unwrap()
            .expose(),
        "ok"
    );
}

#[tokio::test]
async fn a_response_without_an_access_token_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    let refresher =
        HttpTokenRefresher::with_endpoint(reqwest::Client::new(), &server.uri(), quick_retry());
    assert!(refresher.refresh(&credential("k", "s", "r")).await.is_err());
}

// ---- uploads ------------------------------------------------------------------------

#[tokio::test]
async fn upload_session_start_sends_the_bytes_closed_with_the_bearer_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/2/files/upload_session/start"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .and(header("dropbox-api-arg", r#"{"close":true}"#))
        .and(header("content-type", "application/octet-stream"))
        .and(body_bytes(vec![1u8, 2, 3]))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"session_id": "SID"})))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        dbx(&server).upload_session_start(&[1, 2, 3]).await.unwrap(),
        "SID"
    );
}

#[tokio::test]
async fn finish_batch_commits_with_overwrite_and_reports_each_entry() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/2/files/upload_session/finish_batch_v2"))
        .and(body_json(json!({"entries": [
            {"cursor": {"session_id": "S1", "offset": 3}, "commit": {"path": "/a.pdf", "mode": "overwrite", "autorename": false}},
            {"cursor": {"session_id": "S2", "offset": 5}, "commit": {"path": "/d/b.pdf", "mode": "overwrite", "autorename": false}},
        ]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"entries": [
            {".tag": "success", "name": "a.pdf"},
            {".tag": "failure", "failure": {".tag": "path", "path": {".tag": "insufficient_space"}}},
        ]})))
        .expect(1)
        .mount(&server)
        .await;
    let entries = [
        FinishEntry {
            session_id: "S1".into(),
            offset: 3,
            path: "/a.pdf".into(),
        },
        FinishEntry {
            session_id: "S2".into(),
            offset: 5,
            path: "/d/b.pdf".into(),
        },
    ];
    let results = dbx(&server)
        .upload_session_finish_batch(&entries)
        .await
        .unwrap();
    assert_eq!(results[0], FinishResult::Committed);
    assert!(matches!(&results[1], FinishResult::Failed(r) if r.contains("insufficient_space")));
}

#[tokio::test]
async fn manifest_upload_overwrites_and_escapes_non_ascii_paths_in_the_header() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/2/files/upload"))
        // `header()` splits values on commas, so compare the raw value with a closure.
        .and(|req: &wiremock::Request| {
            req.headers.get("dropbox-api-arg").is_some_and(|v| {
                v.as_bytes() == br#"{"mode":"overwrite","path":"/caf\u00e9/.manifest"}"#
            })
        })
        .and(body_bytes(b"{}".to_vec()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": ".manifest"})))
        .expect(1)
        .mount(&server)
        .await;
    dbx(&server)
        .upload_overwrite("/café/.manifest", b"{}")
        .await
        .unwrap();
}

// ---- folders, delete, download ------------------------------------------------------

#[tokio::test]
async fn list_folder_and_continue_return_pages() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/2/files/list_folder"))
        .and(body_json(json!({"path": "/folder"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"entries": [], "cursor": "C1", "has_more": true})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/2/files/list_folder/continue"))
        .and(body_json(json!({"cursor": "C1"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "entries": [{".tag": "file", "name": "x.pdf", "path_lower": "/folder/x.pdf"}], "cursor": "C2", "has_more": false})))
        .mount(&server)
        .await;
    let d = dbx(&server);
    let first = d.list_folder("/folder").await.unwrap();
    assert!(first.entries.is_empty() && first.has_more && first.cursor == "C1");
    let second = d.list_folder_continue("C1").await.unwrap();
    assert_eq!(second.entries, vec!["/folder/x.pdf"]);
    assert!(!second.has_more);
}

#[tokio::test]
async fn a_conflict_that_says_not_found_is_not_found() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/2/files/delete_v2"))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "error_summary": "path_lookup/not_found/..", "error": {".tag": "path_lookup"}})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/2/files/download"))
        .respond_with(
            ResponseTemplate::new(409).set_body_json(json!({"error_summary": "path/not_found/."})),
        )
        .mount(&server)
        .await;
    let d = dbx(&server);
    assert!(matches!(
        d.delete("/x.pdf").await,
        Err(DbxError::NotFound(_))
    ));
    assert!(matches!(
        d.download("/.manifest").await,
        Err(DbxError::NotFound(_))
    ));
}

#[tokio::test]
async fn other_conflicts_are_ordinary_errors() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(409)
                .set_body_json(json!({"error_summary": "path/conflict/file/.."})),
        )
        .mount(&server)
        .await;
    assert!(
        matches!(dbx(&server).delete("/x").await, Err(DbxError::Other(m)) if m.contains("conflict"))
    );
}

#[tokio::test]
async fn download_returns_the_file_bytes() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/2/files/download"))
        .and(header("dropbox-api-arg", r#"{"path":"/.manifest"}"#))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"MANIFEST".to_vec()))
        .mount(&server)
        .await;
    assert_eq!(
        dbx(&server).download("/.manifest").await.unwrap(),
        b"MANIFEST"
    );
}

// ---- retries and error text ---------------------------------------------------------

#[tokio::test]
async fn rate_limits_and_server_errors_are_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    dbx(&server).delete("/x.pdf").await.unwrap();
}

#[tokio::test]
async fn retries_are_bounded() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(3)
        .mount(&server)
        .await;
    let err = dbx(&server).delete("/x.pdf").await.unwrap_err();
    assert!(err.to_string().contains("500"), "{err}");
}

#[tokio::test]
async fn client_errors_are_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    assert!(dbx(&server).delete("/x.pdf").await.is_err());
}

#[tokio::test]
async fn an_error_that_echoes_the_access_token_is_scrubbed() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "error_summary": format!("invalid_access_token/{TOKEN}/..")})))
        .mount(&server)
        .await;
    let err = dbx(&server).delete("/x.pdf").await.unwrap_err();
    let text = format!("{err} {err:?}");
    assert!(!text.contains(TOKEN), "{text}");
    assert!(text.contains("[REDACTED]"), "{text}");
}

#[tokio::test]
async fn finish_batch_is_not_retried_after_a_server_error_because_it_may_have_committed() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/2/files/upload_session/finish_batch_v2"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&server)
        .await;
    let entry = FinishEntry {
        session_id: "S".into(),
        offset: 1,
        path: "/a.pdf".into(),
    };
    assert!(dbx(&server)
        .upload_session_finish_batch(&[entry])
        .await
        .is_err());
}

#[tokio::test]
async fn finish_batch_is_retried_after_a_rate_limit() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"entries": [{".tag": "success"}]})),
        )
        .mount(&server)
        .await;
    let entry = FinishEntry {
        session_id: "S".into(),
        offset: 1,
        path: "/a.pdf".into(),
    };
    let results = dbx(&server)
        .upload_session_finish_batch(&[entry])
        .await
        .unwrap();
    assert_eq!(results, vec![FinishResult::Committed]);
}

#[tokio::test]
async fn finish_batch_is_not_retried_after_a_timeout_but_idempotent_calls_are() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/2/files/upload_session/finish_batch_v2"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(500)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/2/files/delete_v2"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(500)))
        .expect(3)
        .mount(&server)
        .await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(50))
        .build()
        .unwrap();
    let d = HttpDropbox::with_endpoints(
        client,
        AccessToken::new(TOKEN),
        &server.uri(),
        &server.uri(),
        quick_retry(),
    );
    let entry = FinishEntry {
        session_id: "S".into(),
        offset: 1,
        path: "/a.pdf".into(),
    };
    assert!(d.upload_session_finish_batch(&[entry]).await.is_err());
    assert!(d.delete("/a.pdf").await.is_err());
}
