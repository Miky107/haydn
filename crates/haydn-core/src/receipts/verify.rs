//! Independent receipt verification: the document alone, a signer when one
//! is expected, and the verifier's own clone of the repository.

use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Body, Document, FORMAT, SignerTrust, Standing, VERSION, body_digest};
use crate::artifacts::digest;
use crate::isolation::Isolation;
use crate::repository::{RepositoryProvider, RepositoryView, TreeEntry};

/// How far a receipt can be trusted, ordered from best to worst.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Every check passed and the candidate is the current tree.
    Valid,
    /// The receipt is intact, but the candidate is no longer the HEAD tree or the index.
    StaleSubject,
    /// A check could not run: the format is unknown, or the repository lacks a cited tree.
    Unverifiable,
    /// The signature is genuine, but its key is not among the trusted signers.
    UntrustedSigner,
    /// The signature does not verify over the receipt's digest.
    InvalidSignature,
    /// The receipt does not match its own digests.
    Tampered,
}

/// What the verifier made of the receipt's signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignatureStatus {
    /// The receipt carries no signature.
    Unsigned,
    /// The receipt is signed, but the signature was not checked.
    Unchecked,
    /// The signature verifies and a trusted signer holds its key.
    Trusted,
    /// The signature verifies, but no trusted signer holds its key.
    Untrusted,
    /// The signature does not verify over the receipt's digest.
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Reason {
    /// The verdict this finding alone implies.
    pub verdict: Verdict,
    pub detail: String,
}

/// The `receipt verify` output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct VerifyReport {
    pub schema_version: u32,
    /// The worst verdict among the reasons, `valid` when there are none.
    pub verdict: Verdict,
    pub reasons: Vec<Reason>,
    /// The digest the receipt claims, when it could be read.
    pub digest: Option<String>,
    /// `verification` or `delivery`, when the receipt could be read.
    pub kind: Option<String>,
    pub run_id: Option<String>,
    /// The signer the receipt names, when it is signed.
    pub signer: Option<String>,
    pub signature: SignatureStatus,
    /// The trusted principal that holds the signing key, when the
    /// signature is trusted.
    pub principal: Option<String>,
    /// The weakest isolation among the receipt's attempts; absent when an
    /// attempt records none.
    #[serde(default)]
    pub isolation: Option<Isolation>,
}

/// The fields every receipt version carries, read before the typed body.
#[derive(Deserialize)]
struct Header {
    format: Option<String>,
    schema_version: Option<u32>,
}

/// What the verifier is given to judge the signature with.
#[derive(Clone, Copy)]
pub enum Trust<'a> {
    /// No trusted signers: a signature is reported but not checked.
    None,
    /// Check a signature when the receipt has one; an unsigned receipt
    /// passes and reports `unsigned`.
    Check(&'a dyn SignerTrust),
    /// Check the signature and fail a receipt that has none.
    Require(&'a dyn SignerTrust),
}

/// Verify a receipt against the repository at `repository`.
pub fn verify(
    bytes: &[u8],
    repositories: &dyn RepositoryProvider,
    repository: &Path,
    trust: Trust<'_>,
) -> VerifyReport {
    let mut report = VerifyReport {
        schema_version: VERSION,
        verdict: Verdict::Valid,
        reasons: Vec::new(),
        digest: None,
        kind: None,
        run_id: None,
        signer: None,
        signature: SignatureStatus::Unsigned,
        principal: None,
        isolation: None,
    };
    if let Some(document) = read(bytes, &mut report) {
        report.digest = Some(document.digest.clone());
        report.kind = Some(
            match document.body {
                Body::Verification { .. } => "verification",
                Body::Delivery { .. } => "delivery",
            }
            .to_owned(),
        );
        report.run_id = Some(document.body.run().run_id.clone());
        report.signer = document
            .signature
            .as_ref()
            .map(|signature| signature.signer.clone());
        report.isolation = isolation(&document, &mut report);
        if integrity(&document, trust, &mut report) {
            subject(&document, repositories, repository, &mut report);
        }
    }
    report.verdict = report
        .reasons
        .iter()
        .map(|reason| reason.verdict)
        .max()
        .unwrap_or(Verdict::Valid);
    report
}

fn note(report: &mut VerifyReport, verdict: Verdict, detail: impl Into<String>) {
    report.reasons.push(Reason {
        verdict,
        detail: detail.into(),
    });
}

fn read(bytes: &[u8], report: &mut VerifyReport) -> Option<Document> {
    let header: Header = match serde_json::from_slice(bytes) {
        Ok(header) => header,
        Err(error) => {
            note(
                report,
                Verdict::Unverifiable,
                format!("not a JSON receipt: {error}"),
            );
            return None;
        }
    };
    if header.format.as_deref() != Some(FORMAT) || header.schema_version != Some(VERSION) {
        note(
            report,
            Verdict::Unverifiable,
            format!(
                "unsupported receipt format {:?} version {:?}; this verifier reads {FORMAT} version {VERSION}",
                header.format, header.schema_version
            ),
        );
        return None;
    }
    match serde_json::from_slice(bytes) {
        Ok(document) => Some(document),
        Err(error) => {
            note(
                report,
                Verdict::Tampered,
                format!("the receipt does not match its schema: {error}"),
            );
            None
        }
    }
}

/// The weakest recorded isolation. An attempt without one is noted, not
/// held against the receipt: older receipts did not record it.
fn isolation(document: &Document, report: &mut VerifyReport) -> Option<Isolation> {
    let mut weakest = Some(Isolation::Container);
    for attempt in document.body.attempts() {
        match attempt.isolation {
            None => note(
                report,
                Verdict::Valid,
                format!("attempt {} records no isolation", attempt.attempt_id),
            ),
            Some(Isolation::Container) if attempt.runner.image.is_none() => note(
                report,
                Verdict::Tampered,
                format!(
                    "attempt {} claims container isolation but its runner names no image",
                    attempt.attempt_id
                ),
            ),
            Some(_) => {}
        }
        if let Some(limits) = &attempt.limits {
            let within = crate::isolation::Resources {
                memory_mib: Some(limits.memory_mib),
                processes: Some(limits.processes),
                tmp_mib: Some(limits.tmp_mib),
                work_mib: limits.work_mib,
                timeout_seconds: limits.timeout_seconds,
                network: Some(limits.network),
                hang_seconds: limits.hang_seconds,
                hang_milli_cpu: limits.hang_milli_cpu,
            }
            .validate()
            .is_ok();
            if attempt.isolation != Some(Isolation::Container) || !within {
                note(
                    report,
                    Verdict::Tampered,
                    format!(
                        "attempt {} records container limits no container could apply",
                        attempt.attempt_id
                    ),
                );
            }
        }
        if let Some(enforcement) = &attempt.enforcement
            && (attempt.isolation != Some(Isolation::Process) || !enforcement.is_consistent())
        {
            note(
                report,
                Verdict::Tampered,
                format!(
                    "attempt {} records host-process controls no host process reported",
                    attempt.attempt_id
                ),
            );
        }
        weakest = weakest.min(attempt.isolation);
    }
    weakest.filter(|_| !document.body.attempts().is_empty())
}

/// Check the document against itself and its signature; false when it is
/// tampered or its signature is invalid.
fn integrity(document: &Document, trust: Trust<'_>, report: &mut VerifyReport) -> bool {
    let before = report.reasons.len();
    match body_digest(&document.format, document.schema_version, &document.body) {
        Ok(computed) if computed == document.digest => {}
        Ok(computed) => note(
            report,
            Verdict::Tampered,
            format!(
                "the body digest is {computed}, not the {} the receipt claims",
                document.digest
            ),
        ),
        Err(error) => note(
            report,
            Verdict::Tampered,
            format!("the body has no canonical form: {error}"),
        ),
    }
    for attempt in document.body.attempts() {
        for output in &attempt.outputs {
            let computed = digest(output.text.as_bytes());
            if computed != output.digest {
                note(
                    report,
                    Verdict::Tampered,
                    format!(
                        "attempt {} {:?} output digests to {computed}, not {}",
                        attempt.attempt_id, output.stream, output.digest
                    ),
                );
            }
        }
    }
    if let Body::Delivery {
        delivery, attempts, ..
    } = &document.body
    {
        for cited in &delivery.verifier_attempts {
            match attempts
                .iter()
                .find(|attempt| attempt.attempt_id == cited.attempt_id)
            {
                None => note(
                    report,
                    Verdict::Tampered,
                    format!(
                        "the delivery cites attempt {} for {}, which the receipt omits",
                        cited.attempt_id, cited.verifier
                    ),
                ),
                Some(attempt) if attempt.candidate_tree != delivery.candidate_tree => note(
                    report,
                    Verdict::Tampered,
                    format!(
                        "attempt {} verified {}, not the delivered tree {}",
                        attempt.attempt_id, attempt.candidate_tree, delivery.candidate_tree
                    ),
                ),
                Some(_) => {}
            }
        }
    }
    signature(document, trust, report);
    !report.reasons[before..]
        .iter()
        .any(|reason| reason.verdict >= Verdict::InvalidSignature)
}

/// Judge the signature against the trusted signers, when there are any.
fn signature(document: &Document, trust: Trust<'_>, report: &mut VerifyReport) {
    let Some(signature) = &document.signature else {
        if let Trust::Require(trusted) = trust {
            note(
                report,
                Verdict::Unverifiable,
                format!(
                    "a signature trusted by {} was expected, but the receipt is unsigned",
                    trusted.describe()
                ),
            );
        }
        return;
    };
    report.signature = SignatureStatus::Unchecked;
    let (Trust::Check(trusted) | Trust::Require(trusted)) = trust else {
        note(
            report,
            Verdict::Valid,
            format!(
                "signature by {} not checked: no trusted signers were given",
                signature.signer
            ),
        );
        return;
    };
    match trusted.check(signature, &document.digest) {
        Ok(Standing::Trusted { principal }) => {
            report.signature = SignatureStatus::Trusted;
            report.principal = Some(principal);
        }
        Ok(Standing::Untrusted) => {
            report.signature = SignatureStatus::Untrusted;
            note(
                report,
                Verdict::UntrustedSigner,
                format!(
                    "the signature by {} is genuine, but {} does not trust that key",
                    signature.signer,
                    trusted.describe()
                ),
            );
        }
        Ok(Standing::Invalid) => {
            report.signature = SignatureStatus::Invalid;
            note(
                report,
                Verdict::InvalidSignature,
                format!(
                    "the signature by {} does not verify over the receipt digest",
                    signature.signer
                ),
            );
        }
        Err(error) => note(
            report,
            Verdict::Unverifiable,
            format!("the signature could not be checked: {error}"),
        ),
    }
}

/// Check that the cited trees exist and that the candidate is still current.
fn subject(
    document: &Document,
    repositories: &dyn RepositoryProvider,
    path: &Path,
    report: &mut VerifyReport,
) {
    let repository = match repositories.open(path) {
        Ok(repository) => repository,
        Err(error) => {
            note(
                report,
                Verdict::Unverifiable,
                format!("cannot open the repository at {}: {error}", path.display()),
            );
            return;
        }
    };
    let mut trees: Vec<(&str, &str)> = Vec::new();
    if let Body::Delivery { delivery, .. } = &document.body {
        trees.push(("delivered candidate", &delivery.candidate_tree));
        trees.push(("delivery base", &delivery.base_tree));
        trees.push(("delivery policy", &delivery.policy_tree));
    }
    for attempt in document.body.attempts() {
        trees.push(("candidate", &attempt.candidate_tree));
        trees.push(("base", &attempt.base_tree));
        trees.push(("policy", &attempt.policy_tree));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut missing = false;
    for (role, tree) in trees {
        if !seen.insert(tree) {
            continue;
        }
        match repository.tree(tree) {
            Ok(found) if found == tree => {}
            _ => {
                missing = true;
                note(
                    report,
                    Verdict::Unverifiable,
                    format!("the repository has no {role} tree {tree}"),
                );
            }
        }
    }
    if missing {
        return;
    }
    let candidate = document.body.candidate_tree();
    if current(repository.as_ref(), candidate) {
        return;
    }
    note(
        report,
        Verdict::StaleSubject,
        format!("the candidate tree {candidate} is neither the HEAD tree nor the index"),
    );
}

/// Whether `candidate` is the HEAD tree or exactly what the index stages.
fn current(repository: &dyn RepositoryView, candidate: &str) -> bool {
    if repository.tree("HEAD").is_ok_and(|head| head == candidate) {
        return true;
    }
    let Ok(staged) = repository.staged() else {
        return false;
    };
    if !staged.unresolved.is_empty() {
        return false;
    }
    let Ok(expected) = repository.entries(candidate) else {
        return false;
    };
    sorted(staged.entries) == sorted(expected)
}

fn sorted(entries: Vec<TreeEntry>) -> Vec<(String, crate::repository::EntryKind, String)> {
    let mut entries: Vec<_> = entries
        .into_iter()
        .map(|entry| (entry.path, entry.kind, entry.object))
        .collect();
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    entries
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::tests::{attempt, run, verification};
    use super::super::{CitedAttempt, DeliverySection, Signature, Signer};
    use super::*;
    use crate::Result;
    use crate::isolation::{Control, ControlKind, Enforcement, Limits};
    use crate::repository::{Change, EntryKind, Listing};

    const CANDIDATE: &str = "cccccccccccccccccccccccccccccccccccccccc";
    const BASE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    /// A repository holding `trees`, whose HEAD is `head` and whose index stages `staged`.
    struct Repository {
        trees: Vec<&'static str>,
        head: &'static str,
        staged: &'static str,
    }

    impl crate::repository::SnapshotReader for Repository {
        fn text_sources(&self, _: &str, _: &[&str]) -> Result<Vec<(String, Option<String>)>> {
            unimplemented!()
        }
    }

    impl RepositoryView for Repository {
        fn root(&self) -> &Path {
            Path::new("/clone")
        }
        fn tree(&self, reference: &str) -> Result<String> {
            let reference = if reference == "HEAD" {
                self.head
            } else {
                reference
            };
            if self.trees.contains(&reference) {
                Ok(reference.into())
            } else {
                Err("unknown tree".into())
            }
        }
        fn entries(&self, tree: &str) -> Result<Vec<TreeEntry>> {
            Ok(vec![TreeEntry {
                path: "src/lib.rs".into(),
                kind: EntryKind::File,
                object: tree.into(),
            }])
        }
        fn staged(&self) -> Result<Listing> {
            Ok(Listing {
                entries: self.entries(self.staged)?,
                unresolved: Vec::new(),
            })
        }
        fn blob(&self, _: &str, _: usize) -> Result<Vec<u8>> {
            unimplemented!()
        }
        fn check_ref_name(&self, _: &str) -> Result<()> {
            unimplemented!()
        }
        fn changes(&self, _: &str, _: &str) -> Result<Vec<Change>> {
            unimplemented!()
        }
        fn materialize(&self, _: &str, _: &Path) -> Result<()> {
            unimplemented!()
        }
    }

    struct Clone(Option<(&'static str, &'static str)>);

    impl RepositoryProvider for Clone {
        fn open(&self, _: &Path) -> Result<Box<dyn RepositoryView>> {
            let (head, staged) = self.0.ok_or("not a repository")?;
            Ok(Box::new(Repository {
                trees: vec![CANDIDATE, BASE, "dddddddddddddddddddddddddddddddddddddddd"],
                head,
                staged,
            }))
        }
    }

    /// Signs with a key named by its string; anyone can recompute it.
    struct Key(&'static str);

    impl Signer for Key {
        fn identity(&self) -> String {
            format!("test:{}", self.0)
        }
        fn sign(&self, digest: &str) -> Result<String> {
            Ok(format!("{}:{digest}", self.0))
        }
    }

    /// Trusts the keys it names; a signature by any other key is genuine
    /// but untrusted, and one that does not match its digest is invalid.
    struct Trusted(&'static [&'static str]);

    impl SignerTrust for Trusted {
        fn describe(&self) -> String {
            "the test keys".into()
        }
        fn check(&self, signature: &Signature, digest: &str) -> Result<Standing> {
            let key = signature.signer.trim_start_matches("test:");
            if signature.value != format!("{key}:{digest}") {
                return Ok(Standing::Invalid);
            }
            Ok(if self.0.contains(&key) {
                Standing::Trusted {
                    principal: format!("{key}@example"),
                }
            } else {
                Standing::Untrusted
            })
        }
    }

    /// A trust set whose check cannot run.
    struct Broken;

    impl SignerTrust for Broken {
        fn describe(&self) -> String {
            "a broken set".into()
        }
        fn check(&self, _: &Signature, _: &str) -> Result<Standing> {
            Err("ssh-keygen is not installed".into())
        }
    }

    fn check(bytes: &[u8], clone: Clone, trust: Option<&dyn SignerTrust>) -> VerifyReport {
        let trust = trust.map_or(Trust::None, Trust::Check);
        verify(bytes, &clone, &PathBuf::from("/clone"), trust)
    }

    fn require(bytes: &[u8], clone: Clone, trust: &dyn SignerTrust) -> VerifyReport {
        verify(
            bytes,
            &clone,
            &PathBuf::from("/clone"),
            Trust::Require(trust),
        )
    }

    fn current() -> Clone {
        Clone(Some((CANDIDATE, CANDIDATE)))
    }

    fn bytes(document: &Document) -> Vec<u8> {
        document.to_canonical().unwrap()
    }

    #[test]
    fn an_intact_receipt_for_the_current_tree_is_valid() {
        let report = check(&bytes(&verification(CANDIDATE)), current(), None);
        assert_eq!(report.verdict, Verdict::Valid, "{:?}", report.reasons);
        assert_eq!(report.kind.as_deref(), Some("verification"));
        assert_eq!(report.run_id.as_deref(), Some("run"));
        assert_eq!(report.isolation, Some(Isolation::Container));
        // A staged candidate is current even when HEAD has moved.
        let staged = Clone(Some((
            "dddddddddddddddddddddddddddddddddddddddd",
            CANDIDATE,
        )));
        let report = check(&bytes(&verification(CANDIDATE)), staged, None);
        assert_eq!(report.verdict, Verdict::Valid, "{:?}", report.reasons);
    }

    #[test]
    fn a_candidate_that_is_no_longer_current_is_stale() {
        let moved = "dddddddddddddddddddddddddddddddddddddddd";
        let report = check(
            &bytes(&verification(CANDIDATE)),
            Clone(Some((moved, moved))),
            None,
        );
        assert_eq!(report.verdict, Verdict::StaleSubject);
    }

    #[test]
    fn edits_to_the_body_or_outputs_are_tampering() {
        let mut document = verification(CANDIDATE);
        document.body = match document.body {
            Body::Verification { run, mut attempt } => {
                attempt.exit_code = Some(1);
                Body::Verification { run, attempt }
            }
            body @ Body::Delivery { .. } => body,
        };
        let report = check(&bytes(&document), current(), None);
        assert_eq!(report.verdict, Verdict::Tampered);

        let text = String::from_utf8(bytes(&verification(CANDIDATE))).unwrap();
        let edited = text.replace(r#""text":"ok\n""#, r#""text":"ko\n""#);
        assert_ne!(edited, text);
        let report = check(edited.as_bytes(), current(), None);
        assert_eq!(report.verdict, Verdict::Tampered);
        assert!(report.reasons.iter().any(|r| r.detail.contains("output")));

        let unknown = text.replacen('{', r#"{"extra":1,"#, 1);
        assert_eq!(
            check(unknown.as_bytes(), current(), None).verdict,
            Verdict::Tampered
        );
    }

    #[test]
    fn unreadable_receipts_and_missing_trees_are_unverifiable() {
        for text in ["not json", r#"{"format":"other","schema_version":1}"#] {
            let report = check(text.as_bytes(), current(), None);
            assert_eq!(report.verdict, Verdict::Unverifiable, "{text}");
        }
        let receipt = bytes(&verification(CANDIDATE));
        assert_eq!(
            check(&receipt, Clone(None), None).verdict,
            Verdict::Unverifiable
        );
        let foreign = bytes(&verification("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"));
        let report = check(&foreign, current(), None);
        assert_eq!(report.verdict, Verdict::Unverifiable);
        assert!(report.reasons[0].detail.contains("candidate"));
    }

    #[test]
    fn isolation_is_reported_and_checked_against_the_runner() {
        let seal = |isolation, image: Option<&str>| {
            let mut section = attempt("a1", CANDIDATE);
            section.isolation = isolation;
            section.runner.image = image.map(str::to_owned);
            Document::seal(
                Body::Verification {
                    run: run(),
                    attempt: Box::new(section),
                },
                None,
            )
            .unwrap()
        };
        let process = check(
            &bytes(&seal(Some(Isolation::Process), None)),
            current(),
            None,
        );
        assert_eq!(process.verdict, Verdict::Valid, "{:?}", process.reasons);
        assert_eq!(process.isolation, Some(Isolation::Process));
        // An older receipt without the field still verifies, with a note.
        let older = seal(None, Some("sha256:00"));
        let text = String::from_utf8(bytes(&older)).unwrap();
        assert!(!text.contains("isolation"));
        let report = check(text.as_bytes(), current(), None);
        assert_eq!(report.verdict, Verdict::Valid);
        assert_eq!(report.isolation, None);
        assert!(report.reasons[0].detail.contains("no isolation"));
        let forged = check(
            &bytes(&seal(Some(Isolation::Container), None)),
            current(),
            None,
        );
        assert_eq!(forged.verdict, Verdict::Tampered);
    }

    #[test]
    fn receipts_verify_with_and_without_declared_limits() {
        let seal = |isolation, limits| {
            let mut section = attempt("a1", CANDIDATE);
            section.isolation = Some(isolation);
            section.limits = limits;
            bytes(
                &Document::seal(
                    Body::Verification {
                        run: run(),
                        attempt: Box::new(section),
                    },
                    None,
                )
                .unwrap(),
            )
        };
        let without = seal(Isolation::Container, None);
        assert!(!String::from_utf8_lossy(&without).contains("limits"));
        assert_eq!(check(&without, current(), None).verdict, Verdict::Valid);
        let raised = Limits {
            memory_mib: 2048,
            processes: 512,
            tmp_mib: 256,
            work_mib: Some(2048),
            timeout_seconds: None,
            network: false,
            hang_seconds: None,
            hang_milli_cpu: None,
        };
        let with = seal(Isolation::Container, Some(raised));
        assert!(String::from_utf8_lossy(&with).contains(r#""work_mib":2048"#));
        let report = check(&with, current(), None);
        assert_eq!(report.verdict, Verdict::Valid, "{:?}", report.reasons);
        for forged in [
            seal(Isolation::Process, Some(raised)),
            seal(
                Isolation::Container,
                Some(Limits {
                    memory_mib: Limits::MAX.memory_mib + 1,
                    ..raised
                }),
            ),
        ] {
            assert_eq!(check(&forged, current(), None).verdict, Verdict::Tampered);
        }
    }

    #[test]
    fn enforcement_belongs_to_a_host_process_and_is_optional() {
        let control = |control| Control {
            control,
            enforced: false,
            limit: None,
            detail: "not enforced here".into(),
        };
        let seal = |isolation, enforcement| {
            let mut section = attempt("a1", CANDIDATE);
            section.isolation = Some(isolation);
            section.runner.image = (isolation == Isolation::Container).then(|| "sha256:00".into());
            section.enforcement = enforcement;
            bytes(
                &Document::seal(
                    Body::Verification {
                        run: run(),
                        attempt: Box::new(section),
                    },
                    None,
                )
                .unwrap(),
            )
        };
        let held = Enforcement {
            controls: vec![control(ControlKind::Network), control(ControlKind::Memory)],
        };
        let without = seal(Isolation::Process, None);
        assert!(!String::from_utf8_lossy(&without).contains("enforcement"));
        assert_eq!(check(&without, current(), None).verdict, Verdict::Valid);
        let with = seal(Isolation::Process, Some(held.clone()));
        assert!(String::from_utf8_lossy(&with).contains(r#""control":"network""#));
        let report = check(&with, current(), None);
        assert_eq!(report.verdict, Verdict::Valid, "{:?}", report.reasons);
        let twice = Enforcement {
            controls: vec![control(ControlKind::Network), control(ControlKind::Network)],
        };
        for forged in [
            seal(Isolation::Container, Some(held)),
            seal(Isolation::Process, Some(twice)),
        ] {
            assert_eq!(check(&forged, current(), None).verdict, Verdict::Tampered);
        }
    }

    fn signed(key: &'static str) -> Vec<u8> {
        let body = verification(CANDIDATE).body;
        bytes(&Document::seal(body, Some(&Key(key))).unwrap())
    }

    #[test]
    fn a_trusted_signature_names_its_principal() {
        let report = check(&signed("k1"), current(), Some(&Trusted(&["k1", "k2"])));
        assert_eq!(report.verdict, Verdict::Valid, "{:?}", report.reasons);
        assert_eq!(report.signer.as_deref(), Some("test:k1"));
        assert_eq!(report.signature, SignatureStatus::Trusted);
        assert_eq!(report.principal.as_deref(), Some("k1@example"));
    }

    #[test]
    fn a_genuine_signature_by_an_unknown_key_is_untrusted() {
        let report = check(&signed("k3"), current(), Some(&Trusted(&["k1"])));
        assert_eq!(report.verdict, Verdict::UntrustedSigner);
        assert_eq!(report.signature, SignatureStatus::Untrusted);
        assert_eq!(report.principal, None);
        assert!(report.reasons[0].detail.contains("does not trust"));
    }

    #[test]
    fn a_signature_that_does_not_match_the_digest_is_invalid() {
        // Another body, same signature: the signature no longer covers the digest.
        let mut other = verification(CANDIDATE);
        if let Body::Verification { attempt, .. } = &mut other.body {
            attempt.exit_code = Some(1);
        }
        let mut forged = Document::seal(other.body, None).unwrap();
        forged.signature = serde_json::from_slice::<Document>(&signed("k1"))
            .unwrap()
            .signature;
        let report = check(&bytes(&forged), current(), Some(&Trusted(&["k1"])));
        assert_eq!(report.verdict, Verdict::InvalidSignature);
        assert_eq!(report.signature, SignatureStatus::Invalid);
        assert_eq!(report.principal, None);
        // An invalid signature outranks an untrusted one, and tampering both.
        assert!(Verdict::UntrustedSigner < Verdict::InvalidSignature);
        assert!(Verdict::InvalidSignature < Verdict::Tampered);
    }

    #[test]
    fn a_signed_receipt_without_trusted_signers_is_unchecked() {
        let report = check(&signed("k1"), current(), None);
        assert_eq!(report.verdict, Verdict::Valid);
        assert_eq!(report.signature, SignatureStatus::Unchecked);
        assert!(report.reasons[0].detail.contains("not checked"));
    }

    #[test]
    fn an_unsigned_receipt_says_so_and_fails_only_when_a_signature_is_required() {
        let unsigned = bytes(&verification(CANDIDATE));
        let plain = check(&unsigned, current(), None);
        assert_eq!(plain.verdict, Verdict::Valid);
        assert_eq!(plain.signature, SignatureStatus::Unsigned);
        let optional = check(&unsigned, current(), Some(&Trusted(&["k1"])));
        assert_eq!(optional.verdict, Verdict::Valid);
        assert_eq!(optional.signature, SignatureStatus::Unsigned);
        let required = require(&unsigned, current(), &Trusted(&["k1"]));
        assert_eq!(required.verdict, Verdict::Unverifiable);
        assert_eq!(required.signature, SignatureStatus::Unsigned);
        assert!(required.reasons[0].detail.contains("unsigned"));
    }

    #[test]
    fn a_trust_check_that_cannot_run_leaves_the_signature_unchecked() {
        let report = check(&signed("k1"), current(), Some(&Broken));
        assert_eq!(report.verdict, Verdict::Unverifiable);
        assert_eq!(report.signature, SignatureStatus::Unchecked);
        assert!(report.reasons[0].detail.contains("not installed"));
    }

    #[test]
    fn a_good_signature_does_not_excuse_a_tampered_body() {
        // The digest check still rules: a tampered body is tampered, signed or not.
        let text = String::from_utf8(signed("k1")).unwrap();
        let edited = text.replace(r#""text":"ok\n""#, r#""text":"ko\n""#);
        let report = check(edited.as_bytes(), current(), Some(&Trusted(&["k1"])));
        assert_eq!(report.verdict, Verdict::Tampered);
    }

    #[test]
    fn a_delivery_must_carry_every_attempt_it_cites() {
        let delivery = |attempts| {
            Document::seal(
                Body::Delivery {
                    run: run(),
                    delivery: Box::new(DeliverySection {
                        delivery_id: "d1".into(),
                        request_id: None,
                        base_tree: BASE.into(),
                        candidate_tree: CANDIDATE.into(),
                        policy_tree: BASE.into(),
                        task_revision: 0,
                        target_ref: Some("refs/heads/main".into()),
                        observed_target_tree: Some(BASE.into()),
                        policy_ref: None,
                        observed_policy_tree: None,
                        verifier_attempts: vec![CitedAttempt {
                            verifier: "check".into(),
                            attempt_id: "a1".into(),
                            case_detail: None,
                        }],
                        independent_evaluation_id: None,
                        recorded_ms: Some(5),
                    }),
                    attempts,
                },
                None,
            )
            .unwrap()
        };
        let whole = check(
            &bytes(&delivery(vec![attempt("a1", CANDIDATE)])),
            current(),
            None,
        );
        assert_eq!(whole.verdict, Verdict::Valid, "{:?}", whole.reasons);
        assert_eq!(whole.kind.as_deref(), Some("delivery"));
        let omitted = check(&bytes(&delivery(Vec::new())), current(), None);
        assert_eq!(omitted.verdict, Verdict::Tampered);
        let elsewhere = delivery(vec![attempt(
            "a1",
            "dddddddddddddddddddddddddddddddddddddddd",
        )]);
        assert_eq!(
            check(&bytes(&elsewhere), current(), None).verdict,
            Verdict::Tampered
        );
    }
}
