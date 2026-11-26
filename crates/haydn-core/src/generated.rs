//! Generated outputs (ADR 0044): which repository paths a declared generator
//! owns, how a change between two trees touches them, and whether a recorded
//! regeneration on the exact candidate tree reproduces them.
//!
//! The generator runs as an ordinary approved verifier. It writes its outputs
//! outside the read-only checkout and prints a `sha256sum` manifest of them on
//! stdout; the comparison with the candidate tree happens here, from the
//! receipt, so it is repeatable without running the generator again.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::repository::{
    Binding, Change, POLICY, RepositoryView, validate_path, validate_verifier_id,
};

/// Prefix of the verifier id synthesized for each declaration.
pub const VERIFIER_PREFIX: &str = "generated.";
pub const MAX_DECLARATIONS: usize = 64;
const MAX_PATHS: usize = 128;
const MAX_MANIFEST_ENTRIES: usize = 4096;
const MAX_MARKER: usize = 256;
/// Owned files above this size are compared as unavailable.
pub const OUTPUT_FILE_LIMIT: usize = 16 * 1024 * 1024;
/// Separates an owned path from a region number in manifest and comparison
/// paths: `client/api.py#region-2` is the second generated region.
pub const REGION_SEPARATOR: &str = "#region-";

/// One `[[generated]]` entry of the repository policy: the outputs a generator
/// owns, the sources it reads, and the command that regenerates them.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub id: String,
    /// Repository paths or directories the generator owns.
    pub outputs: Vec<String>,
    /// Repository paths or directories the generator reads. An output listed
    /// here too is a preimage: an earlier output the generator consumes.
    pub sources: Vec<String>,
    /// Runs in the verifier runner against the exact candidate tree and prints
    /// a `sha256sum` manifest of the regenerated outputs, with paths relative
    /// to the repository root.
    pub argv: Vec<String>,
    /// Owned files mix maintained text with generated regions between these
    /// marker lines. Only the regions belong to the generator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regions: Option<Markers>,
}

/// A line containing `begin` opens a generated region and the next line
/// containing `end` closes it; the marker lines themselves are maintained.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Markers {
    pub begin: String,
    pub end: String,
}

/// An owned file split at its markers.
#[derive(Debug, PartialEq, Eq)]
pub struct Regions {
    /// Bodies of the generated regions, in order.
    pub generated: Vec<String>,
    /// Everything else, marker lines included.
    pub maintained: String,
}

impl Markers {
    /// Split TEXT at the markers; `None` when they do not pair up.
    pub fn split(&self, text: &str) -> Option<Regions> {
        let mut regions = Regions {
            generated: Vec::new(),
            maintained: String::new(),
        };
        let mut open: Option<String> = None;
        for line in text.split_inclusive('\n') {
            match open.as_mut() {
                None if line.contains(&self.end) => return None,
                None => {
                    if line.contains(&self.begin) {
                        open = Some(String::new());
                    }
                    regions.maintained.push_str(line);
                }
                Some(_) if line.contains(&self.begin) => return None,
                Some(body) if !line.contains(&self.end) => body.push_str(line),
                Some(_) => {
                    regions.generated.extend(open.take());
                    regions.maintained.push_str(line);
                }
            }
        }
        open.is_none().then_some(regions)
    }

    fn validate(&self) -> Result<()> {
        for marker in [&self.begin, &self.end] {
            if marker.trim().is_empty() || marker.len() > MAX_MARKER || marker.contains('\n') {
                return Err("generated region markers must be short single lines".into());
            }
        }
        if self.begin.contains(&self.end) || self.end.contains(&self.begin) {
            return Err("generated region markers must not contain each other".into());
        }
        Ok(())
    }

    /// Digests of each generated region of BYTES, keyed `path#region-N` from
    /// one; a single `None` entry when the file does not split.
    pub fn digests(&self, path: &str, bytes: &[u8]) -> BTreeMap<String, Option<String>> {
        match std::str::from_utf8(bytes)
            .ok()
            .and_then(|text| self.split(text))
        {
            Some(regions) => regions
                .generated
                .iter()
                .enumerate()
                .map(|(index, body)| {
                    (
                        format!("{path}{REGION_SEPARATOR}{}", index + 1),
                        Some(sha256_hex(body.as_bytes())),
                    )
                })
                .collect(),
            None => BTreeMap::from([(format!("{path}{REGION_SEPARATOR}1"), None)]),
        }
    }

    /// Which part of an owned file a change touched.
    fn scope(&self, base: Option<&[u8]>, candidate: Option<&[u8]>) -> RegionScope {
        let split = |bytes: Option<&[u8]>| {
            bytes
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .and_then(|text| self.split(text))
        };
        match (split(base), split(candidate)) {
            (Some(base), Some(candidate)) => match (
                base.generated == candidate.generated,
                base.maintained == candidate.maintained,
            ) {
                (true, false) => RegionScope::Maintained,
                (false, true) => RegionScope::Generated,
                (false, false) => RegionScope::Both,
                (true, true) => RegionScope::Unresolved,
            },
            _ => RegionScope::Unresolved,
        }
    }
}

/// The regeneration contract a synthesized verifier carries.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Regeneration {
    pub format: ManifestFormat,
    pub outputs: Vec<String>,
    /// Owned files carry generated regions, and the manifest reports each
    /// region's digest as well as the whole file's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regions: Option<Markers>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ManifestFormat {
    Sha256sum,
}

impl Declaration {
    pub fn verifier_id(&self) -> String {
        format!("{VERIFIER_PREFIX}{}", self.id)
    }

    /// The verify-stage binding that runs this generator under the policy's
    /// execution authority.
    pub fn binding(&self) -> Binding {
        let mut path_prefixes = self.sources.clone();
        path_prefixes.extend(self.outputs.iter().cloned());
        path_prefixes.sort();
        path_prefixes.dedup();
        Binding {
            id: self.verifier_id(),
            stage: "verify".to_owned(),
            path_prefixes,
            argv: self.argv.clone(),
            criterion: format!("{POLICY}#{}", self.verifier_id()),
            case_report: None,
            metric_report: None,
            dependency_report: None,
            syntax_report: None,
            fresh_execution: false,
            resources: None,
            regeneration: Some(Box::new(Regeneration {
                format: ManifestFormat::Sha256sum,
                outputs: self.outputs.clone(),
                regions: self.regions.clone(),
            })),
        }
    }

    fn owns(&self, path: &str) -> bool {
        under(path, &self.outputs)
    }

    fn reads(&self, path: &str) -> bool {
        path == POLICY || under(path, &self.sources)
    }
}

/// Validate the declarations of one policy file.
pub fn validate(declarations: &[Declaration]) -> Result<()> {
    if declarations.len() > MAX_DECLARATIONS {
        return Err("generated declaration count exceeds the policy limit".into());
    }
    let mut ids = BTreeSet::new();
    for declaration in declarations {
        validate_verifier_id(&declaration.verifier_id())?;
        if !ids.insert(declaration.id.as_str()) {
            return Err(format!("duplicate generated declaration {}", declaration.id).into());
        }
        if declaration.outputs.is_empty() || declaration.sources.is_empty() {
            return Err(format!(
                "generated declaration {} needs outputs and sources",
                declaration.id
            )
            .into());
        }
        if declaration.outputs.len() + declaration.sources.len() > MAX_PATHS {
            return Err("generated path count exceeds the policy limit".into());
        }
        for path in declaration.outputs.iter().chain(&declaration.sources) {
            validate_path(path)?;
        }
        if let Some(markers) = &declaration.regions {
            markers.validate()?;
        }
        if declaration.outputs.iter().any(|path| path == POLICY) {
            return Err("the repository policy cannot be a generated output".into());
        }
        declaration.binding().validate()?;
    }
    for (index, first) in declarations.iter().enumerate() {
        for second in &declarations[index + 1..] {
            if first.outputs.iter().any(|output| {
                second.outputs.iter().any(|other| {
                    Path::new(output).starts_with(other) || Path::new(other).starts_with(output)
                })
            }) {
                return Err(format!(
                    "generated declarations {} and {} own overlapping outputs",
                    first.id, second.id
                )
                .into());
            }
        }
    }
    Ok(())
}

fn under(path: &str, prefixes: &[String]) -> bool {
    prefixes
        .iter()
        .any(|prefix| Path::new(path).starts_with(prefix))
}

/// How a change between two trees touches the declared generators.
#[derive(Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Classification {
    pub changes: Vec<ClassifiedChange>,
    pub findings: Vec<Finding>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct ClassifiedChange {
    pub path: String,
    pub status: String,
    pub declaration: String,
    pub role: Role,
    /// For a modified output of a declaration with regions: which part the
    /// change touched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<RegionScope>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RegionScope {
    /// Only maintained text changed; every generated region is identical.
    Maintained,
    Generated,
    Both,
    /// Either side is unreadable or its markers do not pair up.
    Unresolved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    GeneratedOutput,
    GenerationSource,
    /// An output the generator also reads.
    PreimageOutput,
    /// An owned file whose change stays inside maintained text.
    MaintainedRegion,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Finding {
    pub declaration: String,
    pub kind: FindingKind,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// Generated outputs changed while no source or generation policy did:
    /// the change belongs at the generator or its sources.
    HandEditedOutput,
    /// Sources or the generation policy changed: the outputs are evidence only
    /// after a regeneration on the candidate tree reproduces them.
    RegenerationRequired,
}

/// Classify CHANGES against DECLARATIONS read from the base policy. The policy
/// file itself counts as a source of every declaration, since it holds the
/// generator command.
/// SCOPE tells which region a modified owned file's change touched, for
/// declarations with regions.
pub fn classify(
    declarations: &[Declaration],
    changes: &[Change],
    scope: &dyn Fn(&Markers, &Change) -> RegionScope,
) -> Classification {
    let mut classification = Classification::default();
    for declaration in declarations {
        let mut edited = Vec::new();
        let mut inputs = Vec::new();
        for change in changes {
            let owned = declaration.owns(&change.path);
            let read = declaration.reads(&change.path);
            let region = declaration
                .regions
                .as_ref()
                .filter(|_| owned && change.status == "M")
                .map(|markers| scope(markers, change));
            let role = match (owned, read) {
                (true, true) => Role::PreimageOutput,
                (true, false) if region == Some(RegionScope::Maintained) => Role::MaintainedRegion,
                (true, false) => Role::GeneratedOutput,
                (false, true) => Role::GenerationSource,
                (false, false) => continue,
            };
            if read {
                inputs.push(change.path.clone());
            } else if role == Role::GeneratedOutput {
                edited.push(change.path.clone());
            }
            classification.changes.push(ClassifiedChange {
                path: change.path.clone(),
                status: change.status.clone(),
                declaration: declaration.id.clone(),
                role,
                region,
            });
        }
        let finding = |kind, paths| Finding {
            declaration: declaration.id.clone(),
            kind,
            paths,
        };
        if !inputs.is_empty() {
            classification
                .findings
                .push(finding(FindingKind::RegenerationRequired, inputs));
        } else if !edited.is_empty() {
            classification
                .findings
                .push(finding(FindingKind::HandEditedOutput, edited));
        }
    }
    classification
}

/// Classify the changes between two trees, reading owned files with regions
/// to tell maintained edits from generated ones.
pub fn classify_trees(
    repository: &dyn RepositoryView,
    declarations: &[Declaration],
    base: &str,
    candidate: &str,
    changes: &[Change],
) -> Result<Classification> {
    let objects = |tree: &str| -> Result<BTreeMap<String, String>> {
        if declarations
            .iter()
            .all(|declaration| declaration.regions.is_none())
        {
            return Ok(BTreeMap::new());
        }
        Ok(repository
            .entries(tree)?
            .into_iter()
            .filter(|entry| entry.is_regular())
            .map(|entry| (entry.path, entry.object))
            .collect())
    };
    let (before, after) = (objects(base)?, objects(candidate)?);
    let read = |objects: &BTreeMap<String, String>, path: &str| {
        objects
            .get(path)
            .and_then(|object| repository.blob(object, OUTPUT_FILE_LIMIT).ok())
    };
    Ok(classify(declarations, changes, &|markers, change| {
        markers.scope(
            read(&before, &change.path).as_deref(),
            read(&after, &change.path).as_deref(),
        )
    }))
}

/// Whether a regeneration reproduces the candidate's generated outputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    ReceiptMissing,
    AttemptPending,
    CommandUnsuccessful,
    /// The receipt holds no complete, well-formed manifest.
    RegenerationReportUnavailable,
    RegeneratedOutputsMatch,
    RegeneratedOutputsDiffer,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReceiptMissing => "receipt_missing",
            Self::AttemptPending => "attempt_pending",
            Self::CommandUnsuccessful => "command_unsuccessful",
            Self::RegenerationReportUnavailable => "regeneration_report_unavailable",
            Self::RegeneratedOutputsMatch => "regenerated_outputs_match",
            Self::RegeneratedOutputsDiffer => "regenerated_outputs_differ",
        }
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Check {
    pub verifier: String,
    pub subject: String,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    pub outputs: Vec<OutputComparison>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct OutputComparison {
    pub path: String,
    pub state: OutputState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regenerated_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_sha256: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputState {
    Matches,
    Differs,
    /// Regenerated, but absent from the candidate tree.
    MissingInCandidate,
    /// Present in the candidate under an owned path, but not regenerated: a
    /// stale or hand-added output.
    NotRegenerated,
    /// Regenerated outside the declared outputs.
    OutsideOwnership,
    /// The candidate file could not be read within the hashing limit.
    CandidateUnavailable,
    /// The candidate file has generated regions the manifest reports no
    /// digest for, so a stale region could pass unnoticed.
    RegionsNotReported,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Parse a `sha256sum` manifest into path and digest pairs.
pub fn parse_manifest(text: &str) -> Result<BTreeMap<String, String>> {
    let mut entries = BTreeMap::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let (digest, rest) = line.split_at_checked(64).ok_or("short manifest line")?;
        let path = rest
            .strip_prefix("  ")
            .or_else(|| rest.strip_prefix(" *"))
            .ok_or("manifest line needs two separators")?;
        let path = path.strip_prefix("./").unwrap_or(path);
        if let Some((file, region)) = path.split_once(REGION_SEPARATOR) {
            validate_path(file)?;
            if !region.parse::<usize>().is_ok_and(|number| number > 0) {
                return Err(format!("manifest region {path} needs a positive number").into());
            }
        } else {
            validate_path(path)?;
        }
        if !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err("manifest digest is not lowercase SHA-256 hex".into());
        }
        if entries.insert(path.to_owned(), digest.to_owned()).is_some() {
            return Err(format!("manifest lists {path} twice").into());
        }
        if entries.len() > MAX_MANIFEST_ENTRIES {
            return Err("manifest exceeds the entry limit".into());
        }
    }
    if entries.is_empty() {
        return Err("manifest lists no outputs".into());
    }
    Ok(entries)
}

/// Compare a regeneration manifest with the candidate's owned files, given as
/// path and digest (`None` when unreadable). With regions, the candidate also
/// lists each region as `path#region-N`.
pub fn compare(
    regeneration: &Regeneration,
    manifest: &BTreeMap<String, String>,
    candidate: &BTreeMap<String, Option<String>>,
) -> (Status, Vec<OutputComparison>) {
    let paths: BTreeSet<_> = manifest.keys().chain(candidate.keys()).collect();
    let outputs: Vec<_> = paths
        .into_iter()
        .map(|path| {
            let regenerated = manifest.get(path).cloned();
            let present = candidate.get(path).cloned();
            let file = path
                .split_once(REGION_SEPARATOR)
                .map_or(path.as_str(), |split| split.0);
            let reported = || {
                let prefix = format!("{file}{REGION_SEPARATOR}");
                manifest.keys().any(|key| key.starts_with(&prefix))
            };
            let state = match (&regenerated, &present) {
                _ if !under(file, &regeneration.outputs) => OutputState::OutsideOwnership,
                (None, Some(_)) if file != path.as_str() && !reported() => {
                    OutputState::RegionsNotReported
                }
                (Some(_), None) => OutputState::MissingInCandidate,
                (None, _) => OutputState::NotRegenerated,
                (Some(_), Some(None)) => OutputState::CandidateUnavailable,
                (Some(expected), Some(Some(actual))) if expected == actual => OutputState::Matches,
                (Some(_), Some(Some(_))) => OutputState::Differs,
            };
            OutputComparison {
                path: path.clone(),
                state,
                regenerated_sha256: regenerated,
                candidate_sha256: present.flatten(),
            }
        })
        .collect();
    let status = if outputs
        .iter()
        .all(|output| output.state == OutputState::Matches)
    {
        Status::RegeneratedOutputsMatch
    } else {
        Status::RegeneratedOutputsDiffer
    };
    (status, outputs)
}

/// What `generated` reports.
#[derive(Serialize, JsonSchema)]
pub struct Report {
    pub schema_version: u32,
    pub repository: PathBuf,
    pub base: String,
    pub candidate: String,
    /// The tree the declarations were read from: the run's approved policy
    /// tree, or the base tree without a run.
    pub policy_tree: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub declarations: Vec<Declaration>,
    #[serde(flatten)]
    pub classification: Classification,
    /// One entry per declaration when a run is selected.
    pub regenerations: Vec<Check>,
    pub diagnostics: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declaration() -> Declaration {
        Declaration {
            id: "client".to_owned(),
            outputs: vec!["gen".to_owned(), "schema/client.json".to_owned()],
            sources: vec![
                "api.yaml".to_owned(),
                "tools".to_owned(),
                "schema/client.json".to_owned(),
            ],
            argv: vec!["sh".to_owned(), "tools/gen.sh".to_owned()],
            regions: None,
        }
    }

    fn classify(declarations: &[Declaration], changes: &[Change]) -> Classification {
        super::classify(declarations, changes, &|_, _| RegionScope::Unresolved)
    }

    fn change(path: &str) -> Change {
        Change {
            status: "M".to_owned(),
            path: path.to_owned(),
        }
    }

    #[test]
    fn hand_edits_and_source_changes_are_distinguished() {
        let declarations = [declaration()];
        let hand = classify(&declarations, &[change("gen/client.py"), change("README")]);
        assert_eq!(hand.changes.len(), 1);
        assert_eq!(hand.changes[0].role, Role::GeneratedOutput);
        assert_eq!(hand.findings[0].kind, FindingKind::HandEditedOutput);
        assert_eq!(hand.findings[0].paths, ["gen/client.py"]);

        let regenerated = classify(
            &declarations,
            &[change("gen/client.py"), change("api.yaml")],
        );
        assert_eq!(regenerated.findings.len(), 1);
        assert_eq!(
            regenerated.findings[0].kind,
            FindingKind::RegenerationRequired
        );
        assert_eq!(regenerated.findings[0].paths, ["api.yaml"]);

        let preimage = classify(&declarations, &[change("schema/client.json")]);
        assert_eq!(preimage.changes[0].role, Role::PreimageOutput);
        assert_eq!(preimage.findings[0].kind, FindingKind::RegenerationRequired);

        let policy = classify(&declarations, &[change(POLICY), change("gen/x.py")]);
        assert_eq!(policy.findings[0].kind, FindingKind::RegenerationRequired);
        assert!(
            classify(&declarations, &[change("README")])
                .changes
                .is_empty()
        );
    }

    #[test]
    fn declarations_synthesize_a_valid_verifier_and_reject_overlap() {
        let declaration = declaration();
        validate(std::slice::from_ref(&declaration)).unwrap();
        let binding = declaration.binding();
        assert_eq!(binding.id, "generated.client");
        assert_eq!(binding.criterion, ".haydn.toml#generated.client");
        assert!(binding.covers_path("api.yaml") && binding.covers_path("gen/a.py"));
        let mut other = declaration.clone();
        other.id = "other".to_owned();
        other.outputs = vec!["gen/sub".to_owned()];
        assert!(validate(&[declaration.clone(), other]).is_err());
        let mut empty = declaration;
        empty.sources.clear();
        assert!(validate(&[empty]).is_err());
    }

    #[test]
    fn manifests_compare_with_candidate_outputs() {
        let a = sha256_hex(b"a\n");
        assert_eq!(
            a,
            "87428fc522803d31065e7bce3cf03fe475096631e5e07bbd7a0fde60c4cf25c7"
        );
        let manifest = parse_manifest(&format!(
            "{a}  gen/a.py\n{a} *./gen/b.py\n{a}  gen/new.py\n{a}  out/x\n"
        ))
        .unwrap();
        let candidate = BTreeMap::from([
            ("gen/a.py".to_owned(), Some(a.clone())),
            ("gen/b.py".to_owned(), Some(sha256_hex(b"b\n"))),
            ("gen/stale.py".to_owned(), Some(a.clone())),
        ]);
        let regeneration = declaration().binding().regeneration.unwrap();
        let (status, outputs) = compare(&regeneration, &manifest, &candidate);
        assert_eq!(status, Status::RegeneratedOutputsDiffer);
        let states: Vec<_> = outputs
            .iter()
            .map(|output| (output.path.as_str(), output.state))
            .collect();
        assert_eq!(
            states,
            [
                ("gen/a.py", OutputState::Matches),
                ("gen/b.py", OutputState::Differs),
                ("gen/new.py", OutputState::MissingInCandidate),
                ("gen/stale.py", OutputState::NotRegenerated),
                ("out/x", OutputState::OutsideOwnership),
            ]
        );
        let exact = BTreeMap::from([("gen/a.py".to_owned(), a.clone())]);
        let only = BTreeMap::from([("gen/a.py".to_owned(), Some(a.clone()))]);
        assert_eq!(
            compare(&regeneration, &exact, &only).0,
            Status::RegeneratedOutputsMatch
        );
        for malformed in [
            "",
            "abc  gen/a.py",
            &format!("{a} gen/a.py"),
            &format!("{a}  ../x"),
        ] {
            assert!(parse_manifest(malformed).is_err(), "{malformed}");
        }
    }

    #[test]
    fn regions_separate_maintained_edits_from_stale_generated_text() {
        let markers = Markers {
            begin: "BEGIN GENERATED".to_owned(),
            end: "END GENERATED".to_owned(),
        };
        let file = |manual: &str, columns: &str| {
            format!("{manual}\n# BEGIN GENERATED\n{columns}\n# END GENERATED\n")
        };
        let base = file("def total(): ...", "COLUMNS = ['id']");
        let split = markers.split(&base).unwrap();
        assert_eq!(split.generated, ["COLUMNS = ['id']\n"]);
        assert!(split.maintained.contains("def total()"));
        for unbalanced in [
            "# END GENERATED\n",
            "# BEGIN GENERATED\n",
            "# BEGIN GENERATED\n# BEGIN GENERATED\n",
        ] {
            assert!(markers.split(unbalanced).is_none(), "{unbalanced}");
        }
        let manual = file("def total(): return 0", "COLUMNS = ['id']");
        let stale = file("def total(): ...", "COLUMNS = ['id', 'note']");
        let scope = |after: &str| markers.scope(Some(base.as_bytes()), Some(after.as_bytes()));
        assert_eq!(scope(&manual), RegionScope::Maintained);
        assert_eq!(scope(&stale), RegionScope::Generated);
        assert_eq!(scope(&file("x", "y")), RegionScope::Both);
        assert_eq!(scope("# BEGIN GENERATED\n"), RegionScope::Unresolved);

        let mut declaration = declaration();
        declaration.regions = Some(markers.clone());
        validate(std::slice::from_ref(&declaration)).unwrap();
        let classified = super::classify(
            std::slice::from_ref(&declaration),
            &[change("gen/client.py")],
            &|_, _| RegionScope::Maintained,
        );
        assert_eq!(classified.changes[0].role, Role::MaintainedRegion);
        assert_eq!(classified.changes[0].region, Some(RegionScope::Maintained));
        assert!(classified.findings.is_empty());
        let mut nested = declaration.clone();
        nested.regions = Some(Markers {
            begin: "GENERATED".to_owned(),
            end: "END GENERATED".to_owned(),
        });
        assert!(validate(&[nested]).is_err());

        // The regenerated file kept the manual edit and refreshed the region.
        let fresh = file("def total(): return 0", "COLUMNS = ['id', 'note']");
        let regeneration = declaration.binding().regeneration.unwrap();
        let candidate_of = |text: &str| {
            let mut candidate = markers.digests("gen/client.py", text.as_bytes());
            candidate.insert(
                "gen/client.py".to_owned(),
                Some(sha256_hex(text.as_bytes())),
            );
            candidate
        };
        let manifest = parse_manifest(
            &candidate_of(&fresh)
                .into_iter()
                .map(|(path, digest)| format!("{}  {path}\n", digest.unwrap()))
                .collect::<String>(),
        )
        .unwrap();
        assert!(manifest.contains_key("gen/client.py#region-1"));
        let states = |candidate: &BTreeMap<String, Option<String>>, manifest| {
            let (status, outputs) = compare(&regeneration, manifest, candidate);
            let states: Vec<_> = outputs
                .into_iter()
                .map(|output| (output.path, output.state))
                .collect();
            (status, states)
        };
        let (status, _) = states(&candidate_of(&fresh), &manifest);
        assert_eq!(status, Status::RegeneratedOutputsMatch);
        // A candidate that carries the manual edit forward with a stale region.
        let carried = file("def total(): return 0", "COLUMNS = ['id']");
        let (status, outputs) = states(&candidate_of(&carried), &manifest);
        assert_eq!(status, Status::RegeneratedOutputsDiffer);
        assert_eq!(
            outputs,
            [
                ("gen/client.py".to_owned(), OutputState::Differs),
                ("gen/client.py#region-1".to_owned(), OutputState::Differs),
            ]
        );
        // An observer reporting whole files only cannot vouch for the region.
        let mut whole = manifest.clone();
        whole.retain(|path, _| !path.contains(REGION_SEPARATOR));
        let (status, outputs) = states(&candidate_of(&fresh), &whole);
        assert_eq!(status, Status::RegeneratedOutputsDiffer);
        assert_eq!(outputs[1].1, OutputState::RegionsNotReported);
        for malformed in ["gen/a.py#region-0", "gen/a.py#region-x", "../a#region-1"] {
            let line = format!("{}  {malformed}", sha256_hex(b""));
            assert!(parse_manifest(&line).is_err(), "{malformed}");
        }
    }
}
