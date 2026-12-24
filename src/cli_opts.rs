//! Command line of the local dry-run tool (`dossier-cli`).

use std::path::PathBuf;

pub const USAGE: &str = "\
dossier-cli: run the Dossier update against a local zip with a dry-run Dropbox (no network)

USAGE:
    dossier-cli --zip <FILE> [--current-manifest <FILE>]

OPTIONS:
    --zip <FILE>               zip of PDFs plus .manifest, as the build produces it
    --current-manifest <FILE>  the manifest currently in Dropbox (JSON); default: none,
                               so every PDF is uploaded
    --help                     print this help";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOpts {
    pub zip: PathBuf,
    pub current_manifest: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliParse {
    Run(CliOpts),
    Help,
}

pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<CliParse, String> {
    let mut zip = None;
    let mut current_manifest = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Ok(CliParse::Help),
            "--zip" => zip = Some(PathBuf::from(args.next().ok_or("--zip needs a value")?)),
            "--current-manifest" => {
                current_manifest = Some(PathBuf::from(
                    args.next().ok_or("--current-manifest needs a value")?,
                ))
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(CliParse::Run(CliOpts {
        zip: zip.ok_or("--zip is required")?,
        current_manifest,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(args: &[&str]) -> Result<CliParse, String> {
        parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn no_options_is_an_error() {
        assert!(parse_strs(&[]).is_err());
    }

    #[test]
    fn required_option_only() {
        assert_eq!(
            parse_strs(&["--zip", "a.zip"]).unwrap(),
            CliParse::Run(CliOpts {
                zip: "a.zip".into(),
                current_manifest: None
            })
        );
    }

    #[test]
    fn all_options() {
        assert_eq!(
            parse_strs(&["--zip", "a.zip", "--current-manifest", "m.json"]).unwrap(),
            CliParse::Run(CliOpts {
                zip: "a.zip".into(),
                current_manifest: Some("m.json".into())
            })
        );
    }

    #[test]
    fn help_and_bad_arguments() {
        assert_eq!(parse_strs(&["--help"]).unwrap(), CliParse::Help);
        assert!(parse_strs(&["--zip"]).is_err());
        assert!(parse_strs(&["--zip", "a", "--bogus"]).is_err());
    }
}
