//! Keep the input that made a required case fail, so the failure can be replayed.
//!
//! The bytes go to the artifact store; the run records which attempt, case,
//! subject, runner and declared verifier inputs they failed under, and who
//! generated them. A seed or replay token only reproduces the failure under
//! those conditions, so its view says whether they still hold.

use super::archive::refuse_closed;
use super::attribution::{Trees, fingerprint};
use super::ports::ArtifactStore;
use super::*;
use crate::artifacts::{ArtifactRecord, ArtifactReference, LIMIT, Role, digest, validate_digest};
use crate::cases::CaseState;

const VERSION: u32 = 1;
const GENERATOR_LIMIT: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InputKind {
    /// The literal failing input.
    Concrete,
    /// A generator seed; it reproduces only with the same generator and verifier.
    Seed,
    /// A tool's replay token; any change to the tool invalidates it.
    ReplayToken,
    /// A stable reference to an input kept elsewhere.
    Reference,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct KeptInput {
    sequence: u32,
    attempt_id: String,
    pub(super) verifier: String,
    pub(super) case: String,
    subject: String,
    runner: Option<String>,
    /// Digest of the verifier binding the case failed under.
    binding: String,
    /// Digest of the declared verifier and case input files in the subject.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inputs: Option<String>,
    kind: InputKind,
    pub(super) digest: String,
    size: u64,
    generator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    minimized_from: Option<String>,
    kept_ms: u64,
}

/// A kept input as reported, with whether a replay of it is still qualified.
#[derive(Serialize, JsonSchema)]
pub(super) struct KeptView {
    #[serde(flatten)]
    pub(super) input: KeptInput,
    /// A concrete input or reference always replays; a seed or token only
    /// while the verifier's latest attempt runs under the same binding,
    /// runner and declared inputs.
    pub(super) replay_qualified: bool,
    /// Attempts that ran the verifier against this input, in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) replays: Vec<String>,
    pub(super) reproduction: Reproduction,
}

/// Whether a replay showed the input still fails for the reason it was kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reproduction {
    /// No replay ran under the kept conditions and reported the case.
    Unverified,
    /// The latest such replay reported the same case failed.
    Reproduced,
    /// The latest such replay reported the case passed.
    NotReproduced,
}

/// Judge a kept input from the case results of its replays, in order. Only a
/// replay of the same subject, binding and runner counts; `None` marks a
/// result that neither passed nor failed.
pub(super) fn reproduction<'a>(
    input: &KeptInput,
    replays: impl IntoIterator<Item = (&'a Attempt, Option<bool>)>,
) -> Reproduction {
    replays
        .into_iter()
        .filter(|(attempt, _)| {
            attempt.subject == input.subject
                && attempt.runner == input.runner
                && binding_digest(&attempt.binding).is_ok_and(|binding| binding == input.binding)
        })
        .filter_map(|(_, failed)| failed)
        .last()
        .map_or(Reproduction::Unverified, |failed| {
            if failed {
                Reproduction::Reproduced
            } else {
                Reproduction::NotReproduced
            }
        })
}

pub(super) fn replay_qualified(
    input: &KeptInput,
    latest: Option<(&Binding, Option<&str>, Option<&str>)>,
) -> bool {
    match input.kind {
        InputKind::Concrete | InputKind::Reference => true,
        InputKind::Seed | InputKind::ReplayToken => {
            latest.is_some_and(|(binding, runner, inputs)| {
                binding_digest(binding).is_ok_and(|current| current == input.binding)
                    && runner == input.runner.as_deref()
                    && inputs.is_some()
                    && inputs == input.inputs.as_deref()
            })
        }
    }
}

fn binding_digest(binding: &Binding) -> Result<String> {
    Ok(digest(&serde_json::to_vec(binding)?))
}

/// The ports keeping an input writes through.
#[derive(Clone, Copy)]
pub struct Keeping<'a> {
    pub context: RunContext<'a>,
    pub artifacts: &'a dyn ArtifactStore,
}

pub struct KeepInput<'a> {
    pub run_id: &'a str,
    pub expected_revision: &'a str,
    pub attempt_id: &'a str,
    pub case: &'a str,
    pub kind: InputKind,
    pub generator: &'a str,
    pub minimized_from: Option<&'a str>,
    pub bytes: &'a [u8],
}

/// What `keep-input` reports.
#[derive(Serialize, JsonSchema)]
pub struct KeptInputReport {
    schema_version: u32,
    run_id: String,
    revision: String,
    /// The same input was already kept with the same description; nothing was written.
    replayed: bool,
    input: KeptInput,
}

impl KeptInputReport {
    pub fn digest(&self) -> &str {
        &self.input.digest
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }
}

/// The run's current revision, for the next write to name.
pub fn run_revision(context: RunContext<'_>, run_id: &str) -> Result<String> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    Ok(run.revision.to_string())
}

pub fn keep_input(ports: Keeping<'_>, request: &KeepInput<'_>) -> Result<KeptInputReport> {
    validate_id(request.run_id)?;
    validate_id(request.attempt_id)?;
    let generator = request.generator;
    if generator.is_empty()
        || generator.len() > GENERATOR_LIMIT
        || generator.trim() != generator
        || generator.chars().any(char::is_control)
    {
        return Err("the generator must be a short single-line name".into());
    }
    if request.bytes.is_empty() || request.bytes.len() > LIMIT {
        return Err(format!("a kept input must hold 1 to {LIMIT} bytes").into());
    }
    if let Some(source) = request.minimized_from {
        validate_digest(source)?;
    }
    if !ports.context.store.exists() {
        return Err("run store does not exist".into());
    }
    let tx = ports.context.store.begin()?;
    let mut run = load_run(tx.as_ref(), request.run_id)?.ok_or("run does not exist")?;
    refuse_closed(tx.as_ref(), request.run_id)?;
    let (index, attempt) = run
        .attempts
        .iter()
        .enumerate()
        .find(|(_, attempt)| attempt.id == request.attempt_id)
        .ok_or("attempt does not exist")?;
    let failed = attempt
        .receipt
        .as_ref()
        .and_then(Receipt::agreeing_case_report)
        .and_then(|report| report.case(request.case));
    if attempt.disposition != AttemptState::Finished || failed != Some(CaseState::Failed) {
        return Err(format!(
            "attempt {} did not report case {} failed; only an observed failure is kept",
            attempt.id, request.case
        )
        .into());
    }
    let digest = digest(request.bytes);
    let minimized_from = request.minimized_from.map(str::to_owned);
    if let Some(kept) = run.kept_inputs.iter().find(|kept| {
        kept.attempt_id == attempt.id && kept.case == request.case && kept.digest == digest
    }) {
        if kept.kind != request.kind
            || kept.generator != generator
            || kept.minimized_from != minimized_from
        {
            return Err("this input was already kept with a different description".into());
        }
        return Ok(KeptInputReport {
            schema_version: VERSION,
            run_id: run.id.clone(),
            revision: run.revision.to_string(),
            replayed: true,
            input: kept.clone(),
        });
    }
    if run.revision.to_string() != request.expected_revision {
        return Err(format!(
            "stale revision {}; the run is at revision {}",
            request.expected_revision, run.revision
        )
        .into());
    }
    if let Some(source) = &minimized_from {
        if *source == digest {
            return Err("a minimized input must differ from its source".into());
        }
        if !run.kept_inputs.iter().any(|kept| {
            kept.digest == *source
                && kept.verifier == attempt.binding.id
                && kept.case == request.case
        }) {
            return Err("minimized-from must name an input kept for the same case".into());
        }
    }
    let inputs = Trees::open(ports.context.repositories, &run)?
        .inputs(&attempt.subject, &attempt.binding, request.case)?
        .as_ref()
        .map(fingerprint)
        .transpose()?;
    let kept_ms = ports.context.clock.now_ms();
    let input = KeptInput {
        sequence: u32::try_from(index + 1)?,
        attempt_id: attempt.id.clone(),
        verifier: attempt.binding.id.clone(),
        case: request.case.to_owned(),
        subject: attempt.subject.clone(),
        runner: attempt.runner.clone(),
        binding: binding_digest(&attempt.binding)?,
        inputs,
        kind: request.kind,
        digest: digest.clone(),
        size: u64::try_from(request.bytes.len())?,
        generator: generator.to_owned(),
        minimized_from,
        kept_ms,
    };
    ports.artifacts.put(&digest, request.bytes)?;
    tx.save_artifact(
        &ArtifactRecord {
            digest: digest.clone(),
            size: input.size,
            media_type: "application/octet-stream".to_owned(),
            producer: generator.to_owned(),
            published_ms: kept_ms,
        },
        &ArtifactReference {
            run_id: run.id.clone(),
            role: Role::FailingInput,
            attempt_id: Some(input.attempt_id.clone()),
            preview_id: None,
            digest,
        },
    )?;
    run.kept_inputs.push(input.clone());
    record_run(
        tx.as_ref(),
        ports.context.clock,
        &mut run,
        "failing_input_kept",
    )?;
    tx.commit()?;
    Ok(KeptInputReport {
        schema_version: VERSION,
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        replayed: false,
        input,
    })
}

/// What a reduction of one kept input needs to know (ADR 0102).
pub struct ReductionPlan {
    pub attempt_id: String,
    pub verifier: String,
    pub subject: String,
    pub case: String,
    pub max_runs: u32,
    /// What the attempt the input was kept from showed.
    pub original: crate::reduce::Observed,
}

/// The plan for reducing the input kept under `digest`.
pub fn reduction_plan(
    context: RunContext<'_>,
    run_id: &str,
    digest: &str,
) -> Result<ReductionPlan> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    let kept = run
        .kept_inputs
        .iter()
        .find(|kept| kept.digest == digest)
        .ok_or("the input is not kept in this run")?;
    let attempt = run
        .attempts
        .iter()
        .find(|attempt| attempt.id == kept.attempt_id)
        .ok_or("the attempt the input was kept from is gone")?;
    Ok(ReductionPlan {
        attempt_id: attempt.id.clone(),
        verifier: kept.verifier.clone(),
        subject: kept.subject.clone(),
        case: kept.case.clone(),
        max_runs: run.reduce.max_runs,
        original: observed(&run, &attempt.id, &kept.case)?,
    })
}

/// What `attempt_id`'s receipt showed of `case` and of the exit.
pub fn replay_result(
    context: RunContext<'_>,
    run_id: &str,
    attempt_id: &str,
    case: &str,
) -> Result<crate::reduce::Observed> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    observed(&run, attempt_id, case)
}

fn observed(run: &Run, attempt_id: &str, case: &str) -> Result<crate::reduce::Observed> {
    let attempt = run
        .attempts
        .iter()
        .find(|attempt| attempt.id == attempt_id)
        .ok_or("attempt does not exist")?;
    let receipt = attempt.receipt.as_ref();
    Ok(crate::reduce::Observed {
        case_failed: receipt
            .and_then(Receipt::agreeing_case_report)
            .and_then(|report| report.case(case))
            .map(|state| state == CaseState::Failed),
        exit_code: receipt
            .and_then(|receipt| receipt.exit())
            .map(|exit| i64::from(exit.exit_code)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_seed_replays_only_under_the_conditions_it_failed_under() {
        let binding: Binding = serde_json::from_str(
            r#"{"id":"export","stage":"verify","path_prefixes":[],
            "argv":["/bin/sh","verify.sh"],"criterion":"CONTRIBUTING.md"}"#,
        )
        .unwrap();
        let mut changed = binding.clone();
        changed.argv.push("--fast".into());
        let mut input = KeptInput {
            sequence: 1,
            attempt_id: "a".into(),
            verifier: "export".into(),
            case: "totals".into(),
            subject: "tree".into(),
            runner: Some("docker".into()),
            binding: binding_digest(&binding).unwrap(),
            inputs: Some("sha256:inputs".into()),
            kind: InputKind::Seed,
            digest: "sha256:seed".into(),
            size: 4,
            generator: "proptest".into(),
            minimized_from: None,
            kept_ms: 0,
        };
        let now = |binding, inputs| Some((binding, Some("docker"), inputs));
        assert!(replay_qualified(
            &input,
            now(&binding, Some("sha256:inputs"))
        ));
        assert!(!replay_qualified(
            &input,
            now(&changed, Some("sha256:inputs"))
        ));
        assert!(!replay_qualified(
            &input,
            now(&binding, Some("sha256:other"))
        ));
        assert!(!replay_qualified(&input, now(&binding, None)));
        assert!(!replay_qualified(&input, None));
        input.kind = InputKind::Concrete;
        assert!(replay_qualified(&input, None));
    }
}
