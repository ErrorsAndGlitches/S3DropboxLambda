//! Picks the zip location out of a classic S3 event notification.

use anyhow::{anyhow, Context, Result};
use percent_encoding::percent_decode_str;
use serde::Deserialize;

/// The parts of an S3 event notification the Lambda reads. Everything else in the event
/// (user identity, request parameters, ...) is ignored, so a missing optional field there
/// cannot make an otherwise valid event fail to parse.
#[derive(Debug, Clone, Deserialize)]
pub struct S3Event {
    #[serde(rename = "Records")]
    pub records: Vec<S3EventRecord>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct S3EventRecord {
    pub s3: S3Entity,
}

#[derive(Debug, Clone, Deserialize)]
pub struct S3Entity {
    pub bucket: S3Bucket,
    pub object: S3Object,
}

#[derive(Debug, Clone, Deserialize)]
pub struct S3Bucket {
    pub name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct S3Object {
    pub key: Option<String>,
}

/// The bucket and key of the **last** record, as the Scala handler did. S3 URL-encodes the
/// key in the event (spaces become `+`), so it is decoded before use.
pub fn zip_location(event: &S3Event) -> Result<(String, String)> {
    let record = event
        .records
        .last()
        .ok_or_else(|| anyhow!("the S3 event has no records"))?;
    let bucket = record
        .s3
        .bucket
        .name
        .clone()
        .ok_or_else(|| anyhow!("the S3 event record has no bucket name"))?;
    let raw_key = record
        .s3
        .object
        .key
        .as_deref()
        .ok_or_else(|| anyhow!("the S3 event record has no object key"))?;
    let key = percent_decode_str(&raw_key.replace('+', " "))
        .decode_utf8()
        .context("the S3 object key is not valid UTF-8")?
        .into_owned();
    Ok((bucket, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(records: &[(&str, &str)]) -> S3Event {
        let records: Vec<String> = records
            .iter()
            .map(|(bucket, key)| {
                format!(
                    r#"{{"eventVersion":"2.1","eventSource":"aws:s3","awsRegion":"us-west-2",
                    "eventTime":"2026-12-23T00:00:00.000Z","eventName":"ObjectCreated:Put",
                    "s3":{{"s3SchemaVersion":"1.0","configurationId":"c",
                    "bucket":{{"name":"{bucket}","arn":"arn:aws:s3:::{bucket}"}},
                    "object":{{"key":"{key}","size":10,"eTag":"e","sequencer":"s"}}}}}}"#
                )
            })
            .collect();
        serde_json::from_str(&format!(r#"{{"Records":[{}]}}"#, records.join(","))).unwrap()
    }

    #[test]
    fn reads_bucket_and_key() {
        assert_eq!(
            zip_location(&event(&[("b", "DossierLatexPdfs/dossier-latex-pdfs.zip")])).unwrap(),
            (
                "b".to_string(),
                "DossierLatexPdfs/dossier-latex-pdfs.zip".to_string()
            )
        );
    }

    #[test]
    fn uses_the_last_record() {
        assert_eq!(
            zip_location(&event(&[("first", "a.zip"), ("second", "b.zip")])).unwrap(),
            ("second".to_string(), "b.zip".to_string())
        );
    }

    #[test]
    fn decodes_the_url_encoded_key() {
        assert_eq!(
            zip_location(&event(&[("b", "my+dir/caf%C3%A9+1.zip")]))
                .unwrap()
                .1,
            "my dir/café 1.zip"
        );
    }

    #[test]
    fn parses_a_full_event_and_ignores_the_fields_it_does_not_use() {
        let json = r#"{"Records":[{"eventVersion":"2.1","eventSource":"aws:s3","awsRegion":"us-west-2",
            "eventTime":"2026-12-23T00:00:00.000Z","eventName":"ObjectCreated:Put",
            "userIdentity":{"principalId":"AWS:X"},"requestParameters":{"sourceIPAddress":"10.0.0.1"},
            "responseElements":{"x-amz-request-id":"r","x-amz-id-2":"i"},
            "s3":{"s3SchemaVersion":"1.0","configurationId":"c",
            "bucket":{"name":"out-bucket","ownerIdentity":{"principalId":"P"},"arn":"arn:aws:s3:::out-bucket"},
            "object":{"key":"DossierLatexPdfs/dossier-latex-pdfs.zip","size":1,"eTag":"e","sequencer":"s"}}}]}"#;
        let event: S3Event = serde_json::from_str(json).unwrap();
        assert_eq!(
            zip_location(&event).unwrap(),
            (
                "out-bucket".to_string(),
                "DossierLatexPdfs/dossier-latex-pdfs.zip".to_string()
            )
        );
    }

    #[test]
    fn no_records_is_an_error() {
        let empty: S3Event = serde_json::from_str(r#"{"Records":[]}"#).unwrap();
        assert!(zip_location(&empty).is_err());
    }
}
