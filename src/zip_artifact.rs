//! Reads the build's zip (PDFs plus a `.manifest`) and decides what changed.

use crate::dbx_files::MAX_UPLOAD_BYTES;
use crate::manifest::{Manifest, MANIFEST_FILENAME};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashSet;
use std::io::{Cursor, Read};

const PDF_SUFFIX: &str = ".pdf";

/// Upper bound on the total uncompressed size of one zip. The Lambda holds everything in
/// memory, so a runaway or malicious archive fails cleanly instead of exhausting memory.
pub const MAX_UNCOMPRESSED_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipFileEntry {
    pub filename: String,
    pub data: Vec<u8>,
}

impl ZipFileEntry {
    pub fn new(filename: impl Into<String>, data: impl Into<Vec<u8>>) -> Self {
        ZipFileEntry {
            filename: filename.into(),
            data: data.into(),
        }
    }
}

/// Reads every entry (directories included, with empty data) in archive order.
pub fn read_zip_entries(bytes: &[u8], max_uncompressed: u64) -> Result<Vec<ZipFileEntry>> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).context("not a readable zip file")?;
    let mut budget = max_uncompressed;
    let mut entries = Vec::with_capacity(archive.len());
    for index in 0..archive.len() {
        let mut file = archive
            .by_index(index)
            .with_context(|| format!("unable to read zip entry #{index}"))?;
        let name = file.name().to_string();
        tracing::info!("Reading new zip entry: {name}");
        let mut data = Vec::new();
        // Read one byte past the budget so an over-limit entry is detected, not truncated.
        let read = file
            .by_ref()
            .take(budget.saturating_add(1))
            .read_to_end(&mut data)
            .with_context(|| format!("unable to decompress zip entry {name}"))?;
        if read as u64 > budget {
            bail!("zip file is larger than the {max_uncompressed} byte limit once decompressed");
        }
        budget -= read as u64;
        entries.push(ZipFileEntry {
            filename: name,
            data,
        });
    }
    Ok(entries)
}

/// A relative path with no empty, `.` or `..` segment that names a `.pdf` file. Manifest names
/// become Dropbox paths (and `delete` is recursive on folders), so nothing else is accepted.
pub fn is_valid_pdf_path(name: &str) -> bool {
    name.ends_with(PDF_SUFFIX)
        && !name.starts_with('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
        && name
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
}

/// The PDFs and the manifest unpacked from one zip.
#[derive(Debug)]
pub struct DossierArtifact {
    pdf_files: Vec<ZipFileEntry>,
    manifest: Manifest,
}

impl DossierArtifact {
    pub fn from_entries(entries: Vec<ZipFileEntry>) -> Result<Self> {
        let mut pdf_files = Vec::new();
        let mut manifest_data: Option<Vec<u8>> = None;
        for entry in entries {
            if entry.filename == MANIFEST_FILENAME {
                if manifest_data.is_some() {
                    bail!("the zip contains more than one '{MANIFEST_FILENAME}'");
                }
                manifest_data = Some(entry.data);
            } else if entry.filename.ends_with(PDF_SUFFIX) {
                pdf_files.push(entry);
            }
        }
        let manifest_data = manifest_data
            .ok_or_else(|| anyhow!("Did not find '{MANIFEST_FILENAME}' file in zip file"))?;
        let manifest =
            Manifest::parse(&manifest_data).context("the zip's .manifest is not valid")?;
        // Identity rule: a manifest entry is paired with the zip entry of exactly the same name.
        // Case-folded names are used only to detect names Dropbox would treat as one path.
        let fold = |name: &str| name.to_lowercase();
        let mut zip_folded = HashSet::new();
        for entry in &pdf_files {
            if !zip_folded.insert(fold(&entry.filename)) {
                bail!("the zip contains {} more than once", entry.filename);
            }
        }
        let mut names = HashSet::new();
        for state in &manifest.file_states {
            if !is_valid_pdf_path(&state.filename) {
                bail!(
                    "the manifest lists an invalid PDF path: {:?}",
                    state.filename
                );
            }
            if !names.insert(fold(&state.filename)) {
                bail!("the manifest lists {} more than once", state.filename);
            }
            let Some(pdf) = pdf_files.iter().find(|e| e.filename == state.filename) else {
                bail!(
                    "the manifest lists {} but the zip has no PDF with exactly that name",
                    state.filename
                );
            };
            if pdf.data.len() > MAX_UPLOAD_BYTES {
                bail!(
                    "{} is {} bytes; Dropbox accepts at most {MAX_UPLOAD_BYTES} bytes per upload",
                    pdf.filename,
                    pdf.data.len()
                );
            }
        }
        // A name may not also be a folder of another name (`a.pdf` and `a.pdf/b.pdf`).
        for name in &names {
            let mut prefix = name.as_str();
            while let Some((parent, _)) = prefix.rsplit_once('/') {
                if names.contains(parent) {
                    bail!("the manifest uses {parent} both as a file and as a folder");
                }
                prefix = parent;
            }
        }
        Ok(DossierArtifact {
            pdf_files,
            manifest,
        })
    }

    pub fn from_zip(bytes: &[u8]) -> Result<Self> {
        Self::from_entries(read_zip_entries(bytes, MAX_UNCOMPRESSED_BYTES)?)
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn pdf_files(&self) -> &[ZipFileEntry] {
        &self.pdf_files
    }

    /// Names in the old manifest that are gone from the new one. Old names that are not valid
    /// PDF paths are skipped (and logged) rather than turned into Dropbox deletes.
    pub fn filenames_to_remove(&self, old_manifest: &Manifest) -> Vec<String> {
        // Dropbox deletes are case-insensitive: deleting `A.pdf` would remove the `a.pdf` the
        // new manifest keeps, so such names are not deleted (the kept file is the same path).
        let kept: HashSet<String> = self
            .manifest
            .file_states
            .iter()
            .map(|f| f.filename.to_lowercase())
            .collect();
        self.manifest
            .filenames_to_remove(old_manifest)
            .into_iter()
            .filter(|name| {
                if !is_valid_pdf_path(name) {
                    tracing::warn!("Ignoring invalid path in the current manifest: {name:?}");
                    return false;
                }
                if kept.contains(&name.to_lowercase()) {
                    tracing::info!(
                        "Not deleting {name}: the new manifest keeps it in another case"
                    );
                    return false;
                }
                true
            })
            .collect()
    }

    /// PDFs whose manifest entry is new or changed, in zip order. `from_entries` guarantees each
    /// manifest name has exactly one zip entry of the same name, so this returns one entry per
    /// changed manifest entry; `dossier_main::update` asserts that before writing the manifest.
    pub fn zip_file_entries_to_update(&self, old_manifest: &Manifest) -> Vec<&ZipFileEntry> {
        let to_update: HashSet<String> = self
            .manifest
            .files_to_update(old_manifest)
            .into_iter()
            .map(|f| f.filename)
            .collect();
        self.pdf_files
            .iter()
            .filter(|entry| to_update.contains(&entry.filename))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::FileState;
    use std::io::Write;

    fn zip_bytes(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn run_zip_test(entries: Vec<(String, Vec<u8>)>) {
        let refs: Vec<(&str, Vec<u8>)> = entries
            .iter()
            .map(|(n, d)| (n.as_str(), d.clone()))
            .collect();
        let read = read_zip_entries(&zip_bytes(&refs), MAX_UNCOMPRESSED_BYTES).unwrap();
        assert_eq!(read.len(), entries.len());
        for (entry, (name, data)) in read.iter().zip(entries.iter()) {
            assert_eq!(&entry.filename, name);
            assert_eq!(&entry.data, data);
        }
    }

    #[test]
    fn iterates_over_several_files_with_names_and_contents() {
        run_zip_test(
            (1..=5)
                .map(|n| {
                    (
                        format!("file_{n}"),
                        format!("This is the contents of file {n}").into_bytes(),
                    )
                })
                .collect(),
        );
    }

    #[test]
    fn decompresses_a_single_large_1mb_file() {
        run_zip_test(vec![(
            "some_file".to_string(),
            (1..=1024 * 1024).map(|i| i as u8).collect(),
        )]);
    }

    #[test]
    fn reads_the_pdf_test_zip_with_directories_and_manifest() {
        let bytes = include_bytes!("../tests/resources/test-files.zip");
        let entries = read_zip_entries(bytes, MAX_UNCOMPRESSED_BYTES).unwrap();
        assert_eq!(entries.len(), 8);
        assert!(entries.iter().any(|e| e.filename == ".manifest"));
    }

    #[test]
    fn rejects_a_zip_that_is_too_large_once_decompressed() {
        let bytes = zip_bytes(&[("big", vec![0u8; 10_000])]);
        assert!(read_zip_entries(&bytes, 9_999).is_err());
        assert!(read_zip_entries(&bytes, 10_000).is_ok());
    }

    #[test]
    fn rejects_bytes_that_are_not_a_zip() {
        assert!(read_zip_entries(b"definitely not a zip", MAX_UNCOMPRESSED_BYTES).is_err());
    }

    fn test_entries() -> Vec<ZipFileEntry> {
        vec![
            ZipFileEntry::new("file-0.pdf", ""),
            ZipFileEntry::new("folder-1/", ""),
            ZipFileEntry::new("folder-1/file-1.pdf", ""),
            ZipFileEntry::new(
                ".manifest",
                r#"{ "fileStates":[
                { "filename": "file-0.pdf", "md5sum": "file-0-md5sum" },
                { "filename": "folder-1/file-1.pdf", "md5sum": "file-1-md5sum" }
                ]}"#,
            ),
        ]
    }

    fn artifact_with_manifest(names: &[&str], pdfs: &[&str]) -> anyhow::Result<DossierArtifact> {
        let states: Vec<String> = names
            .iter()
            .map(|n| format!(r#"{{"filename":"{n}","md5sum":"m"}}"#))
            .collect();
        let mut entries: Vec<ZipFileEntry> =
            pdfs.iter().map(|p| ZipFileEntry::new(*p, "")).collect();
        entries.push(ZipFileEntry::new(
            ".manifest",
            format!(r#"{{"fileStates":[{}]}}"#, states.join(",")),
        ));
        DossierArtifact::from_entries(entries)
    }

    #[test]
    fn valid_and_invalid_pdf_paths() {
        for ok in [
            "a.pdf",
            "dir/a.pdf",
            "d1/d2/a b.pdf",
            "caf\u{e9}/\u{65e5}.pdf",
        ] {
            assert!(is_valid_pdf_path(ok), "{ok}");
        }
        for bad in [
            "",
            "/a.pdf",
            "a.pdf/",
            "dir",
            "dir/",
            "../a.pdf",
            "a/../b.pdf",
            "a//b.pdf",
            "./a.pdf",
            ".manifest",
            "a\\b.pdf",
            "a\nb.pdf",
            "a.PDF",
        ] {
            assert!(!is_valid_pdf_path(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_manifest_with_an_invalid_path_rejects_the_zip() {
        assert!(artifact_with_manifest(&["../x.pdf"], &[]).is_err());
        assert!(artifact_with_manifest(&["folder"], &[]).is_err());
    }

    #[test]
    fn duplicate_names_reject_the_zip() {
        assert!(artifact_with_manifest(&["a.pdf", "a.pdf"], &["a.pdf"]).is_err());
        assert!(artifact_with_manifest(&["a.pdf"], &["a.pdf", "a.pdf"]).is_err());
    }

    #[test]
    fn names_differing_only_in_case_are_duplicates() {
        assert!(artifact_with_manifest(&["A.pdf", "a.pdf"], &["A.pdf", "a.pdf"]).is_err());
        assert!(artifact_with_manifest(&["a.pdf"], &["A.pdf", "a.pdf"]).is_err());
    }

    #[test]
    fn a_name_used_as_both_file_and_folder_rejects_the_zip() {
        assert!(
            artifact_with_manifest(&["a.pdf", "a.pdf/b.pdf"], &["a.pdf", "a.pdf/b.pdf"]).is_err()
        );
        assert!(artifact_with_manifest(&["d/a.pdf", "d/b.pdf"], &["d/a.pdf", "d/b.pdf"]).is_ok());
    }

    #[test]
    fn a_manifest_entry_without_its_pdf_rejects_the_zip() {
        // Otherwise the entry's md5 would be recorded and the PDF never published.
        let err = artifact_with_manifest(&["a.pdf", "b.pdf"], &["a.pdf"]).unwrap_err();
        assert!(err.to_string().contains("b.pdf"), "{err}");
    }

    #[test]
    fn two_manifests_in_the_zip_reject_it() {
        let entries = vec![
            ZipFileEntry::new(".manifest", r#"{"fileStates":[]}"#),
            ZipFileEntry::new(".manifest", r#"{"fileStates":[]}"#),
        ];
        assert!(DossierArtifact::from_entries(entries).is_err());
    }

    #[test]
    fn a_name_kept_in_another_case_is_not_deleted() {
        let artifact = artifact_with_manifest(&["a.pdf"], &["a.pdf"]).unwrap();
        let old = Manifest::new(vec![
            FileState::new("A.pdf", "m"),
            FileState::new("a.pdf", "m"),
        ]);
        assert!(artifact.filenames_to_remove(&old).is_empty());
    }

    #[test]
    fn a_manifest_name_that_matches_a_pdf_only_by_case_rejects_the_zip() {
        let err = artifact_with_manifest(&["Report.pdf"], &["report.pdf"]).unwrap_err();
        assert!(err.to_string().contains("Report.pdf"), "{err}");
    }

    #[test]
    fn a_pdf_over_the_upload_limit_rejects_the_zip_before_anything_is_changed() {
        let entries = vec![
            ZipFileEntry::new("big.pdf", vec![0u8; MAX_UPLOAD_BYTES + 1]),
            ZipFileEntry::new(
                ".manifest",
                r#"{"fileStates":[{"filename":"big.pdf","md5sum":"m"}]}"#,
            ),
        ];
        assert!(DossierArtifact::from_entries(entries).is_err());
    }

    #[test]
    fn invalid_names_in_the_old_manifest_are_never_deleted() {
        let artifact = artifact_with_manifest(&["a.pdf"], &["a.pdf"]).unwrap();
        let old = Manifest::new(vec![
            FileState::new("a.pdf", "m"),
            FileState::new("some-folder", "m"),
            FileState::new("../x.pdf", "m"),
            FileState::new("gone.pdf", "m"),
        ]);
        assert_eq!(
            artifact.filenames_to_remove(&old),
            vec!["gone.pdf".to_string()]
        );
    }

    #[test]
    fn unpacks_pdfs_and_the_manifest() {
        let artifact = DossierArtifact::from_entries(test_entries()).unwrap();
        assert_eq!(
            artifact.manifest(),
            &Manifest::new(vec![
                FileState::new("file-0.pdf", "file-0-md5sum"),
                FileState::new("folder-1/file-1.pdf", "file-1-md5sum"),
            ])
        );
        // directory entries are not PDFs
        assert_eq!(artifact.pdf_files().len(), 2);
    }

    #[test]
    fn a_missing_manifest_is_an_error() {
        let result = DossierArtifact::from_entries(vec![
            ZipFileEntry::new("file-0.pdf", ""),
            ZipFileEntry::new("file-1.pdf", ""),
        ]);
        assert!(result.unwrap_err().to_string().contains(".manifest"));
    }

    #[test]
    fn an_unparseable_manifest_is_an_error() {
        let result =
            DossierArtifact::from_entries(vec![ZipFileEntry::new(".manifest", "not json")]);
        assert!(result.is_err());
    }

    #[test]
    fn identical_manifest_has_no_differences() {
        let artifact = DossierArtifact::from_entries(test_entries()).unwrap();
        let old = artifact.manifest().clone();
        assert!(artifact.filenames_to_remove(&old).is_empty());
        assert!(artifact.zip_file_entries_to_update(&old).is_empty());
    }

    #[test]
    fn different_manifest_gives_the_expected_differences() {
        let artifact = DossierArtifact::from_entries(test_entries()).unwrap();
        let old = Manifest::new(vec![
            FileState::new("file-0.pdf", "file-0-old-md5sum"),
            FileState::new("file-2.pdf", "file-2-md5sum"),
        ]);
        assert_eq!(
            artifact.filenames_to_remove(&old),
            vec!["file-2.pdf".to_string()]
        );
        let names: Vec<&str> = artifact
            .zip_file_entries_to_update(&old)
            .iter()
            .map(|e| e.filename.as_str())
            .collect();
        assert_eq!(names, vec!["file-0.pdf", "folder-1/file-1.pdf"]);
    }
}
