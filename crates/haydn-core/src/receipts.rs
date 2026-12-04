//! Portable receipts: a self-contained record of one verification or one
//! delivery decision that another machine can check against its own clone,
//! with no Haydn store.
//!
//! The digest covers the canonical form of the format, version and body:
//! object keys sorted by byte order, no insignificant whitespace, and no
//! floating-point numbers.

mod verify;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Result;
use crate::artifacts::digest;
use crate::coordinator::Outcome;
use crate::isolation::{Enforcement, Isolation, Limits};

pub use verify::{Reason, SignatureStatus, Trust, Verdict, VerifyReport, verify};

pub const FORMAT: &str = "haydn.receipt";
pub const VERSION: u32 = 1;

/// Signs a receipt digest. Key custody is the adapter's: the core never
/// sees a private key, and the composition root chooses the adapter.
pub trait Signer {
    /// Names the signing key the way the receipt will carry it.
    fn identity(&self) -> String;
    fn sign(&self, digest: &str) -> Result<String>;
}

/// Judges a receipt's signature against the signers the operator trusts.
pub trait SignerTrust {
    /// Names the trusted set in messages.
    fn describe(&self) -> String;
    fn check(&self, signature: &Signature, digest: &str) -> Result<Standing>;
}

/// What a trusted set makes of one signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// The signature verifies and a trusted signer holds its key.
    Trusted { principal: String },
    /// The signature verifies, but no trusted signer holds its key.
    Untrusted,
    /// The signature does not verify over the digest.
    Invalid,
}

/// A portable receipt as `receipt export` writes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub format: String,
    pub schema_version: u32,
    pub body: Body,
    /// `sha256:` digest of the canonical `format`, `schema_version` and `body`.
    pub digest: String,
    pub signature: Option<Signature>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Signature {
    pub signer: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Body {
    /// One settled verification attempt.
    Verification {
        run: RunSection,
        attempt: Box<AttemptSection>,
    },
    /// One recorded local delivery and every verification it cites.
    Delivery {
        run: RunSection,
        delivery: Box<DeliverySection>,
        attempts: Vec<AttemptSection>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunSection {
    pub run_id: String,
    /// The run revision the receipt was exported from.
    pub revision: i64,
    /// The store that recorded the run, when it has an identity.
    pub store_id: Option<String>,
    /// The repository path on the recording machine.
    pub repository: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttemptSection {
    pub attempt_id: String,
    /// The request whose decision reserved the attempt.
    pub request_id: Option<String>,
    /// The request that claimed its launch.
    pub launch_request_id: Option<String>,
    pub base_tree: String,
    pub candidate_tree: String,
    /// The approved policy tree when the attempt was reserved.
    pub policy_tree: String,
    pub task_revision: u32,
    pub verifier: Verifier,
    pub runner: Runner,
    /// How the approved runner isolated the verification; absent in
    /// receipts exported before it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<Isolation>,
    /// The container limits the verifier declared beyond the defaults;
    /// absent when the defaults applied or in older receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<Limits>,
    /// The controls a host process ran under and whether each was
    /// enforced; absent for a container and in older receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enforcement: Option<Enforcement>,
    pub outcome: Outcome,
    /// Why the check did not pass: the diff, or the environment with its
    /// proof (ADR 0092). Absent when it passed and in older receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<crate::honest::Cause>,
    /// What the case-level result proves: cases ran, no evidence, or "case
    /// count unknown" when the verifier printed none. Absent in older receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_evidence: Option<crate::honest::Evidence>,
    /// The cases or files the run was narrowed to. Empty: the verifier ran
    /// as declared, which is all a criterion accepts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selection: Vec<String>,
    pub exit_code: Option<i32>,
    /// How the exit status was observed.
    pub exit_source: Option<String>,
    /// Why a launch did not run, when it did not.
    pub detail: Option<String>,
    pub outputs: Vec<Output>,
    pub times: Times,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Verifier {
    pub binding_id: String,
    pub stage: String,
    pub criterion: String,
    /// The instruction source the binding came from.
    pub source: String,
    pub argv: Vec<String>,
    /// Digest of the canonical binding, covering every declared field.
    pub binding_digest: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Runner {
    /// The runner identity the local operator approved.
    pub approved: Option<String>,
    /// The runtime part of the approved identity.
    pub runtime: Option<String>,
    /// The image part of the approved identity.
    pub image: Option<String>,
    /// The runner the exit receipt names.
    pub executed: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub stream: Stream,
    /// `sha256:` digest of `text` as UTF-8, the archived payload's digest.
    pub digest: String,
    pub truncated: bool,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    Stdout,
    Stderr,
}

/// Clock readings in Unix epoch milliseconds from the revisions that
/// recorded each step; absent when the history no longer holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Times {
    pub reserved_ms: Option<u64>,
    pub approved_ms: Option<u64>,
    pub launched_ms: Option<u64>,
    pub settled_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeliverySection {
    pub delivery_id: String,
    /// The request that recorded the delivery.
    pub request_id: Option<String>,
    pub base_tree: String,
    pub candidate_tree: String,
    pub policy_tree: String,
    pub task_revision: u32,
    pub target_ref: Option<String>,
    pub observed_target_tree: Option<String>,
    pub policy_ref: Option<String>,
    pub observed_policy_tree: Option<String>,
    pub verifier_attempts: Vec<CitedAttempt>,
    pub independent_evaluation_id: Option<String>,
    pub recorded_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CitedAttempt {
    pub verifier: String,
    pub attempt_id: String,
    /// What beyond its exit the cited attempt reported; absent on older receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_detail: Option<CaseDetail>,
}

/// The evidence delivery accepted from a verifier beyond its exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaseDetail {
    /// A declared case report named every required case passing.
    Cases,
    /// Regenerating the outputs reproduced the committed files.
    Outputs,
    /// The verifier declares no case report; its exit status alone counted.
    None,
}

impl Document {
    /// Seal `body` under its digest, signed when a signer is given.
    pub fn seal(body: Body, signer: Option<&dyn Signer>) -> Result<Self> {
        let digest = body_digest(FORMAT, VERSION, &body)?;
        let signature = signer
            .map(|signer| -> Result<Signature> {
                Ok(Signature {
                    signer: signer.identity(),
                    value: signer.sign(&digest)?,
                })
            })
            .transpose()?;
        Ok(Self {
            format: FORMAT.to_owned(),
            schema_version: VERSION,
            body,
            digest,
            signature,
        })
    }

    /// The canonical bytes `receipt export` writes.
    pub fn to_canonical(&self) -> Result<Vec<u8>> {
        canonical(self)
    }
}

impl Body {
    pub fn run(&self) -> &RunSection {
        match self {
            Self::Verification { run, .. } | Self::Delivery { run, .. } => run,
        }
    }

    pub fn attempts(&self) -> &[AttemptSection] {
        match self {
            Self::Verification { attempt, .. } => std::slice::from_ref(attempt.as_ref()),
            Self::Delivery { attempts, .. } => attempts,
        }
    }

    /// The tree the receipt speaks for.
    pub fn candidate_tree(&self) -> &str {
        match self {
            Self::Verification { attempt, .. } => &attempt.candidate_tree,
            Self::Delivery { delivery, .. } => &delivery.candidate_tree,
        }
    }
}

impl Output {
    pub fn new(stream: Stream, text: String, truncated: bool) -> Self {
        Self {
            stream,
            digest: digest(text.as_bytes()),
            truncated,
            text,
        }
    }
}

/// The digest a document carries for `body`.
pub fn body_digest(format: &str, schema_version: u32, body: &impl Serialize) -> Result<String> {
    #[derive(Serialize)]
    struct Sealed<'a, B> {
        format: &'a str,
        schema_version: u32,
        body: &'a B,
    }
    Ok(digest(&canonical(&Sealed {
        format,
        schema_version,
        body,
    })?))
}

/// Serialize `value` canonically: sorted keys, compact, integers only.
pub fn canonical(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    write(&serde_json::to_value(value)?, &mut out)?;
    Ok(out)
}

fn write(value: &Value, out: &mut Vec<u8>) -> Result<()> {
    match value {
        Value::Number(number) if number.is_f64() => {
            return Err("a canonical receipt carries no floating-point numbers".into());
        }
        Value::Array(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write(item, out)?;
            }
            out.push(b']');
        }
        Value::Object(members) => {
            let mut members: Vec<_> = members.iter().collect();
            members.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
            out.push(b'{');
            for (index, (key, item)) in members.into_iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, key)?;
                out.push(b':');
                write(item, out)?;
            }
            out.push(b'}');
        }
        scalar => serde_json::to_writer(&mut *out, scalar)?,
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn attempt(id: &str, candidate: &str) -> AttemptSection {
        AttemptSection {
            attempt_id: id.into(),
            request_id: Some("reserve".into()),
            launch_request_id: Some("launch".into()),
            base_tree: "b".repeat(40),
            candidate_tree: candidate.into(),
            policy_tree: "b".repeat(40),
            task_revision: 0,
            verifier: Verifier {
                binding_id: "check".into(),
                stage: "verify".into(),
                criterion: "CONTRIBUTING.md".into(),
                source: "CONTRIBUTING.md".into(),
                argv: vec!["/bin/sh".into(), "verify.sh".into()],
                binding_digest: digest(b"binding"),
            },
            runner: Runner {
                approved: Some("/bin/docker:/run/docker.sock:sha256:00".into()),
                runtime: Some("/bin/docker:/run/docker.sock".into()),
                image: Some("sha256:00".into()),
                executed: None,
            },
            isolation: Some(Isolation::Container),
            limits: None,
            enforcement: None,
            outcome: Outcome::CommandSucceeded,
            cause: None,
            case_evidence: None,
            selection: Vec::new(),
            exit_code: Some(0),
            exit_source: Some("docker_inspect".into()),
            detail: None,
            outputs: vec![
                Output::new(Stream::Stdout, "ok\n".into(), false),
                Output::new(Stream::Stderr, "ünïcode \"quoted\"\n".into(), false),
            ],
            times: Times {
                reserved_ms: Some(1),
                approved_ms: Some(2),
                launched_ms: Some(3),
                settled_ms: Some(4),
            },
        }
    }

    pub(crate) fn run() -> RunSection {
        RunSection {
            run_id: "run".into(),
            revision: 7,
            store_id: Some("store".into()),
            repository: "/repo".into(),
        }
    }

    pub(crate) fn verification(candidate: &str) -> Document {
        Document::seal(
            Body::Verification {
                run: run(),
                attempt: Box::new(attempt("a1", candidate)),
            },
            None,
        )
        .unwrap()
    }

    #[test]
    fn canonical_form_sorts_keys_and_drops_whitespace() {
        #[derive(Serialize)]
        struct Shape {
            zeta: u8,
            alpha: Vec<i32>,
            nested: Nested,
        }
        #[derive(Serialize)]
        struct Nested {
            b: Option<String>,
            a: &'static str,
        }
        let bytes = canonical(&Shape {
            zeta: 1,
            alpha: vec![-1, 2],
            nested: Nested {
                b: None,
                a: "é\n\u{1}",
            },
        })
        .unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            r#"{"alpha":[-1,2],"nested":{"a":"é\n\u0001","b":null},"zeta":1}"#
        );
    }

    #[test]
    fn canonical_form_refuses_floats() {
        let error = canonical(&vec![1.5_f64]).unwrap_err();
        assert!(error.to_string().contains("floating-point"));
    }

    #[test]
    fn the_digest_is_reproducible_and_covers_the_body() {
        let first = verification(&"c".repeat(40));
        let second = verification(&"c".repeat(40));
        assert_eq!(first.digest, second.digest);
        assert_eq!(
            first.to_canonical().unwrap(),
            second.to_canonical().unwrap()
        );
        assert_ne!(first.digest, verification(&"d".repeat(40)).digest);
        assert_eq!(
            first.digest,
            body_digest(FORMAT, VERSION, &first.body).unwrap()
        );
        let read: Document = serde_json::from_slice(&first.to_canonical().unwrap()).unwrap();
        assert_eq!(read, first);
    }

    #[test]
    fn outputs_carry_the_digest_of_their_text() {
        let output = Output::new(Stream::Stdout, "exported\n".into(), false);
        assert_eq!(output.digest, digest(b"exported\n"));
    }
}
