//! Provider approvals (ADR 0040). This release calls no provider; the
//! composition root selects a review file for reproducible tests.

use std::io::Read;
use std::path::{Path, PathBuf};

use haydn_core::Result;
use haydn_core::coordinator::{ProviderReview, ports::ProviderApprovals};

/// No provider configured: there is no review state to observe.
pub struct Unconfigured;

impl ProviderApprovals for Unconfigured {
    fn review(&self, _: &Path) -> Result<Option<ProviderReview>> {
        Ok(None)
    }
}

/// A review state read from a JSON file, as a provider would report it.
pub struct ReviewFile(pub PathBuf);

const LIMIT: u64 = 1 << 20;

impl ProviderApprovals for ReviewFile {
    fn review(&self, _: &Path) -> Result<Option<ProviderReview>> {
        let mut text = String::new();
        std::fs::File::open(&self.0)?
            .take(LIMIT + 1)
            .read_to_string(&mut text)?;
        if text.len() as u64 > LIMIT {
            return Err("the review file exceeds 1 MiB".into());
        }
        Ok(Some(serde_json::from_str(&text)?))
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
        let review = ReviewFile(path.clone())
            .review(dir.path())
            .unwrap()
            .unwrap();
        assert_eq!((review.head.as_str(), review.approvals.len()), ("abc", 1));
        std::fs::write(&path, r#"{"change":"x","head":"abc","merged":true}"#).unwrap();
        assert!(ReviewFile(path).review(dir.path()).is_err());
        assert!(Unconfigured.review(dir.path()).unwrap().is_none());
    }
}
