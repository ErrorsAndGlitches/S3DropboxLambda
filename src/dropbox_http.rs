//! A small typed HTTP client for the Dropbox API v2 calls the Lambda makes, plus the OAuth
//! refresh-token exchange.

use crate::credential::{AccessToken, DropboxCredential, TokenRefresher};
use crate::dropbox::{DbxError, DropboxApi, FinishEntry, FinishResult, FolderPage};
use crate::secret::{scrub, Secret};
use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde_json::{json, Value};
use std::time::Duration;

pub const API_URL: &str = "https://api.dropboxapi.com";
pub const CONTENT_URL: &str = "https://content.dropboxapi.com";
pub const TOKEN_URL: &str = "https://api.dropbox.com/oauth2/token";

const API_ARG: HeaderName = HeaderName::from_static("dropbox-api-arg");

/// Exponential backoff for transient failures. Which failures are retried depends on whether
/// the call is idempotent; see `send_with_retry`.
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        RetryPolicy {
            max_attempts: 5,
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(20),
        }
    }
}

impl RetryPolicy {
    pub fn none() -> Self {
        RetryPolicy {
            max_attempts: 1,
            base_delay: Duration::ZERO,
            max_delay: Duration::ZERO,
        }
    }

    fn delay(&self, attempt: u32, retry_after: Option<Duration>) -> Duration {
        let backoff = self
            .base_delay
            .saturating_mul(1u32 << attempt.saturating_sub(1).min(10));
        retry_after.unwrap_or(backoff).min(self.max_delay)
    }
}

pub fn build_http_client() -> Result<Client> {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .user_agent(concat!("s3-dropbox-lambda/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| anyhow!("unable to build the HTTP client: {e}"))
}

/// Sends the request built by `build`, retrying transient failures. The final response is
/// returned whatever its status; the caller maps errors.
///
/// With `idempotent == false` (a call that may have taken effect even though its response
/// was lost) only 429 and connection failures, which cannot have reached the server's
/// handler, are retried; a timeout or a 5xx is returned as the failure.
async fn send_with_retry(
    policy: &RetryPolicy,
    idempotent: bool,
    build: impl Fn() -> RequestBuilder,
) -> Result<Response, String> {
    let mut attempt = 1;
    loop {
        match build().send().await {
            Ok(response) => {
                let status = response.status();
                let transient = status == StatusCode::TOO_MANY_REQUESTS
                    || (idempotent && status.is_server_error());
                if transient && attempt < policy.max_attempts {
                    let retry_after = response
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .map(Duration::from_secs);
                    tracing::warn!("Dropbox returned HTTP {status}; retrying (attempt {attempt})");
                    tokio::time::sleep(policy.delay(attempt, retry_after)).await;
                    attempt += 1;
                    continue;
                }
                return Ok(response);
            }
            Err(e) => {
                let transient =
                    e.is_connect() || (idempotent && (e.is_timeout() || e.is_request()));
                if transient && attempt < policy.max_attempts {
                    tracing::warn!(
                        "Dropbox request failed ({e}); retrying (attempt {attempt})",
                        e = e.without_url()
                    );
                    tokio::time::sleep(policy.delay(attempt, None)).await;
                    attempt += 1;
                    continue;
                }
                return Err(format!("request to Dropbox failed: {}", e.without_url()));
            }
        }
    }
}

/// Only these parts of an error response are repeated: the HTTP status and Dropbox's short
/// `error_summary` (or the OAuth `error` code). The raw body is never echoed.
fn error_summary(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let text = value
        .get("error_summary")
        .and_then(Value::as_str)
        .or_else(|| value.get("error").and_then(Value::as_str))?;
    Some(text.chars().take(200).collect())
}

/// JSON for a `Dropbox-API-Arg` header, which must be ASCII: non-ASCII characters are
/// written as `\uXXXX` escapes.
pub fn api_arg_json(value: &Value) -> String {
    let mut out = String::new();
    for c in value.to_string().chars() {
        if c.is_ascii() && c != '\u{7f}' {
            out.push(c);
        } else {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

pub struct HttpDropbox {
    client: Client,
    token: AccessToken,
    api_url: String,
    content_url: String,
    retry: RetryPolicy,
}

impl HttpDropbox {
    pub fn new(client: Client, token: AccessToken) -> Self {
        Self::with_endpoints(client, token, API_URL, CONTENT_URL, RetryPolicy::default())
    }

    pub fn with_endpoints(
        client: Client,
        token: AccessToken,
        api_url: &str,
        content_url: &str,
        retry: RetryPolicy,
    ) -> Self {
        HttpDropbox {
            client,
            token,
            api_url: api_url.trim_end_matches('/').to_string(),
            content_url: content_url.trim_end_matches('/').to_string(),
            retry,
        }
    }

    fn scrub(&self, message: String) -> String {
        scrub(&message, &[&self.token.0])
    }

    async fn error_from(&self, response: Response) -> DbxError {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let summary = error_summary(&body);
        if status == StatusCode::CONFLICT
            && summary.as_deref().is_some_and(|s| s.contains("not_found"))
        {
            return DbxError::NotFound(self.scrub(summary.unwrap_or_default()));
        }
        DbxError::Other(self.scrub(match summary {
            Some(s) => format!("Dropbox returned HTTP {status}: {s}"),
            None => format!("Dropbox returned HTTP {status}"),
        }))
    }

    async fn call(
        &self,
        idempotent: bool,
        build: impl Fn() -> RequestBuilder,
    ) -> Result<Response, DbxError> {
        let response = send_with_retry(&self.retry, idempotent, || {
            build().bearer_auth(self.token.expose())
        })
        .await
        .map_err(|m| DbxError::Other(self.scrub(m)))?;
        if response.status().is_success() {
            Ok(response)
        } else {
            Err(self.error_from(response).await)
        }
    }

    async fn rpc(&self, path: &str, body: &Value, idempotent: bool) -> Result<Value, DbxError> {
        let url = format!("{}{path}", self.api_url);
        let response = self
            .call(idempotent, || self.client.post(&url).json(body))
            .await?;
        response.json::<Value>().await.map_err(|_| {
            DbxError::Other(format!("Dropbox returned an unreadable response to {path}"))
        })
    }

    async fn content_call(
        &self,
        path: &str,
        arg: &Value,
        body: Option<&[u8]>,
    ) -> Result<Response, DbxError> {
        let url = format!("{}{path}", self.content_url);
        let arg_header = HeaderValue::from_str(&api_arg_json(arg))
            .map_err(|_| DbxError::Other("invalid Dropbox-API-Arg".to_string()))?;
        self.call(true, || {
            let request = self
                .client
                .post(&url)
                .header(API_ARG, arg_header.clone())
                .header(reqwest::header::CONTENT_TYPE, "application/octet-stream");
            match body {
                Some(data) => request.body(data.to_vec()),
                None => request,
            }
        })
        .await
    }
}

fn folder_page(value: &Value) -> Result<FolderPage, DbxError> {
    let bad = || DbxError::Other("Dropbox returned an unreadable folder listing".to_string());
    let entries = value
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(bad)?
        .iter()
        .map(|e| {
            e.get("path_lower")
                .or_else(|| e.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        })
        .collect();
    Ok(FolderPage {
        entries,
        cursor: value
            .get("cursor")
            .and_then(Value::as_str)
            .ok_or_else(bad)?
            .to_string(),
        has_more: value
            .get("has_more")
            .and_then(Value::as_bool)
            .ok_or_else(bad)?,
    })
}

#[async_trait]
impl DropboxApi for HttpDropbox {
    async fn upload_session_start(&self, data: &[u8]) -> Result<String, DbxError> {
        let response = self
            .content_call(
                "/2/files/upload_session/start",
                &json!({ "close": true }),
                Some(data),
            )
            .await?;
        let value: Value = response.json().await.map_err(|_| {
            DbxError::Other("Dropbox returned an unreadable upload session".to_string())
        })?;
        value
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| DbxError::Other("Dropbox returned no upload session id".to_string()))
    }

    async fn upload_session_finish_batch(
        &self,
        entries: &[FinishEntry],
    ) -> Result<Vec<FinishResult>, DbxError> {
        // finish_batch_v2 answers synchronously: every entry is committed or failed in the
        // response, so there is no job to poll.
        let body = json!({
            "entries": entries.iter().map(|e| json!({
                "cursor": { "session_id": e.session_id, "offset": e.offset },
                "commit": { "path": e.path, "mode": "overwrite", "autorename": false },
            })).collect::<Vec<_>>()
        });
        let value = self
            .rpc("/2/files/upload_session/finish_batch_v2", &body, false)
            .await?;
        let results = value
            .get("entries")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                DbxError::Other("Dropbox returned an unreadable batch result".to_string())
            })?;
        results
            .iter()
            .map(|r| match r.get(".tag").and_then(Value::as_str) {
                Some("success") => Ok(FinishResult::Committed),
                Some("failure") => {
                    let reason = r.get("failure").map(Value::to_string).unwrap_or_default();
                    Ok(FinishResult::Failed(
                        self.scrub(reason.chars().take(200).collect()),
                    ))
                }
                _ => Err(DbxError::Other(
                    "Dropbox returned an unknown batch entry".to_string(),
                )),
            })
            .collect()
    }

    async fn delete(&self, path: &str) -> Result<(), DbxError> {
        self.rpc("/2/files/delete_v2", &json!({ "path": path }), true)
            .await
            .map(|_| ())
    }

    async fn list_folder(&self, path: &str) -> Result<FolderPage, DbxError> {
        folder_page(
            &self
                .rpc("/2/files/list_folder", &json!({ "path": path }), true)
                .await?,
        )
    }

    async fn list_folder_continue(&self, cursor: &str) -> Result<FolderPage, DbxError> {
        folder_page(
            &self
                .rpc(
                    "/2/files/list_folder/continue",
                    &json!({ "cursor": cursor }),
                    true,
                )
                .await?,
        )
    }

    async fn download(&self, path: &str) -> Result<Vec<u8>, DbxError> {
        let response = self
            .content_call("/2/files/download", &json!({ "path": path }), None)
            .await?;
        response.bytes().await.map(|b| b.to_vec()).map_err(|_| {
            DbxError::Other("unable to read the downloaded file from Dropbox".to_string())
        })
    }

    async fn upload_overwrite(&self, path: &str, data: &[u8]) -> Result<(), DbxError> {
        self.content_call(
            "/2/files/upload",
            &json!({ "path": path, "mode": "overwrite" }),
            Some(data),
        )
        .await
        .map(|_| ())
    }
}

/// Exchanges the refresh token at Dropbox's OAuth endpoint (HTTP basic auth with the app
/// key and secret).
pub struct HttpTokenRefresher {
    client: Client,
    token_url: String,
    retry: RetryPolicy,
}

impl HttpTokenRefresher {
    pub fn new(client: Client) -> Self {
        Self::with_endpoint(client, TOKEN_URL, RetryPolicy::default())
    }

    pub fn with_endpoint(client: Client, token_url: &str, retry: RetryPolicy) -> Self {
        HttpTokenRefresher {
            client,
            token_url: token_url.to_string(),
            retry,
        }
    }
}

#[async_trait]
impl TokenRefresher for HttpTokenRefresher {
    async fn refresh(&self, credential: &DropboxCredential) -> Result<AccessToken> {
        let secrets: [&Secret; 3] = [
            &credential.app_key,
            &credential.app_secret,
            &credential.refresh_token,
        ];
        let clean = |m: String| scrub(&m, &secrets);
        let response = send_with_retry(&self.retry, true, || {
            self.client
                .post(&self.token_url)
                .basic_auth(
                    credential.app_key.expose(),
                    Some(credential.app_secret.expose()),
                )
                .form(&[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", credential.refresh_token.expose()),
                ])
        })
        .await
        .map_err(|m| anyhow!(clean(m)))?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if !status.is_success() {
            let detail = error_summary(&body)
                .filter(|s| {
                    s.len() <= 60 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                })
                .map(|s| format!(" ({s})"))
                .unwrap_or_default();
            bail!("Dropbox refused the token refresh: HTTP {status}{detail}");
        }
        let value: Value = serde_json::from_str(&body)
            .map_err(|_| anyhow!("Dropbox returned an unreadable token response"))?;
        match value.get("access_token").and_then(Value::as_str) {
            Some(token) if !token.is_empty() => Ok(AccessToken::new(token)),
            _ => bail!("Dropbox returned no access token"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_arg_escapes_non_ascii() {
        let arg = json!({ "path": "/café/日本/😀.pdf\u{7f}" });
        let text = api_arg_json(&arg);
        assert!(text.is_ascii(), "{text}");
        assert_eq!(
            text,
            r#"{"path":"/caf\u00e9/\u65e5\u672c/\ud83d\ude00.pdf\u007f"}"#
        );
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back, arg);
    }

    #[test]
    fn error_summary_takes_only_the_short_fields() {
        assert_eq!(
            error_summary(r#"{"error_summary":"path/not_found/.","error":{"x":1}}"#).as_deref(),
            Some("path/not_found/.")
        );
        assert_eq!(
            error_summary(r#"{"error":"invalid_grant"}"#).as_deref(),
            Some("invalid_grant")
        );
        assert_eq!(error_summary("plain text body"), None);
    }

    #[test]
    fn backoff_doubles_and_is_capped() {
        let p = RetryPolicy {
            max_attempts: 5,
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(3),
        };
        assert_eq!(p.delay(1, None), Duration::from_secs(1));
        assert_eq!(p.delay(2, None), Duration::from_secs(2));
        assert_eq!(p.delay(3, None), Duration::from_secs(3));
        assert_eq!(
            p.delay(1, Some(Duration::from_secs(60))),
            Duration::from_secs(3)
        );
    }
}
