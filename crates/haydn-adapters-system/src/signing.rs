//! A fake receipt signer: a keyed digest anyone holding the key can
//! recompute. It proves the signing port end to end and offers no
//! protection against a holder of the key; real key signing is external.

use haydn_core::Result;
use haydn_core::artifacts::digest;
use haydn_core::receipts::{Signature, Signer};

pub struct FakeSigner {
    key: String,
}

impl FakeSigner {
    pub fn new(key: impl Into<String>) -> Self {
        Self { key: key.into() }
    }
}

impl Signer for FakeSigner {
    fn identity(&self) -> String {
        let fingerprint = digest(self.key.as_bytes());
        let hex = fingerprint.trim_start_matches("sha256:");
        format!("fake:{}", &hex[..16])
    }

    fn sign(&self, receipt_digest: &str) -> Result<String> {
        Ok(digest(
            format!("fake:{}:{receipt_digest}", self.key).as_bytes(),
        ))
    }

    fn verify(&self, signature: &Signature, receipt_digest: &str) -> Result<bool> {
        Ok(signature.signer == self.identity() && signature.value == self.sign(receipt_digest)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_key_verifies() {
        let signer = FakeSigner::new("k1");
        let signature = Signature {
            signer: signer.identity(),
            value: signer.sign("sha256:00").unwrap(),
        };
        assert!(signer.verify(&signature, "sha256:00").unwrap());
        assert!(!signer.verify(&signature, "sha256:01").unwrap());
        assert!(
            !FakeSigner::new("k2")
                .verify(&signature, "sha256:00")
                .unwrap()
        );
        assert!(signer.identity().starts_with("fake:"));
    }
}
