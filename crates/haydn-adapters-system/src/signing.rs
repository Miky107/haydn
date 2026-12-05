//! Receipt signing adapters.
//!
//! `SshSigner` and `AllowedSigners` sign and check receipts with the
//! operator's own `ssh-keygen -Y` (OpenSSH signatures): the private key
//! stays in its file or in `ssh-agent`, and a verifier needs only the
//! signers' public keys in an allowed-signers file. `FakeSigner` is a keyed
//! digest anyone holding the key can recompute; it proves the signing port
//! end to end and protects nothing, so only tests use it.

use crate::pathfs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use haydn_core::Result;
use haydn_core::artifacts::digest;
use haydn_core::receipts::{Signature, Signer, SignerTrust, Standing};

use crate::process::{self, Capture};

/// The SSH signature namespace that binds a signature to Haydn receipts, so
/// a signature made for another purpose cannot pass as a receipt signature.
pub const NAMESPACE: &str = "haydn.receipt";

const ARMOR: &str = "-----BEGIN SSH SIGNATURE-----";
const PREFIX: &str = "ssh:";
const TIMEOUT: Duration = Duration::from_secs(60);
const OUTPUT_LIMIT: usize = 64 * 1024;

/// `ssh-keygen`, run so that it never prompts: a passphrase-protected key
/// that `ssh-agent` does not hold fails instead of waiting on a terminal.
#[derive(Debug, Clone)]
struct Keygen {
    binary: PathBuf,
}

impl Keygen {
    fn command(&self) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .env("SSH_ASKPASS", "false")
            .env("SSH_ASKPASS_REQUIRE", "force");
        command
    }

    /// Run `command` with `stdin` as its input file, when there is one.
    fn run(&self, command: Command, stdin: Option<&Path>) -> Result<Capture> {
        let input = match stdin {
            Some(path) => Stdio::from(pathfs::open(path)?),
            None => Stdio::null(),
        };
        let capture =
            process::capture_with_input(command, input, TIMEOUT, OUTPUT_LIMIT, OUTPUT_LIMIT)
                .map_err(|error| format!("cannot run {}: {error}", self.binary.display()))?;
        if capture.timed_out {
            return Err(format!(
                "{} did not finish within {} seconds",
                self.binary.display(),
                TIMEOUT.as_secs()
            )
            .into());
        }
        Ok(capture)
    }

    /// The `SHA256:` fingerprint of the public key that `key` names.
    fn fingerprint(&self, key: &Path) -> Result<String> {
        let mut command = self.command();
        command.args(["-l", "-E", "sha256", "-f"]).arg(key);
        let capture = self.run(command, None)?;
        if capture.exit_code != Some(0) {
            return Err(format!(
                "cannot read the key {}: {}",
                key.display(),
                detail(&capture)
            )
            .into());
        }
        capture
            .stdout
            .text()
            .split_whitespace()
            .nth(1)
            .filter(|fingerprint| fingerprint.starts_with("SHA256:"))
            .map(str::to_owned)
            .ok_or_else(|| format!("cannot read a fingerprint of {}", key.display()).into())
    }
}

/// What the command said on stderr, or how it ended.
fn detail(capture: &Capture) -> String {
    let text = capture.stderr.text();
    let text = text.trim();
    if text.is_empty() {
        format!("exit status {:?}", capture.exit_code)
    } else {
        text.lines().last().unwrap_or(text).to_owned()
    }
}

/// Signs receipt digests with an SSH key through `ssh-keygen -Y sign`.
///
/// The key is a private key file, or the `.pub` file of a key that
/// `ssh-agent` holds. Only the signature leaves `ssh-keygen`: the receipt
/// carries the public fingerprint and the signature, never key material.
#[derive(Debug, Clone)]
pub struct SshSigner {
    keygen: Keygen,
    key: PathBuf,
    identity: String,
}

impl SshSigner {
    /// Read the fingerprint of `key`, so an unreadable key fails before any receipt is built.
    pub fn new(key: impl Into<PathBuf>) -> Result<Self> {
        Self::with_binary("ssh-keygen", key)
    }

    pub fn with_binary(binary: impl Into<PathBuf>, key: impl Into<PathBuf>) -> Result<Self> {
        let keygen = Keygen {
            binary: binary.into(),
        };
        let key = key.into();
        let identity = format!("{PREFIX}{}", keygen.fingerprint(&key)?);
        Ok(Self {
            keygen,
            key,
            identity,
        })
    }
}

impl Signer for SshSigner {
    fn identity(&self) -> String {
        self.identity.clone()
    }

    fn sign(&self, receipt_digest: &str) -> Result<String> {
        let scratch = tempfile::tempdir()?;
        let data = scratch.path().join("digest");
        pathfs::write(&data, receipt_digest)?;
        let mut command = self.keygen.command();
        command
            .args(["-Y", "sign", "-n", NAMESPACE, "-f"])
            .arg(&self.key);
        let capture = self.keygen.run(command, Some(&data))?;
        let signature = capture.stdout.text();
        if capture.exit_code != Some(0) || !signature.starts_with(ARMOR) {
            let reason = detail(&capture);
            let hint = if reason.contains("passphrase") {
                "; a passphrase-protected key must be loaded in ssh-agent and named by its .pub file"
            } else {
                ""
            };
            return Err(format!(
                "cannot sign with the key {}: {reason}{hint}",
                self.key.display()
            )
            .into());
        }
        Ok(signature)
    }
}

/// Trusts the keys listed in an OpenSSH allowed-signers file.
///
/// A signature is trusted when `ssh-keygen -Y verify` accepts it for a
/// principal the file lists in the receipt namespace; it is untrusted when
/// it is genuine but no listed principal holds its key.
#[derive(Debug, Clone)]
pub struct AllowedSigners {
    keygen: Keygen,
    file: PathBuf,
}

impl AllowedSigners {
    pub fn new(file: impl Into<PathBuf>) -> Self {
        Self::with_binary("ssh-keygen", file)
    }

    pub fn with_binary(binary: impl Into<PathBuf>, file: impl Into<PathBuf>) -> Self {
        Self {
            keygen: Keygen {
                binary: binary.into(),
            },
            file: file.into(),
        }
    }
}

impl SignerTrust for AllowedSigners {
    fn describe(&self) -> String {
        format!("the allowed signers in {}", self.file.display())
    }

    fn check(&self, signature: &Signature, receipt_digest: &str) -> Result<Standing> {
        pathfs::open(&self.file).map_err(|error| {
            format!(
                "cannot read the allowed signers file {}: {error}",
                self.file.display()
            )
        })?;
        let scratch = tempfile::tempdir()?;
        let data = scratch.path().join("digest");
        let signed = scratch.path().join("signature");
        pathfs::write(&data, receipt_digest)?;
        pathfs::write(&signed, &signature.value)?;

        // Is it a genuine signature over the digest, and by which key?
        let mut command = self.keygen.command();
        command
            .args(["-Y", "check-novalidate", "-n", NAMESPACE, "-s"])
            .arg(&signed);
        let genuine = self.keygen.run(command, Some(&data))?;
        if genuine.exit_code != Some(0) {
            return Ok(Standing::Invalid);
        }
        // The receipt's signer label is only as good as the key behind the signature.
        let report = genuine.stdout.text();
        let fingerprint = report
            .split_whitespace()
            .last()
            .filter(|fingerprint| fingerprint.starts_with("SHA256:"))
            .ok_or("cannot read the signing key from the ssh-keygen report")?;
        if signature.signer != format!("{PREFIX}{fingerprint}") {
            return Ok(Standing::Invalid);
        }

        // Does a trusted principal hold that key?
        let mut command = self.keygen.command();
        command
            .args(["-Y", "find-principals", "-f"])
            .arg(&self.file)
            .arg("-s")
            .arg(&signed);
        let found = self.keygen.run(command, None)?;
        if found.exit_code != Some(0) {
            return Ok(Standing::Untrusted);
        }
        for principal in found
            .stdout
            .text()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            let mut command = self.keygen.command();
            command
                .args(["-Y", "verify", "-n", NAMESPACE, "-f"])
                .arg(&self.file)
                .arg("-I")
                .arg(principal)
                .arg("-s")
                .arg(&signed);
            if self.keygen.run(command, Some(&data))?.exit_code == Some(0) {
                return Ok(Standing::Trusted {
                    principal: principal.to_owned(),
                });
            }
        }
        Ok(Standing::Untrusted)
    }
}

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
    use std::fs::{self, File};
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;

    const DIGEST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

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

    /// Generate an unprotected ed25519 key pair `name` and `name.pub` in `dir`.
    fn generate(dir: &Path, name: &str) -> PathBuf {
        let key = dir.join(name);
        let status = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", name, "-f"])
            .arg(&key)
            .status()
            .expect("these tests need ssh-keygen");
        assert!(status.success());
        key
    }

    /// An allowed-signers file listing `entries` as `(principal, key, options)`.
    fn allow(dir: &Path, entries: &[(&str, &Path, &str)]) -> PathBuf {
        let mut text = String::new();
        for (principal, key, options) in entries {
            let public = fs::read_to_string(key.with_extension("pub")).unwrap();
            let mut fields = public.split_whitespace();
            let (kind, material) = (fields.next().unwrap(), fields.next().unwrap());
            let options = if options.is_empty() {
                String::new()
            } else {
                format!("{options} ")
            };
            text.push_str(&format!("{principal} {options}{kind} {material}\n"));
        }
        let file = dir.join("allowed_signers");
        fs::write(&file, text).unwrap();
        file
    }

    fn signed(key: &Path, digest: &str) -> Signature {
        let signer = SshSigner::new(key).unwrap();
        Signature {
            signer: signer.identity(),
            value: signer.sign(digest).unwrap(),
        }
    }

    fn keys() -> (TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let alice = generate(dir.path(), "alice");
        let mallory = generate(dir.path(), "mallory");
        (dir, alice, mallory)
    }

    #[test]
    fn a_key_in_a_temp_dir_signs_and_its_allowed_signer_is_trusted() {
        let (dir, alice, _) = keys();
        let signature = signed(&alice, DIGEST);
        assert!(signature.signer.starts_with("ssh:SHA256:"));
        assert!(signature.value.starts_with(ARMOR));
        // The receipt carries the signature and the public fingerprint, no key material.
        assert!(!signature.value.contains("PRIVATE"));
        let trust = AllowedSigners::new(allow(dir.path(), &[("alice@example.com", &alice, "")]));
        assert_eq!(
            trust.check(&signature, DIGEST).unwrap(),
            Standing::Trusted {
                principal: "alice@example.com".into()
            }
        );
    }

    #[test]
    fn a_genuine_signature_by_an_unlisted_key_is_untrusted() {
        let (dir, alice, mallory) = keys();
        let trust = AllowedSigners::new(allow(dir.path(), &[("alice@example.com", &alice, "")]));
        let signature = signed(&mallory, DIGEST);
        assert_eq!(
            trust.check(&signature, DIGEST).unwrap(),
            Standing::Untrusted
        );
        // A trusted set that lists nobody trusts nobody.
        let empty = AllowedSigners::new(allow(dir.path(), &[]));
        assert_eq!(
            empty.check(&signature, DIGEST).unwrap(),
            Standing::Untrusted
        );
    }

    #[test]
    fn a_signature_over_another_digest_is_invalid() {
        let (dir, alice, _) = keys();
        let trust = AllowedSigners::new(allow(dir.path(), &[("alice@example.com", &alice, "")]));
        let signature = signed(&alice, DIGEST);
        let other = DIGEST.replace('0', "1");
        assert_eq!(trust.check(&signature, &other).unwrap(), Standing::Invalid);
        let garbage = Signature {
            signer: signature.signer.clone(),
            value: "not a signature".into(),
        };
        assert_eq!(trust.check(&garbage, DIGEST).unwrap(), Standing::Invalid);
    }

    #[test]
    fn the_signer_label_must_name_the_key_that_signed() {
        let (dir, alice, mallory) = keys();
        let trust = AllowedSigners::new(allow(
            dir.path(),
            &[
                ("alice@example.com", &alice, ""),
                ("mallory@example.com", &mallory, ""),
            ],
        ));
        let mut signature = signed(&mallory, DIGEST);
        signature.signer = SshSigner::new(&alice).unwrap().identity();
        assert_eq!(trust.check(&signature, DIGEST).unwrap(), Standing::Invalid);
    }

    #[test]
    fn a_signature_is_bound_to_the_receipt_namespace() {
        let (dir, alice, _) = keys();
        let trust = AllowedSigners::new(allow(dir.path(), &[("alice@example.com", &alice, "")]));
        // The same key signing the same bytes for another purpose is not a receipt signature.
        let data = dir.path().join("data");
        fs::write(&data, DIGEST).unwrap();
        let other = Command::new("ssh-keygen")
            .args(["-Y", "sign", "-n", "other.purpose", "-f"])
            .arg(&alice)
            .stdin(File::open(&data).unwrap())
            .output()
            .unwrap();
        assert!(other.status.success());
        let signature = Signature {
            signer: SshSigner::new(&alice).unwrap().identity(),
            value: String::from_utf8(other.stdout).unwrap(),
        };
        assert_eq!(trust.check(&signature, DIGEST).unwrap(), Standing::Invalid);
        // An allowed-signers entry limited to another namespace does not trust receipts.
        let limited = AllowedSigners::new(allow(
            dir.path(),
            &[("alice@example.com", &alice, "namespaces=\"other.purpose\"")],
        ));
        assert_eq!(
            limited.check(&signed(&alice, DIGEST), DIGEST).unwrap(),
            Standing::Untrusted
        );
    }

    #[test]
    fn a_missing_key_file_or_trust_file_or_program_is_an_error() {
        let (dir, alice, _) = keys();
        let missing = dir.path().join("missing");
        assert!(SshSigner::new(&missing).is_err());
        let signature = signed(&alice, DIGEST);
        let error = AllowedSigners::new(&missing)
            .check(&signature, DIGEST)
            .unwrap_err();
        assert!(
            error.to_string().contains("allowed signers file"),
            "{error}"
        );
        let error = SshSigner::with_binary(dir.path().join("no-ssh-keygen"), &alice).unwrap_err();
        assert!(error.to_string().contains("cannot run"), "{error}");
        let trust = AllowedSigners::with_binary(
            dir.path().join("no-ssh-keygen"),
            allow(dir.path(), &[("alice@example.com", &alice, "")]),
        );
        assert!(trust.check(&signature, DIGEST).is_err());
    }

    #[test]
    fn a_passphrase_protected_key_fails_without_prompting() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("locked");
        let status = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "secret", "-f"])
            .arg(&key)
            .status()
            .unwrap();
        assert!(status.success());
        // The fingerprint needs no passphrase; signing does, and no agent holds the key.
        let signer = SshSigner::new(&key).unwrap();
        let error = signer.sign(DIGEST).unwrap_err().to_string();
        assert!(error.contains("ssh-agent"), "{error}");
    }
}
