//! Levers as delivery requirements (ADR 0075). A verifier that declares a
//! `lever` is an instrument the agent built, so what it says counts only
//! while it is qualified for the paths it covers: `check` records the digest
//! of those paths on the candidate, and a qualification made on other bytes
//! is stale. A driver also needs a reviewer's verdict on its captured
//! evidence: a clean exit alone is not a pass.

use super::report_gate::{Qualification, Standing, environment_identity, verifier_identity};
use super::*;
use crate::levers::{self, Verdict};
use crate::review::{Artifact, Feature};
use sha2::{Digest, Sha256};

pub(super) const UNRECORDED: &str = "lever_unrecorded";
pub(super) const UNQUALIFIED: &str = "lever_unqualified";
pub(super) const STALE: &str = "lever_stale";
pub(super) const VERDICT_MISSING: &str = "lever_verdict_missing";
pub(super) const VERDICT_MISMATCH: &str = "lever_verdict_mismatch";
pub(super) const VERDICT_UNCLEAR: &str = "lever_verdict_unclear";

/// A file a driver printed between evidence markers, as the run kept it.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Printed {
    pub name: String,
    pub digest: String,
    pub bytes: usize,
}

/// What a lever was, and what it covered, when `check` measured a candidate.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct LeverGate {
    pub verifier: String,
    /// The candidate tree.
    pub subject: String,
    pub attempt_id: String,
    pub verifier_identity: String,
    pub environment_identity: String,
    /// Digest of the covered paths on the candidate, and how many files.
    pub coverage: String,
    pub files: usize,
    /// The evidence the attempt printed, with the digests of its bytes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<Printed>,
}

pub(super) fn latest<'a>(run: &'a Run, verifier: &str, subject: &str) -> Option<&'a LeverGate> {
    run.lever_gates
        .iter()
        .rev()
        .find(|gate| gate.verifier == verifier && gate.subject == subject)
}

fn binding<'a>(run: &'a Run, verifier: &str) -> Option<&'a levers::Binding> {
    run.bindings
        .iter()
        .find(|binding| binding.id == verifier)
        .and_then(|binding| binding.lever.as_deref())
}

/// Whether the instrument that measured `gate` was shown to catch a fault
/// while it covered exactly these bytes.
fn standing(run: &Run, gate: &LeverGate) -> Standing {
    let caught: Vec<&Qualification> = run
        .qualifications
        .iter()
        .filter(|found| found.verifier == gate.verifier && found.detected_by.is_some())
        .collect();
    let same_instrument =
        |found: &&Qualification| found.verifier_identity == gate.verifier_identity;
    let same_coverage = |found: &&Qualification| found.coverage.as_deref() == Some(&gate.coverage);
    if caught.is_empty() {
        Standing::Missing
    } else if caught.iter().any(|found| {
        same_instrument(found)
            && same_coverage(found)
            && found.environment_identity == gate.environment_identity
    }) {
        Standing::Current
    } else if caught
        .iter()
        .any(|found| same_instrument(found) && same_coverage(found))
    {
        Standing::EnvironmentChanged
    } else if caught.iter().any(same_instrument) {
        Standing::CoverageChanged
    } else {
        Standing::VerifierChanged
    }
}

/// Why a criterion or required verifier that relies on `verifier` is unmet
/// on `subject` for want of a current qualification or a verdict, or `None`
/// when it is not a lever or all of it holds.
pub(super) fn shortfall(run: &Run, verifier: &str, subject: Option<&str>) -> Option<&'static str> {
    let lever = binding(run, verifier)?;
    let Some(gate) = subject.and_then(|subject| latest(run, verifier, subject)) else {
        return Some(UNRECORDED);
    };
    match standing(run, gate) {
        Standing::Current => {}
        Standing::CoverageChanged => return Some(STALE),
        _ => return Some(UNQUALIFIED),
    }
    if !lever.judged() {
        return None;
    }
    match verdict(run, gate) {
        Some(Verdict::Matches) => None,
        Some(Verdict::DoesNotMatch) => Some(VERDICT_MISMATCH),
        Some(Verdict::CannotTell) => Some(VERDICT_UNCLEAR),
        None => Some(VERDICT_MISSING),
    }
}

/// The independent reviewer's verdict on `gate`'s feature, when the packet
/// they judged held exactly the end state and evidence the run has now.
fn verdict(run: &Run, gate: &LeverGate) -> Option<Verdict> {
    let feature = features(run, &gate.subject)
        .into_iter()
        .find(|feature| feature.feature == gate.verifier)?;
    super::evaluation::verdict_for(run, &gate.subject, &gate.verifier, &feature.digest)
}

/// The driver features of `subject` as a reviewer is shown them: the end
/// state each must reach, its receipt and its evidence.
pub(super) fn features(run: &Run, subject: &str) -> Vec<Feature> {
    let mut found: Vec<Feature> = Vec::new();
    for gate in run
        .lever_gates
        .iter()
        .filter(|gate| gate.subject == subject)
    {
        let Some(expected) = binding(run, &gate.verifier).and_then(|lever| lever.feature.as_ref())
        else {
            continue;
        };
        if found.iter().any(|feature| feature.feature == gate.verifier) {
            continue;
        }
        let Some(latest) = latest(run, &gate.verifier, subject) else {
            continue;
        };
        let Some(attempt) = run
            .attempts
            .iter()
            .find(|attempt| attempt.id == latest.attempt_id)
        else {
            continue;
        };
        let (outcome, exit_code) =
            attempt
                .receipt
                .as_ref()
                .map_or(("none".to_owned(), None), |receipt| {
                    (
                        serde_json::to_value(receipt.outcome)
                            .ok()
                            .and_then(|value| value.as_str().map(str::to_owned))
                            .unwrap_or_default(),
                        receipt.exit().map(|exit| exit.exit_code),
                    )
                });
        let artifacts = packet_artifacts(attempt, &mut BUDGET.clone());
        let mut text = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n",
            gate.verifier, expected.reach, expected.drive, expected.expect, attempt.id, outcome
        );
        for printed in &latest.artifacts {
            text.push_str(&format!("{}={}\n", printed.name, printed.digest));
        }
        found.push(Feature {
            feature: gate.verifier.clone(),
            reach: expected.reach.clone(),
            drive: expected.drive.clone(),
            expect: expected.expect.clone(),
            attempt: attempt.id.clone(),
            outcome,
            exit_code,
            artifacts,
            digest: format!("{:x}", Sha256::digest(text.as_bytes())),
        });
    }
    found
}

/// How much evidence content one packet carries before it names the rest.
const BUDGET: Budget = Budget {
    text: 16 * 1024,
    binary: 48 * 1024,
    total: 160 * 1024,
};

#[derive(Clone, Copy)]
struct Budget {
    text: usize,
    binary: usize,
    total: usize,
}

fn printed_files(attempt: &Attempt) -> Vec<crate::evidence::Printed> {
    let Some(mut receipt) = attempt.receipt.clone() else {
        return Vec::new();
    };
    receipt.redact();
    let Some(exit) = receipt.exit() else {
        return Vec::new();
    };
    let mut text = String::new();
    for output in [&exit.stdout, &exit.stderr].into_iter().flatten() {
        text.push_str(&output.text);
        text.push('\n');
    }
    crate::evidence::printed(&text)
}

fn digest_of(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

fn packet_artifacts(attempt: &Attempt, budget: &mut Budget) -> Vec<Artifact> {
    printed_files(attempt)
        .into_iter()
        .filter_map(|printed| printed.bytes.ok().map(|bytes| (printed.name, bytes)))
        .map(|(name, bytes)| {
            let (mut text, mut base64) = (None, None);
            match std::str::from_utf8(&bytes) {
                Ok(content) if bytes.len() <= budget.text && bytes.len() <= budget.total => {
                    budget.total -= bytes.len();
                    text = Some(content.to_owned());
                }
                Err(_) if bytes.len() <= budget.binary && bytes.len() <= budget.total => {
                    budget.total -= bytes.len();
                    base64 = Some(crate::evidence::encode(&bytes));
                }
                _ => {}
            }
            Artifact {
                name,
                digest: digest_of(&bytes),
                bytes: bytes.len(),
                text,
                base64,
            }
        })
        .collect()
}

/// Record what `verifier` covered and printed on `subject`.
pub(super) fn record(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    verifier: &str,
    subject: &str,
) -> Result<Response> {
    let repository = repository_for_run(context.repositories, run)?;
    let subject = repository.tree(subject)?;
    let Some(lever) = binding(run, verifier) else {
        return Ok(reject(format!(
            "{verifier} declares no `lever` in [[verifications]] of the home's policy.toml"
        )));
    };
    let Some(attempt) = run.attempts.iter().rev().find(|attempt| {
        attempt.binding.id == verifier
            && attempt.binding.lever.is_some()
            && attempt.subject == subject
            && attempt.disposition == AttemptState::Finished
            && attempt.input.is_none()
            && !attempt.probe
    }) else {
        return Ok(reject(format!(
            "no finished attempt of {verifier} is on this candidate; run `haydn check {verifier}`"
        )));
    };
    let entries = repository.entries(&subject)?;
    let coverage = lever.coverage(verifier, &entries);
    let artifacts = printed_files(attempt)
        .into_iter()
        .filter_map(|printed| printed.bytes.ok().map(|bytes| (printed.name, bytes)))
        .map(|(name, bytes)| Printed {
            name,
            digest: digest_of(&bytes),
            bytes: bytes.len(),
        })
        .collect();
    let record = LeverGate {
        verifier: verifier.to_owned(),
        subject: subject.clone(),
        attempt_id: attempt.id.clone(),
        verifier_identity: verifier_identity(repository.as_ref(), &attempt.binding, &subject)?,
        environment_identity: environment_identity(attempt),
        coverage: coverage.digest,
        files: coverage.files,
        artifacts,
    };
    // A qualification the repository earned for this instrument, this
    // environment and these very bytes holds in this run too.
    if standing(run, &record) != Standing::Current
        && let Some(earned) = super::report_gate::inherited(
            tx,
            run,
            verifier,
            &record.verifier_identity,
            &record.environment_identity,
            Some(&record.coverage),
        )?
    {
        run.qualifications.push(earned);
    }
    run.lever_gates
        .retain(|gate| !(gate.verifier == verifier && gate.subject == subject));
    run.lever_gates.push(record);
    let excess = run.lever_gates.len().saturating_sub(64);
    run.lever_gates.drain(..excess);
    record_run(tx, context.clock, run, "lever_recorded")?;
    Ok(Disposition::ReportRecorded {
        run_id: run.id.clone(),
        verifier: verifier.to_owned(),
        decided_revision: run.revision.to_string(),
    }
    .into())
}

/// The `lever` of a `check`: what the instrument covers, whether it is
/// qualified for those bytes, and for a driver the receipt and the verdict
/// side by side.
#[derive(Serialize)]
pub struct Section {
    pub kind: levers::Kind,
    pub covers: Vec<String>,
    /// Where the lever keeps its own files, relative to the project's Haydn
    /// home (`haydn home` prints it); a run sees them under `.haydn/`.
    pub files_in: String,
    /// How many files `covers` selects on the candidate.
    pub covered_files: usize,
    pub qualification: super::report_gate::Qualified,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feature: Option<FeatureSection>,
}

#[derive(Serialize)]
pub struct FeatureSection {
    /// What the driver's own exit said: `passed`, `failed` or `unfinished`.
    pub receipt: &'static str,
    pub evidence: Vec<ArtifactLine>,
    /// What the independent reviewer concluded: `matches`, `does_not_match`,
    /// `cannot_tell`, or `awaiting_review`.
    pub verdict: &'static str,
    /// Set when the two disagree, for example a clean exit over an error screen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disagreement: Option<&'static str>,
    /// What the agent runs to get the verdict.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Serialize)]
pub struct ArtifactLine {
    pub name: String,
    pub digest: String,
    pub bytes: usize,
}

pub(super) fn section_of(run: &Run, verifier: &str, subject: &str) -> Option<Section> {
    let lever = binding(run, verifier)?;
    let gate = latest(run, verifier, subject)?;
    let state = standing(run, gate);
    let feature = lever.judged().then(|| {
        let receipt = run
            .attempts
            .iter()
            .find(|attempt| attempt.id == gate.attempt_id)
            .and_then(|attempt| attempt.receipt.as_ref())
            .map_or("unfinished", |receipt| match receipt.outcome {
                Outcome::CommandSucceeded => "passed",
                Outcome::CommandFailed => "failed",
                _ => "unfinished",
            });
        let judged = verdict(run, gate);
        let word = judged.map_or("awaiting_review", Verdict::as_str);
        FeatureSection {
            receipt,
            evidence: gate
                .artifacts
                .iter()
                .map(|printed| ArtifactLine {
                    name: printed.name.clone(),
                    digest: printed.digest.clone(),
                    bytes: printed.bytes,
                })
                .collect(),
            verdict: word,
            disagreement: match (receipt, judged) {
                ("passed", Some(Verdict::DoesNotMatch)) => {
                    Some("the command passed but the evidence does not show the expected end state")
                }
                ("failed", Some(Verdict::Matches)) => {
                    Some("the command failed although the evidence shows the expected end state")
                }
                _ => None,
            },
            next: judged.is_none().then(|| {
                "haydn evaluate prepare, then a reviewer independent of the implementer judges the packet's `features` and returns a `verdicts` entry for this feature".to_owned()
            }),
        }
    });
    Some(Section {
        kind: lever.kind,
        covers: lever.covers.clone(),
        files_in: levers::directory(verifier),
        covered_files: gate.files,
        qualification: super::report_gate::Qualified {
            status: state,
            fix: (state != Standing::Current).then(|| {
                let why = if state == Standing::CoverageChanged {
                    "a covered path changed since it was qualified"
                } else {
                    "it was never qualified in this form"
                };
                format!(
                    "{why}; run haydn check {verifier} --fault PATCH, with a patch that breaks what {verifier} verifies; it must fail"
                )
            }),
        },
        feature,
    })
}

/// The `lever` section for `verifier` on `subject`, when it declares a lever
/// and `check` recorded it there.
pub fn section(
    context: RunContext<'_>,
    run_id: &str,
    verifier: &str,
    subject: &str,
) -> Result<Option<Section>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let subject = repository_for_run(context.repositories, &run)?.tree(subject)?;
    Ok(section_of(&run, verifier, &subject))
}

/// Whether the run's policy declares a lever for `verifier`.
pub fn declares_lever(context: RunContext<'_>, run_id: &str, verifier: &str) -> Result<bool> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    Ok(binding(&run, verifier).is_some())
}

/// Record what `verifier` covered and printed on `subject` (ADR 0075).
pub fn record_lever(
    context: RunContext<'_>,
    run_id: &str,
    verifier: &str,
    subject: &str,
) -> Result<Response> {
    super::report_gate::submit_now_report(
        context,
        run_id,
        Input::RecordLever {
            verifier: verifier.to_owned(),
            subject: subject.to_owned(),
        },
    )
}

/// The levers of the latest candidate for `haydn report`: each driver's
/// receipt and verdict, side by side, and each lever's qualification.
pub(super) fn report_text(run: &Run, subject: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for gate in run
        .lever_gates
        .iter()
        .filter(|gate| gate.subject == subject)
    {
        let Some(section) = section_of(run, &gate.verifier, subject) else {
            continue;
        };
        if latest(run, &gate.verifier, subject)
            .is_none_or(|latest| latest.attempt_id != gate.attempt_id)
        {
            continue;
        }
        if out.is_empty() {
            out.push_str("Levers\n");
        }
        let _ = write!(
            out,
            "- {} ({}): qualification {}",
            gate.verifier,
            section.kind.as_str(),
            serde_json::to_value(section.qualification.status)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default()
        );
        if let Some(feature) = &section.feature {
            let _ = write!(
                out,
                "; receipt {}, verdict {}, {} evidence file(s)",
                feature.receipt,
                feature.verdict,
                feature.evidence.len()
            );
            if let Some(disagreement) = feature.disagreement {
                let _ = write!(out, "\n  disagreement: {disagreement}");
            }
        }
        out.push('\n');
    }
    out
}
