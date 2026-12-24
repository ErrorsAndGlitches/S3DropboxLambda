//! The manifest: the md5 of every PDF's LaTeX sources, keyed by path. The build writes one
//! into the zip and the Lambda keeps a copy as `/.manifest` in the Dropbox app folder.

use serde::{Deserialize, Serialize};

pub const MANIFEST_FILENAME: &str = ".manifest";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileState {
    pub filename: String,
    pub md5sum: String,
}

impl FileState {
    pub fn new(filename: impl Into<String>, md5sum: impl Into<String>) -> Self {
        FileState {
            filename: filename.into(),
            md5sum: md5sum.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Manifest {
    #[serde(rename = "fileStates")]
    pub file_states: Vec<FileState>,
}

impl Manifest {
    pub fn new(file_states: Vec<FileState>) -> Self {
        Manifest { file_states }
    }

    pub fn parse(data: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(data)
    }

    /// Compact JSON, `{"fileStates":[{"filename":..,"md5sum":..}]}`.
    pub fn to_json_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("a manifest always serializes")
    }

    /// Files in `old_manifest` that are not in this manifest.
    pub fn filenames_to_remove(&self, old_manifest: &Manifest) -> Vec<String> {
        multiset_diff(&old_manifest.filenames(), &self.filenames())
    }

    /// File states in this manifest that are new or whose md5 differs from `old_manifest`.
    pub fn files_to_update(&self, old_manifest: &Manifest) -> Vec<FileState> {
        multiset_diff(&self.file_states, &old_manifest.file_states)
    }

    fn filenames(&self) -> Vec<String> {
        self.file_states
            .iter()
            .map(|f| f.filename.clone())
            .collect()
    }
}

/// `a` without one occurrence of each element of `b`, in `a`'s order (Scala `List.diff`).
fn multiset_diff<T: PartialEq + Clone>(a: &[T], b: &[T]) -> Vec<T> {
    let mut remaining: Vec<T> = a.to_vec();
    for item in b {
        if let Some(pos) = remaining.iter().position(|x| x == item) {
            remaining.remove(pos);
        }
    }
    remaining
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filename(index: usize) -> String {
        format!("file{index}")
    }

    fn test_manifest(indices: impl IntoIterator<Item = usize>) -> Manifest {
        Manifest::new(
            indices
                .into_iter()
                .map(|i| FileState::new(filename(i), format!("md5sum-{}", filename(i))))
                .collect(),
        )
    }

    #[test]
    fn identical_manifests_have_no_updates_and_no_removals() {
        let new = test_manifest(0..4);
        let old = test_manifest(0..4);
        assert!(new.files_to_update(&old).is_empty());
        assert!(new.filenames_to_remove(&old).is_empty());
    }

    #[test]
    fn one_new_file_is_one_update() {
        let new = test_manifest(0..4);
        let old = test_manifest(0..3);
        assert_eq!(
            new.files_to_update(&old),
            vec![FileState::new("file3", "md5sum-file3")]
        );
        assert!(new.filenames_to_remove(&old).is_empty());
    }

    #[test]
    fn one_missing_file_is_one_removal() {
        let new = test_manifest(0..3);
        let old = test_manifest(0..4);
        assert!(new.files_to_update(&old).is_empty());
        assert_eq!(new.filenames_to_remove(&old), vec!["file3".to_string()]);
    }

    #[test]
    fn same_files_with_different_contents_are_all_updates() {
        let new = Manifest::new(
            (0..4)
                .map(|i| FileState::new(filename(i), format!("new-md5sum-file{i}")))
                .collect(),
        );
        let old = test_manifest(0..4);
        assert_eq!(
            new.files_to_update(&old),
            (0..4)
                .map(|i| FileState::new(filename(i), format!("new-md5sum-file{i}")))
                .collect::<Vec<_>>()
        );
        assert!(new.filenames_to_remove(&old).is_empty());
    }

    #[test]
    fn identical_manifests_are_equal() {
        assert_eq!(test_manifest(0..4), test_manifest(0..4));
    }

    #[test]
    fn serializes_to_the_expected_json() {
        let json = test_manifest([0]).to_json_bytes();
        assert_eq!(
            String::from_utf8(json).unwrap(),
            r#"{"fileStates":[{"filename":"file0","md5sum":"md5sum-file0"}]}"#
        );
    }

    #[test]
    fn serialized_manifest_is_58_bytes_for_one_short_entry() {
        // The Scala spec pinned this size for the manifest it uploaded.
        let manifest = Manifest::new(vec![FileState::new("filename", "md5sum")]);
        assert_eq!(manifest.to_json_bytes().len(), 58);
    }

    #[test]
    fn parses_python_written_manifest_ignoring_unknown_fields() {
        let json = br#"{ "fileStates":[
            { "filename": "a.pdf", "md5sum": "m1", "extra": 1 },
            { "filename": "dir/b.pdf", "md5sum": "m2" } ], "other": true }"#;
        assert_eq!(
            Manifest::parse(json).unwrap(),
            Manifest::new(vec![
                FileState::new("a.pdf", "m1"),
                FileState::new("dir/b.pdf", "m2")
            ])
        );
    }

    #[test]
    fn parse_rejects_json_without_file_states() {
        assert!(Manifest::parse(b"{}").is_err());
    }

    #[test]
    fn diff_removes_one_occurrence_per_element() {
        // Duplicated names: removing one copy leaves the other, as List.diff does.
        let old = Manifest::new(vec![FileState::new("a", "1"), FileState::new("a", "1")]);
        let new = Manifest::new(vec![FileState::new("a", "1")]);
        assert_eq!(new.filenames_to_remove(&old), vec!["a".to_string()]);
        assert!(new.files_to_update(&old).is_empty());
    }
}
