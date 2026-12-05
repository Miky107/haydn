//! A review state read from a JSON file, for reproducible tests. The real
//! provider is in `github`.

use crate::pathfs;
use std::io::Read;
use std::path::{Path, PathBuf};

use haydn_core::coordinator::{
    ProviderError, ProviderFailure, ProviderReview, ports::ProviderApprovals,
};

/// A review state read from a JSON file, as a provider would report it.
pub struct ReviewFile(pub PathBuf);

const LIMIT: u64 = 1 << 20;

impl ReviewFile {
    fn read(&self) -> Result<ProviderReview, String> {
        let mut text = String::new();
        pathfs::open(&self.0)
            .map_err(|error| error.to_string())?
            .take(LIMIT + 1)
            .read_to_string(&mut text)
            .map_err(|error| error.to_string())?;
        if text.len() as u64 > LIMIT {
            return Err("the review file exceeds 1 MiB".into());
        }
        serde_json::from_str(&text).map_err(|error| error.to_string())
    }
}

impl ProviderApprovals for ReviewFile {
    fn review(&self, _: &Path) -> Result<ProviderReview, ProviderError> {
        self.read()
            .map_err(|detail| ProviderError::new(ProviderFailure::Malformed, detail))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_review_file_reads_back_as_the_provider_reported_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("review.json");
        std::fs::write(
            &path,
            r#"{"change":"owner/repo#12","head":"abc","reviewers":["ana"],
               "approvals":[{"reviewer":"ana","commit":"abc"}]}"#,
        )
        .unwrap();
        let review = ReviewFile(path.clone()).review(dir.path()).unwrap();
        assert_eq!((review.head.as_str(), review.approvals.len()), ("abc", 1));
        std::fs::write(&path, r#"{"change":"x","head":"abc","merged":true}"#).unwrap();
        let error = ReviewFile(path).review(dir.path()).unwrap_err();
        assert_eq!(error.reason, ProviderFailure::Malformed);
    }
}
