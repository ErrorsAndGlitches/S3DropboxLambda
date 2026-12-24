//! A string wrapper that never prints its contents.

use serde::Deserialize;
use std::fmt;

/// Holds a credential value. `Debug` is redacted and there is no `Display`, so a
/// secret cannot reach a log line through formatting by accident.
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Secret(value.into())
    }

    /// Returns the raw value. Call only where it is handed to a request.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([REDACTED])")
    }
}

/// Replaces every occurrence of each secret in `message` with `[REDACTED]`.
/// Used on text that came from a remote server before it is put in an error.
pub fn scrub(message: &str, secrets: &[&Secret]) -> String {
    let mut out = message.to_string();
    for secret in secrets {
        let raw = secret.expose();
        if !raw.is_empty() {
            out = out.replace(raw, "[REDACTED]");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_does_not_show_the_value() {
        let secret = Secret::new("hunter2-value");
        assert_eq!(format!("{secret:?}"), "Secret([REDACTED])");
        assert!(!format!("{:#?}", Some(&secret)).contains("hunter2"));
    }

    #[test]
    fn scrub_replaces_all_occurrences() {
        let a = Secret::new("tok-a");
        let b = Secret::new("tok-b");
        assert_eq!(
            scrub("x tok-a y tok-b z tok-a", &[&a, &b]),
            "x [REDACTED] y [REDACTED] z [REDACTED]"
        );
    }

    #[test]
    fn scrub_ignores_empty_secret() {
        assert_eq!(scrub("abc", &[&Secret::new("")]), "abc");
    }
}
