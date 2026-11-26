//! A fake receipt signer: a keyed digest anyone holding the key can
//! recompute. It proves the signing port end to end and offers no
//! protection against a holder of the key; real key signing is external.

use haydn_core::Result;
use haydn_core::artifacts::digest;
use haydn_core::receipts::{Signature, Signer, SignerTrust, Standing};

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
}

/// The fake key is the whole trusted set: its own signatures are trusted and
/// any other value is invalid, since a keyed digest cannot tell a stranger's
/// key from a forgery.
impl SignerTrust for FakeSigner {
    fn describe(&self) -> String {
        format!("the fake key {}", self.identity())
    }

    fn check(&self, signature: &Signature, receipt_digest: &str) -> Result<Standing> {
        let genuine =
            signature.signer == self.identity() && signature.value == self.sign(receipt_digest)?;
        Ok(if genuine {
            Standing::Trusted {
                principal: self.identity(),
            }
        } else {
            Standing::Invalid
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_fake_key_is_trusted() {
        let signer = FakeSigner::new("k1");
        let signature = Signature {
            signer: signer.identity(),
            value: signer.sign("sha256:00").unwrap(),
        };
        let trusted = |signer: &FakeSigner, digest| signer.check(&signature, digest).unwrap();
        assert_eq!(
            trusted(&signer, "sha256:00"),
            Standing::Trusted {
                principal: signer.identity()
            }
        );
        assert_eq!(trusted(&signer, "sha256:01"), Standing::Invalid);
        assert_eq!(
            trusted(&FakeSigner::new("k2"), "sha256:00"),
            Standing::Invalid
        );
        assert!(signer.identity().starts_with("fake:"));
    }
}
