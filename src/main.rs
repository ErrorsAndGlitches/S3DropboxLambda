use anyhow::Context;
use aws_config::BehaviorVersion;
use lambda_runtime::{run, service_fn, Error, LambdaEvent};
use s3dropbox_lambda::app::{credential_param_from_env, handle_event};
use s3dropbox_lambda::aws::{S3ZipSource, SsmParameterStore};
use s3dropbox_lambda::dropbox_http::{build_http_client, HttpDropbox, HttpTokenRefresher};
use s3dropbox_lambda::event::S3Event;

#[tokio::main]
async fn main() -> Result<(), Error> {
    s3dropbox_lambda::logging::init();

    let aws_config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let params = SsmParameterStore::new(aws_sdk_ssm::Client::new(&aws_config));
    let source = S3ZipSource::new(aws_sdk_s3::Client::new(&aws_config));
    let http = build_http_client()?;
    let refresher = HttpTokenRefresher::new(http.clone());

    run(service_fn(|event: LambdaEvent<S3Event>| {
        let (params, source, refresher, http) = (&params, &source, &refresher, http.clone());
        async move {
            let param_name = credential_param_from_env()?;
            handle_event(
                &param_name,
                &event.payload,
                params,
                refresher,
                source,
                |token| HttpDropbox::new(http, token),
            )
            .await
            .context("Dossier update failed")
            .map(|_| ())
            .map_err(Error::from)
        }
    }))
    .await
}
