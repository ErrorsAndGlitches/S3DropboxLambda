# The Dossier System

The Dossier System is an [AWS Lambda][] project, with infrastructure in a separate repository, that publishes
[Latex][] documents to [Dropbox][]. The problem that this system solves is:
  1. Neither Latex PDFs or intermediary files are committed to the source repository
  2. The projects are built in a reproducible manner
  3. The Latex PDFs are published to an easily accessible location

(2) is solved by using [Docker][] and (3) is solved by using AWS Lambda to publish the artifacts from building the Latex
documents to Dropbox.

The system, pictorially, looks like the following pipeline:
<p align="center">
  <img src="doc/DossierSystem.jpg" width="80%" height="80%"/>
</p>

The infrastructure is owned by the DossierCDK project (the older [DossierCloudFormationRuby][] project is superseded).

[AWS Lambda]: https://aws.amazon.com/lambda/
[Latex]: https://www.latex-project.org/
[Docker]: https://www.docker.com/
[Dropbox]: https://www.dropbox.com/
[DossierCloudFormationRuby]: https://github.com/ErrorsAndGlitches/DossierCloudFormationRuby

# S3DropboxLambda: The AWS Lambda Function

S3DropboxLambda is a Rust AWS Lambda function (runtime `provided.al2023`, `arm64`) that reacts to
[Amazon S3 Event Notifications][] (classic notifications, not EventBridge). The object named by the **last** record of
the event is a zip file holding the PDFs (in their folder hierarchy) and a `.manifest`. The Lambda:

1. reads the Dropbox credential and refreshes a short-lived access token (every invocation),
2. downloads `/.manifest` from the Dropbox app folder (missing means "upload everything"),
3. deletes PDFs that are no longer in the new manifest, and removes folders that become empty,
4. uploads new or changed PDFs as one batch and waits for Dropbox to confirm every file,
5. replaces `/.manifest`. This is last, so a failed run is redone in full by the next one.

## Configuration

| Environment variable       | Description                                                                          |
|----------------------------|--------------------------------------------------------------------------------------|
| `DBX_CREDENTIAL_SSM_PARAM` | **Name** of the SSM SecureString parameter that holds the Dropbox credential (a name, not a value) |

The parameter value is JSON: `{"app_key": "...", "app_secret": "...", "refresh_token": "..."}`. Extra fields (for
example from the Dropbox SDK's credential file) are ignored. The Lambda only reads it, never writes it back, and never
logs any token or secret.

IAM the execution role needs (and nothing else for AWS):

* `s3:GetObject` on the zip object key,
* `ssm:GetParameter` on the credential parameter (plus `kms:Decrypt` on its key only if the parameter uses a
  customer-managed key; the default `alias/aws/ssm` key needs no grant),
* CloudWatch Logs on its own log group.

The Lambda needs outbound HTTPS to `api.dropbox.com`, `api.dropboxapi.com` and `content.dropboxapi.com`. Memory: the
zip is held in memory (a zip over 256 MiB, or over 256 MiB once decompressed, is rejected; one near those limits needs about 1 GB), so start at 512 MB for typical zips. Each PDF must be at most 150 MiB, the Dropbox single-request limit. The Dropbox app needs the scopes `files.metadata.read`,
`files.metadata.write`, `files.content.read` and `files.content.write` (access type: App folder).

[Amazon S3 Event Notifications]: http://docs.aws.amazon.com/AmazonS3/latest/dev/NotificationHowTo.html

# Building

Requirements: a Rust toolchain with the `aarch64-unknown-linux-gnu` target (`rustup target add
aarch64-unknown-linux-gnu`), [cargo-lambda][] (`cargo install cargo-lambda`) and [Zig][] on `PATH` (cargo-lambda uses it
to cross-compile; `pip3 install ziglang` works).

```
cargo lambda build --release --arm64 --output-format zip
# output: target/lambda/s3-dropbox-lambda/bootstrap.zip
```

The zip holds one file, `bootstrap`. Deploy it with runtime `provided.al2023`, architecture `arm64`, handler `bootstrap`.
The first build compiles the AWS SDK and takes a while.

[cargo-lambda]: https://www.cargo-lambda.info/
[Zig]: https://ziglang.org/

## Running Tests

```
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
```

All tests are offline: S3, SSM and Dropbox are mocked, and the HTTP client tests use a mock server on the loopback
interface.

## Running Locally

`dossier-cli` is the equivalent of the old `sbt run-dossier`. It runs the update against a local zip with an in-memory
dry-run Dropbox and prints the operations that would be sent. It makes no network calls and needs no credentials.

```
cargo run --features cli --bin dossier-cli -- --help
cargo run --features cli --bin dossier-cli -- --zip dossier-latex-pdfs.zip [--current-manifest manifest.json]
```

`--current-manifest` is the manifest currently in Dropbox; without it every PDF is uploaded.
