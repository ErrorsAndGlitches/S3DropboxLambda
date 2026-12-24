//! Local equivalent of the old `sbt run-dossier`: runs the update against a zip on disk
//! with a dry-run Dropbox. Nothing leaves the machine.

use anyhow::{Context, Result};
use async_trait::async_trait;
use s3dropbox_lambda::cli_opts::{parse, CliParse, USAGE};
use s3dropbox_lambda::dbx_files::{fetch_current_manifest, DbxFiles};
use s3dropbox_lambda::dossier_main::{update, ZipSource};
use s3dropbox_lambda::dry_run::DryRunDbx;
use s3dropbox_lambda::manifest::Manifest;
use std::path::PathBuf;

struct FileZipSource(PathBuf);

#[async_trait]
impl ZipSource for FileZipSource {
    async fn fetch_zip(&self, _bucket: &str, _key: &str) -> Result<Vec<u8>> {
        std::fs::read(&self.0).with_context(|| format!("unable to read {}", self.0.display()))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    s3dropbox_lambda::logging::init();
    let opts = match parse(std::env::args().skip(1)) {
        Ok(CliParse::Run(opts)) => opts,
        Ok(CliParse::Help) => {
            println!("{USAGE}");
            return Ok(());
        }
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}");
            std::process::exit(2);
        }
    };

    let current = match &opts.current_manifest {
        Some(path) => {
            let bytes = std::fs::read(path)
                .with_context(|| format!("unable to read {}", path.display()))?;
            Some(Manifest::parse(&bytes).context("the current manifest is not valid")?)
        }
        None => None,
    };
    let dbx = DryRunDbx::new(current.as_ref());
    let files = DbxFiles::new(dbx.clone());
    let current = fetch_current_manifest(files.api()).await?;
    let summary = update(
        &FileZipSource(opts.zip.clone()),
        &files,
        &current,
        "local",
        "local.zip",
    )
    .await?;

    println!("Dry run: operations that would be sent to Dropbox:");
    for op in dbx.ops() {
        println!("  {op}");
    }
    println!(
        "Summary: {} deleted, {} uploaded, {} files in manifest",
        summary.deleted, summary.uploaded, summary.manifest_files
    );
    Ok(())
}
