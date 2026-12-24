//! The Dropbox credential: read from SSM, traded for a short-lived access token on every
//! invocation, never written anywhere.

use crate::secret::Secret;
use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use serde_json::Value;

/// `{ "app_key": .., "app_secret": .., "refresh_token": .. }`. Other fields are ignored.
#[derive(Debug, Clone)]
pub struct DropboxCredential {
    pub app_key: Secret,
    pub app_secret: Secret,
    pub refresh_token: Secret,
}

impl DropboxCredential {
    /// Parses the SSM parameter value. Errors name the problem but never repeat any of the
    /// content, because the text may be a real credential.
    pub fn parse(raw: &Secret) -> Result<Self> {
        let value: Value = serde_json::from_str(raw.expose()).map_err(|e| {
            anyhow!(
                "the Dropbox credential parameter is not valid JSON ({:?} error)",
                e.classify()
            )
        })?;
        let object = value
            .as_object()
            .ok_or_else(|| anyhow!("the Dropbox credential parameter is not a JSON object"))?;
        let field = |name: &str| -> Result<Secret> {
            match object.get(name) {
                Some(Value::String(s)) if !s.is_empty() => Ok(Secret::new(s.clone())),
                Some(_) => {
                    bail!("the Dropbox credential field `{name}` must be a non-empty string")
                }
                None => bail!("the Dropbox credential is missing the field `{name}`"),
            }
        };
        Ok(DropboxCredential {
            app_key: field("app_key")?,
            app_secret: field("app_secret")?,
            refresh_token: field("refresh_token")?,
        })
    }
}

/// A short-lived Dropbox access token.
#[derive(Debug, Clone)]
pub struct AccessToken(pub Secret);

impl AccessToken {
    pub fn new(value: impl Into<String>) -> Self {
        AccessToken(Secret::new(value))
    }

    pub fn expose(&self) -> &str {
        self.0.expose()
    }
}

/// Where the credential JSON is stored. Read-only: there is deliberately no write method.
#[async_trait]
pub trait ParameterStore: Send + Sync {
    /// Reads the named parameter with decryption.
    async fn get_decrypted(&self, name: &str) -> Result<Secret>;
}

/// Trades a refresh token for an access token.
#[async_trait]
pub trait TokenRefresher: Send + Sync {
    async fn refresh(&self, credential: &DropboxCredential) -> Result<AccessToken>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_three_fields_and_ignores_extras() {
        let raw = Secret::new(
            r#"{"app_key":"k","app_secret":"s","refresh_token":"r","access_token":"old","expires_at":123}"#,
        );
        let cred = DropboxCredential::parse(&raw).unwrap();
        assert_eq!(cred.app_key.expose(), "k");
        assert_eq!(cred.app_secret.expose(), "s");
        assert_eq!(cred.refresh_token.expose(), "r");
    }

    #[test]
    fn missing_field_is_named() {
        let raw = Secret::new(r#"{"app_key":"k","app_secret":"s"}"#);
        let err = DropboxCredential::parse(&raw).unwrap_err().to_string();
        assert!(err.contains("refresh_token"), "{err}");
    }

    #[test]
    fn errors_never_repeat_the_content() {
        for bad in [
            r#"{"app_key":123456789,"app_secret":"SECRETVALUE","refresh_token":"r"}"#,
            "SECRETVALUE not json",
            r#"["SECRETVALUE"]"#,
            r#"{"app_key":"SECRETVALUE","app_secret":"","refresh_token":"r"}"#,
        ] {
            let err = DropboxCredential::parse(&Secret::new(bad)).unwrap_err();
            let text = format!("{err:#} {err:?}");
            assert!(
                !text.contains("SECRETVALUE") && !text.contains("123456789"),
                "{text}"
            );
        }
    }

    #[test]
    fn debug_output_is_redacted() {
        let cred = DropboxCredential::parse(&Secret::new(
            r#"{"app_key":"KEYVAL","app_secret":"SECVAL","refresh_token":"REFVAL"}"#,
        ))
        .unwrap();
        let shown = format!("{cred:?} {:?}", AccessToken::new("ACCVAL"));
        for v in ["KEYVAL", "SECVAL", "REFVAL", "ACCVAL"] {
            assert!(!shown.contains(v), "{shown}");
        }
    }
}
