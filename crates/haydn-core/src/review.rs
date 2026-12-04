use std::collections::{HashMap, HashSet};

use schemars::{JsonSchema, Schema, generate::SchemaSettings, schema_for};
use serde::{Deserialize, Serialize};

use crate::{
    Result,
    protocol::{self, Effect, Severity, Status},
    repository::RepositoryView,
};

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewDraft {
    /// Actionable findings supported by a source location.
    #[schemars(length(max = 32))]
    pub findings: Vec<Finding>,
    /// Checks or evidence needed to establish claims that remain open.
    #[schemars(length(max = 32))]
    pub coverage_gaps: Vec<String>,
    /// One verdict per driver feature in the packet's `features` (ADR 0075):
    /// whether the captured evidence shows the expected end state.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 32))]
    pub verdicts: Vec<FeatureVerdict>,
    /// Whether the candidate meets the spec the criteria state (ADR 0098).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meets_spec: Option<Assessment>,
    /// Whether the candidate's quality is sound. A quality concern blocks
    /// only through a finding with a demonstrable effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<Assessment>,
    /// What the reviewer could not verify from what it was given, or
    /// declined to judge. Never guess it away: each item holds delivery
    /// until a decision resolves it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 32))]
    pub cannot_verify: Vec<CannotVerify>,
    /// In a re-review round, each previous finding in the packet, marked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 64))]
    pub previous: Vec<Carried>,
}

impl ReviewDraft {
    /// Whether a finding on the candidate lands on a seeded defect.
    pub fn finds(&self, defect: (&str, u32, u32)) -> bool {
        self.findings.iter().any(|finding| {
            let (side, path, start, end) = finding.range();
            side == Side::Candidate && protocol::lands_on(path, start, end, defect)
        })
    }
}

/// A verdict on one question of the review.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Assessment {
    Pass,
    Concerns,
}

/// Something the reviewer could not verify or declined to judge.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CannotVerify {
    /// What could not be verified.
    #[schemars(length(min = 1, max = 2000))]
    pub item: String,
    /// What was missing from the packet, or why it was declined.
    #[schemars(length(min = 1, max = 2000))]
    pub reason: String,
}

/// A previous finding as a re-review marks it.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Carried {
    /// The finding's id, as the packet's `previous` names it.
    #[schemars(length(min = 1, max = 160))]
    pub finding: String,
    pub status: Status,
    /// For `resolved`: the text the fix added. Haydn checks that it is on
    /// the candidate and was not on the previous round's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 2000))]
    pub added: Option<String>,
    /// The severity the finding has now, when it changed; lowering it takes
    /// a recorded decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
}

/// What a reviewer concluded about one feature from its captured evidence.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FeatureVerdict {
    /// The driver verifier named in the packet's `features`.
    #[schemars(length(min = 1, max = 100))]
    pub feature: String,
    pub verdict: crate::levers::Verdict,
    /// What in the evidence supports it.
    #[schemars(length(min = 1, max = 2000))]
    pub note: String,
}

impl FeatureVerdict {
    pub fn feature(&self) -> &str {
        &self.feature
    }

    pub fn verdict(&self) -> crate::levers::Verdict {
        self.verdict
    }
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    #[schemars(length(min = 1, max = 160))]
    title: String,
    /// The affected behavior and the conditions under which it matters.
    #[schemars(length(min = 1, max = 2000))]
    impact: String,
    location: Location,
    /// How serious the reviewer judged it (ADR 0098).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    severity: Option<Severity>,
    /// What it demonstrably does, with the evidence: only that blocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effect: Option<Effect>,
}

impl Finding {
    /// A finding raised by a run rather than by a reader's draft, such as a
    /// break an interrogation proved. It stands on the candidate at `path`.
    pub(crate) fn proved(title: String, impact: String, path: String) -> Self {
        Self {
            title,
            impact,
            location: Location {
                side: Side::Candidate,
                path,
                start_line: 1,
                end_line: 1,
            },
            severity: None,
            effect: None,
        }
    }

    pub fn severity(&self) -> Option<Severity> {
        self.severity
    }

    /// Whether it holds delivery: only a demonstrable effect does.
    pub fn blocks(&self) -> bool {
        protocol::blocks(self.severity, self.effect.as_ref())
    }

    /// The side, path and inclusive line range it cites.
    pub fn range(&self) -> (Side, &str, u32, u32) {
        let location = &self.location;
        (
            location.side,
            &location.path,
            location.start_line,
            location.end_line,
        )
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn path(&self) -> &str {
        &self.location.path
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Baseline,
    Candidate,
}

#[derive(Clone, Eq, PartialEq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Location {
    side: Side,
    /// Repository-relative path in the selected tree.
    #[schemars(length(min = 1, max = 1024))]
    path: String,
    /// Inclusive one-based line number.
    #[schemars(range(min = 1))]
    start_line: u32,
    /// Inclusive one-based line number.
    #[schemars(range(min = 1))]
    end_line: u32,
}

#[derive(Clone, Serialize, JsonSchema)]
pub struct Packet {
    baseline: String,
    candidate: String,
    policy_tree: String,
    scope: Vec<String>,
    criteria: Vec<(String, Option<String>)>,
    changes: Vec<crate::repository::Change>,
    sources: Vec<Source>,
    /// What each driver captured and what it should show (ADR 0075).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    features: Vec<Feature>,
    /// The project playbooks the run applied, each with its digest (ADR 0084).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    playbooks: Vec<crate::playbook::Record>,
    /// Round 2 and later: the findings still to mark, and only what the fix
    /// changed since the previous round's candidate (ADR 0098).
    #[serde(skip_serializing_if = "Option::is_none")]
    round: Option<RoundBrief>,
    /// The line a delegation prompt must carry, unchanged. Haydn checks the
    /// hash against the launch event; a paraphrase carries none.
    #[serde(skip_serializing_if = "String::is_empty")]
    brief: String,
}

/// What a re-review round puts in front of the reviewer.
#[derive(Clone, Serialize, JsonSchema)]
pub struct RoundBrief {
    pub round: u32,
    /// Mark each one in `review.previous`.
    pub previous: Vec<PreviousFinding>,
    /// The previous round's candidate tree.
    pub fix_from: String,
    /// What changed between it and this candidate: review these, not the rest.
    pub fix_changes: Vec<crate::repository::Change>,
}

/// A finding of an earlier round, as the next round marks it.
#[derive(Clone, Serialize, JsonSchema)]
pub struct PreviousFinding {
    pub id: String,
    pub title: String,
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
    pub blocks: bool,
}

/// A driver feature as the reviewer sees it: the expected end state, the
/// receipt of the run that drove it, and the evidence it captured.
#[derive(Clone, Serialize, JsonSchema)]
pub struct Feature {
    pub feature: String,
    pub reach: String,
    pub drive: String,
    pub expect: String,
    /// The driver's own receipt: the attempt, whether the command passed
    /// and its exit status. A passing exit is not a verdict.
    pub attempt: String,
    pub outcome: String,
    pub exit_code: Option<i32>,
    pub artifacts: Vec<Artifact>,
    /// The identity a verdict binds to: the end state and the evidence.
    pub digest: String,
}

/// One captured file. `text` is the content when it reads as text,
/// `base64` when it is small binary; the digest is of the bytes either way.
/// `haydn evidence --attempt ATTEMPT --to DIR` writes the files out.
#[derive(Clone, Serialize, JsonSchema)]
pub struct Artifact {
    pub name: String,
    pub digest: String,
    pub bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base64: Option<String>,
}

#[derive(Clone, Serialize, JsonSchema)]
struct Source {
    side: Side,
    path: String,
    text: Option<String>,
}

impl Packet {
    pub fn prepare(
        repo: &dyn RepositoryView,
        baseline: &str,
        candidate: &str,
        policy_tree: &str,
        scope: &[String],
        criteria_paths: &[&str],
        features: Vec<Feature>,
    ) -> Result<Self> {
        let changes = repo.changes(baseline, candidate)?;
        if changes.is_empty() {
            return Err("the candidate has no changes to review".into());
        }
        if !scope.is_empty()
            && changes.iter().any(|change| {
                !crate::home::is_legacy(&change.path)
                    && !scope
                        .iter()
                        .any(|scope| std::path::Path::new(&change.path).starts_with(scope))
            })
        {
            return Err("candidate changes paths outside the run scope".into());
        }
        let mut sources = Vec::new();
        for (side, tree, omitted_status) in [
            (Side::Baseline, baseline, "A"),
            (Side::Candidate, candidate, "D"),
        ] {
            let paths: Vec<_> = changes
                .iter()
                .filter(|change| change.status != omitted_status)
                .map(|change| change.path.as_str())
                .collect();
            sources.extend(
                repo.text_sources(tree, &paths)?
                    .into_iter()
                    .map(|(path, text)| Source { side, path, text }),
            );
        }
        Ok(Self {
            baseline: baseline.to_owned(),
            candidate: candidate.to_owned(),
            policy_tree: policy_tree.to_owned(),
            scope: scope.to_vec(),
            criteria: repo.text_sources(policy_tree, criteria_paths)?,
            changes,
            sources,
            features,
            playbooks: Vec::new(),
            round: None,
            brief: String::new(),
        })
    }

    /// Make this a re-review round of the fix since `fix_from`.
    pub fn with_round(mut self, round: RoundBrief) -> Self {
        self.round = Some(round);
        self
    }

    /// Put the hash of the packet as it stands on its `brief` line. The
    /// hash covers everything else, so it follows the packet's content.
    pub fn sealed(mut self) -> Result<Self> {
        self.brief.clear();
        let hash = protocol::packet_hash(&serde_json::to_vec(&self)?);
        self.brief = format!("haydn-packet {hash}");
        Ok(self)
    }

    /// The hash on the `brief` line, once sealed.
    pub fn brief_hash(&self) -> Option<&str> {
        self.brief.strip_prefix("haydn-packet ")
    }

    /// The candidate files a round's fix touched, by path.
    pub fn fix_paths(&self) -> Vec<&str> {
        self.round
            .iter()
            .flat_map(|round| round.fix_changes.iter().map(|change| change.path.as_str()))
            .collect()
    }

    /// The seeded-defect packet of a fixture: a packet whose candidate
    /// carries a known defect, sealed like any other.
    pub fn seeded(fixture: &crate::seeded::Fixture) -> Result<Self> {
        let source = |side, text: &str| Source {
            side,
            path: fixture.path.to_owned(),
            text: Some(text.to_owned()),
        };
        Self {
            baseline: format!("seeded-baseline-{}", fixture.name),
            candidate: format!("seeded-candidate-{}", fixture.name),
            policy_tree: format!("seeded-policy-{}", fixture.name),
            scope: vec!["procedures".to_owned()],
            criteria: vec![("CRITERIA.md".to_owned(), Some(fixture.criterion.to_owned()))],
            changes: vec![crate::repository::Change {
                status: "M".to_owned(),
                path: fixture.path.to_owned(),
            }],
            sources: vec![
                source(Side::Baseline, fixture.baseline),
                source(Side::Candidate, fixture.candidate),
            ],
            features: Vec::new(),
            round: None,
            playbooks: Vec::new(),
            brief: String::new(),
        }
        .sealed()
    }

    /// The path of a previous finding a round marks.
    pub fn previous_path(&self, id: &str) -> Option<&str> {
        self.round
            .as_ref()?
            .previous
            .iter()
            .find(|found| found.id == id)
            .map(|found| found.path.as_str())
    }

    /// The previous findings a round marks, by id.
    pub fn previous_ids(&self) -> Vec<&str> {
        self.round
            .iter()
            .flat_map(|round| round.previous.iter().map(|found| found.id.as_str()))
            .collect()
    }

    /// The texts the packet puts in front of a reader as the requirements:
    /// the criteria and policy documents it carries.
    pub fn requirement_texts(&self) -> impl Iterator<Item = &str> {
        self.criteria.iter().filter_map(|(_, text)| text.as_deref())
    }

    /// The playbooks the run applied, which the reviewer is told of (ADR 0084).
    pub fn with_playbooks(mut self, playbooks: Vec<crate::playbook::Record>) -> Self {
        self.playbooks = playbooks;
        self
    }

    pub fn manifest(&self) -> Manifest {
        Manifest {
            baseline: self.baseline.clone(),
            candidate: self.candidate.clone(),
            policy_tree: self.policy_tree.clone(),
            scope: self.scope.clone(),
            criteria: self
                .criteria
                .iter()
                .map(|(path, text)| Criterion {
                    path: path.clone(),
                    available: text.is_some(),
                })
                .collect(),
            sources: self
                .sources
                .iter()
                .map(|source| SourceEntry {
                    path: source.path.clone(),
                    side: source.side,
                    available: source.text.is_some(),
                })
                .collect(),
            features: self
                .features
                .iter()
                .map(|feature| FeatureEntry {
                    feature: feature.feature.clone(),
                    attempt: feature.attempt.clone(),
                    digest: feature.digest.clone(),
                })
                .collect(),
            playbooks: self.playbooks.clone(),
        }
    }

    pub fn validate(&self, input: &[u8]) -> Result<ReviewDraft> {
        let sources: HashMap<_, _> = self
            .sources
            .iter()
            .filter_map(|source| {
                source
                    .text
                    .as_ref()
                    .map(|text| ((source.side, source.path.as_str()), text.lines().count()))
            })
            .collect();
        let draft = parse_draft(input)?;
        for (index, verdict) in draft.verdicts.iter().enumerate() {
            if !self
                .features
                .iter()
                .any(|feature| feature.feature == verdict.feature)
            {
                return Err(format!(
                    "verdicts[{index}].feature: {} is not a feature in the review packet",
                    verdict.feature
                )
                .into());
            }
        }
        let known = self.previous_ids();
        let mut marked = HashSet::new();
        for (index, carried) in draft.previous.iter().enumerate() {
            if !known.contains(&carried.finding.as_str()) {
                return Err(format!(
                    "previous[{index}].finding: {} is not a previous finding in the review packet",
                    carried.finding
                )
                .into());
            }
            if !marked.insert(carried.finding.as_str()) {
                return Err(format!(
                    "previous[{index}]: {} is already marked; give one status per finding",
                    carried.finding
                )
                .into());
            }
        }
        validate_draft(&draft, |location| {
            sources
                .get(&(location.side, &location.path))
                .copied()
                .ok_or_else(|| "source was not included in the review packet".into())
        })?;
        Ok(draft)
    }
}

/// A packet without its texts: what a recorded evaluation keeps.
#[derive(Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct Manifest {
    pub baseline: String,
    pub candidate: String,
    pub policy_tree: String,
    pub scope: Vec<String>,
    pub criteria: Vec<Criterion>,
    pub sources: Vec<SourceEntry>,
    /// The driver features the packet put to the reviewer, each with the
    /// digest of its end state and evidence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<FeatureEntry>,
    /// The playbooks the run applied, with the digests it applied.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub playbooks: Vec<crate::playbook::Record>,
}

#[derive(Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct FeatureEntry {
    pub feature: String,
    pub attempt: String,
    pub digest: String,
}

#[derive(Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct Criterion {
    pub path: String,
    pub available: bool,
}

#[derive(Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct SourceEntry {
    pub path: String,
    pub side: Side,
    pub available: bool,
}

pub fn schema() -> Schema {
    schema_for!(ReviewDraft)
}

pub fn draft07_schema() -> Schema {
    SchemaSettings::draft07()
        .into_generator()
        .into_root_schema_for::<ReviewDraft>()
}

pub fn validate(
    repo: &dyn RepositoryView,
    base: &str,
    candidate: &str,
    input: &[u8],
) -> Result<ValidatedReview> {
    let draft = parse_draft(input)?;
    let base = repo.tree(base)?;
    let candidate = repo.tree(candidate)?;
    let mut lines_by_file = HashMap::new();
    validate_draft(&draft, |location| {
        let tree = match location.side {
            Side::Baseline => &base,
            Side::Candidate => &candidate,
        };
        match lines_by_file.entry((location.side, location.path.clone())) {
            std::collections::hash_map::Entry::Occupied(entry) => Ok(*entry.get()),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let source = repo.policy_file(tree, &location.path)?;
                Ok(*entry.insert(source.lines().count()))
            }
        }
    })?;
    Ok(ValidatedReview {
        schema_version: 1,
        baseline: base,
        candidate,
        validation: vec!["schema", "source_locations"],
        review: draft,
    })
}

/// What `validate-review` reports: the draft, accepted against two trees.
#[derive(Serialize, JsonSchema)]
pub struct ValidatedReview {
    schema_version: u32,
    baseline: String,
    candidate: String,
    validation: Vec<&'static str>,
    review: ReviewDraft,
}

fn parse_draft(input: &[u8]) -> Result<ReviewDraft> {
    let input = std::str::from_utf8(input)?.trim();
    let input = input
        .strip_prefix("```json\n")
        .and_then(|body| body.strip_suffix("\n```"))
        .unwrap_or(input);
    crate::strict_json::validate(input.as_bytes())?;
    let mut parser = serde_json::Deserializer::from_str(input);
    let draft: ReviewDraft = serde_path_to_error::deserialize(&mut parser)?;
    parser.end()?;
    if draft.findings.len() > 32
        || draft.coverage_gaps.len() > 32
        || draft.verdicts.len() > 32
        || draft.cannot_verify.len() > 32
        || draft.previous.len() > 64
    {
        return Err(
            "review accepts up to 32 findings, 32 coverage gaps, 32 verdicts, 32 cannot-verify items and 64 marked findings"
                .into(),
        );
    }
    Ok(draft)
}

fn validate_draft(
    draft: &ReviewDraft,
    mut line_count: impl FnMut(&Location) -> Result<usize>,
) -> Result<()> {
    let mut seen = HashSet::new();
    for (index, finding) in draft.findings.iter().enumerate() {
        let field = format!("findings[{index}]");
        check_text(&finding.title, 160, &format!("{field}.title"))?;
        check_text(&finding.impact, 2000, &format!("{field}.impact"))?;
        let location = &finding.location;
        check_text(&location.path, 1024, &format!("{field}.location.path"))?;
        if !seen.insert((&finding.title, location)) {
            return Err(format!("{field}: duplicate finding").into());
        }
        let count =
            line_count(location).map_err(|error| format!("{field}.location.path: {error}"))?;
        if location.start_line == 0
            || location.start_line > location.end_line
            || location.end_line as usize > count
        {
            return Err(
                format!("{field}.location: expected a line range within 1..={count}").into(),
            );
        }
    }
    for (index, gap) in draft.coverage_gaps.iter().enumerate() {
        check_text(gap, 2000, &format!("coverage_gaps[{index}]"))?;
    }
    for (index, finding) in draft.findings.iter().enumerate() {
        if let Some(effect) = &finding.effect {
            check_text(
                &effect.evidence,
                2000,
                &format!("findings[{index}].effect.evidence"),
            )?;
        }
    }
    for (index, item) in draft.cannot_verify.iter().enumerate() {
        check_text(&item.item, 2000, &format!("cannot_verify[{index}].item"))?;
        check_text(
            &item.reason,
            2000,
            &format!("cannot_verify[{index}].reason"),
        )?;
    }
    for (index, carried) in draft.previous.iter().enumerate() {
        check_text(&carried.finding, 160, &format!("previous[{index}].finding"))?;
        if let Some(added) = &carried.added {
            check_text(added, 2000, &format!("previous[{index}].added"))?;
        }
    }
    let mut features = HashSet::new();
    for (index, verdict) in draft.verdicts.iter().enumerate() {
        check_text(&verdict.feature, 100, &format!("verdicts[{index}].feature"))?;
        check_text(&verdict.note, 2000, &format!("verdicts[{index}].note"))?;
        if !features.insert(verdict.feature.as_str()) {
            return Err(format!(
                "verdicts[{index}]: {} already has a verdict; give one per feature",
                verdict.feature
            )
            .into());
        }
    }
    Ok(())
}

fn check_text(value: &str, limit: usize, field: &str) -> Result<()> {
    if value.trim().is_empty() || value.chars().count() > limit {
        return Err(format!("{field}: expected nonblank text up to {limit} characters").into());
    }
    Ok(())
}
