//! Log setup. Our own crate logs at info; every other crate only at warn, and `RUST_LOG`
//! is deliberately not read, so an environment change cannot turn on HTTP-level debug logs
//! of requests that carry tokens.

use tracing_subscriber::EnvFilter;

pub fn init() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new(
            "warn,s3dropbox_lambda=info,s3_dropbox_lambda=info,dossier_cli=info",
        ))
        .with_ansi(false)
        .without_time()
        .with_target(false)
        .try_init();
}
