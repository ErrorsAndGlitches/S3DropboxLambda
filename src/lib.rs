//! S3DropboxLambda: publishes the Dossier PDFs from an S3 zip to a Dropbox app folder.
//!
//! The zip holds the PDFs and a `.manifest`. The Lambda compares that manifest to the
//! `/.manifest` stored in Dropbox, deletes PDFs that are gone, uploads PDFs that changed,
//! and replaces the manifest.

pub mod app;
pub mod aws;
pub mod cli_opts;
pub mod credential;
pub mod dbx_files;
pub mod dossier_main;
pub mod dropbox;
pub mod dropbox_http;
pub mod dry_run;
pub mod event;
pub mod logging;
pub mod manifest;
pub mod secret;
pub mod zip_artifact;
