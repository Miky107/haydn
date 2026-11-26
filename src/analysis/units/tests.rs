use super::*;
use haydn_analysis::syntax_protocol::Grammar;

/// Each source line `kind name digest exported shape signature` declares one unit;
/// `.rs` files are supported, the text `broken` fails to parse.
struct Fixture {
    trees: BTreeMap<(&'static str, &'static str), &'static str>,
    lie: bool,
}

impl SnapshotReader for Fixture {
    fn text_sources(&self, tree: &str, paths: &[&str]) -> Result<Vec<(String, Option<String>)>> {
        Ok(paths
            .iter()
            .map(|path| {
                let text = self
                    .trees
                    .iter()
                    .find(|((t, p), _)| *t == tree && p == path);
                ((*path).to_owned(), text.map(|(_, text)| (*text).to_owned()))
            })
            .collect())
    }
}

impl UnitProvider for Fixture {
    fn identity(&self) -> Provider {
        Provider {
            id: "fixture".into(),
            version: "1".into(),
            method: "units".into(),
            parser: "fixture".into(),
        }
    }

    fn dialect(&self, path: &str) -> Option<Dialect> {
        path.ends_with(".rs").then_some(Dialect::Rust)
    }

    fn grammar(&self, _: Dialect) -> (&'static str, &'static str) {
        ("grammar", "1")
    }

    fn extract(&self, request: &units::Request) -> Result<units::Response> {
        let files = request.files.iter().map(|file| {
            let mut units = Vec::new();
            let coverage = match &file.source {
                Source::Text { text } if text == "broken" => Coverage::SyntaxError,
                Source::Text { text } => {
                    let mut start = 0;
                    for (line, row) in text.split('\n').enumerate() {
                        let fields: Vec<&str> = row.splitn(6, ' ').collect();
                        if let [kind, name, digest, exported, shape, signature] = fields[..] {
                            let shape: Vec<u32> = shape
                                .split(',')
                                .filter_map(|value| value.parse().ok())
                                .collect();
                            units.push(Unit {
                                symbol: name.split("::").map(str::to_owned).collect(),
                                kind: if kind == "fn" {
                                    UnitKind::Function
                                } else {
                                    UnitKind::Type
                                },
                                span: Span {
                                    start_byte: start,
                                    end_byte: start + row.len(),
                                    start_line: line + 1,
                                    end_line: line + 1,
                                },
                                exported: exported == "pub",
                                signature: signature.to_owned(),
                                digest: digest.to_owned(),
                                size: if self.lie { 0 } else { shape.len() * 10 },
                                shape,
                            });
                        }
                        start += row.len() + 1;
                    }
                    Coverage::Parsed
                }
                Source::Unavailable => Coverage::SourceUnavailable,
                Source::Absent => Coverage::Absent,
            };
            FileUnits {
                path: file.path.clone(),
                dialect: Some(Dialect::Rust),
                grammar: Some(Grammar {
                    package: "grammar".into(),
                    version: if self.lie { "2" } else { "1" }.into(),
                    abi_version: 15,
                }),
                coverage,
                units,
            }
        });
        Ok(units::Response {
            schema_version: VERSION,
            provider: self.identity(),
            tree: request.tree.clone(),
            files: files.collect(),
        })
    }
}

fn change(status: &str, path: &str) -> Change {
    Change {
        status: status.into(),
        path: path.into(),
    }
}

fn subject<'a>(changes: &'a [Change]) -> Comparison<'a> {
    Comparison {
        repository: Path::new("/repo"),
        baseline: "base",
        candidate: "head",
        changes,
    }
}

fn fixture(files: &[((&'static str, &'static str), &'static str)]) -> Fixture {
    Fixture {
        trees: files.iter().copied().collect(),
        lie: false,
    }
}

#[test]
fn surface_lists_exported_changes_only_where_both_sides_parse() {
    let repo = fixture(&[
        (
            ("base", "a.rs"),
            "fn load d1 pub 1 fn load(a)\nfn keep d2 pub 1 fn keep()\nfn gone d3 pub 1 fn gone()\nfn hide d4 pub 1 fn hide()\nfn private d5 priv 1 fn private()",
        ),
        (
            ("head", "a.rs"),
            "fn load d1 pub 1 fn load(a, b)\nfn keep d9 pub 1 fn keep()\nfn hide d4 priv 1 fn hide()\nfn private d6 priv 1 fn private(x)\nfn new d7 pub 1 fn new()",
        ),
        (("base", "b.rs"), "fn x d1 pub 1 fn x()"),
        (("head", "b.rs"), "broken"),
        (("head", "c.rs"), "type C d1 pub 1 struct C"),
        (("head", "n.txt"), "text"),
    ]);
    let changes = [
        change("M", "a.rs"),
        change("M", "b.rs"),
        change("A", "c.rs"),
        change("A", "n.txt"),
    ];
    let report = surface(&repo, &repo, subject(&changes));
    assert_eq!(report.diagnostic, None);
    let found: Vec<_> = report
        .changes
        .iter()
        .map(|change| {
            (
                change.path.as_str(),
                change.symbol.join("::"),
                serde_json::to_string(&change.change).unwrap(),
            )
        })
        .collect();
    let expected = [
        ("a.rs", "gone", "\"removed\""),
        ("a.rs", "hide", "\"unexported\""),
        ("a.rs", "load", "\"signature_changed\""),
        ("a.rs", "new", "\"added\""),
        ("c.rs", "C", "\"added\""),
    ];
    assert_eq!(
        found,
        expected.map(|(path, symbol, change)| (path, symbol.to_owned(), change.to_owned()))
    );
    let coverage: Vec<_> = report
        .files
        .iter()
        .map(|file| (file.before, file.after))
        .collect();
    assert!(
        coverage
            == [
                (Coverage::Parsed, Coverage::Parsed),
                (Coverage::Parsed, Coverage::SyntaxError),
                (Coverage::Absent, Coverage::Parsed),
                (Coverage::Absent, Coverage::GrammarUnavailable),
            ]
    );
}

#[test]
fn overloads_compare_as_signature_multisets() {
    let repo = fixture(&[
        (("base", "a.rs"), "fn f d1 pub 1 f(a)\nfn f d2 pub 1 f(b)"),
        (
            ("head", "a.rs"),
            "fn f d1 pub 1 f(a)\nfn f d3 pub 1 f(c)\nfn f d4 pub 1 f(a)",
        ),
    ]);
    let changes = [change("M", "a.rs")];
    let report = surface(&repo, &repo, subject(&changes));
    let found: Vec<_> = report
        .changes
        .iter()
        .map(|change| {
            (
                serde_json::to_string(&change.change).unwrap(),
                change
                    .before
                    .as_ref()
                    .or(change.after.as_ref())
                    .unwrap()
                    .signature
                    .clone(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("\"removed\"".to_owned(), "f(b)".to_owned()),
            ("\"added\"".to_owned(), "f(c)".to_owned()),
            ("\"added\"".to_owned(), "f(a)".to_owned()),
        ]
    );
}

#[test]
fn inconsistent_provider_responses_become_diagnostics() {
    let mut repo = fixture(&[(("head", "a.rs"), "fn f d1 pub 1 f()")]);
    repo.lie = true;
    let changes = [change("A", "a.rs")];
    let report = surface(&repo, &repo, subject(&changes));
    assert!(report.changes.is_empty());
    assert_eq!(
        report.diagnostic.as_deref(),
        Some("unit response has an inconsistent file result")
    );
}

fn settings(threshold: f64, max_files: usize) -> Settings {
    Settings {
        threshold,
        min_size: 30,
        max_files,
    }
}

#[test]
fn similar_scores_new_units_against_the_candidate_tree() {
    let repo = fixture(&[
        (("base", "src/new.rs"), "fn old d1 pub 1,2,3,4 fn old()"),
        (
            ("head", "src/new.rs"),
            "fn old d1 pub 1,2,3,4 fn old()\nfn copy d2 pub 1,2,3,4,5 fn copy()\nfn tiny d3 pub 1,2 fn tiny()",
        ),
        (
            ("head", "src/owner.rs"),
            "fn owner d4 pub 1,2,3,4,5 fn owner()\nfn near d5 pub 1,2,3,4,6 fn near()",
        ),
        (("head", "lib/far.rs"), "fn far d6 pub 1,2,3,4,5,6 fn far()"),
        (("head", "lib/broken.rs"), "broken"),
        (("head", "zz/skip.rs"), "fn skip d7 pub 1,2,3,4,5 fn skip()"),
    ]);
    let changes = [change("M", "src/new.rs")];
    let tracked = [
        "lib/broken.rs",
        "lib/far.rs",
        "src/new.rs",
        "src/owner.rs",
        "x.txt",
        "zz/skip.rs",
    ]
    .map(str::to_owned);
    let report = similar(
        &repo,
        &repo,
        subject(&changes),
        &tracked[..],
        &Settings {
            min_size: 30,
            ..settings(0.6, 3)
        },
    );
    assert_eq!(report.diagnostic, None);
    let scope = &report.scope;
    assert_eq!(
        (
            scope.eligible_files,
            scope.omitted_files,
            scope.parsed_files
        ),
        (5, 1, 3)
    );
    assert_eq!(scope.incomplete.len(), 1);
    assert_eq!(scope.small_subjects.len(), 1);
    assert_eq!(report.subjects.len(), 1);
    let subject = &report.subjects[0];
    assert_eq!(
        (subject.unit.symbol.join(""), subject.change),
        ("copy".to_owned(), SubjectChange::Added)
    );
    let matches: Vec<_> = subject
        .matches
        .iter()
        .map(|found| (found.unit.path.as_str(), found.shared, found.union))
        .collect();
    assert_eq!(
        matches,
        [
            ("src/owner.rs", 5, 5),
            ("lib/far.rs", 5, 6),
            ("src/new.rs", 4, 5),
            ("src/owner.rs", 4, 6),
        ]
    );
    assert!(matches!(
        subject.matches[0].placement,
        Placement::SameDirectory
    ));
    assert!(matches!(subject.matches[1].placement, Placement::Elsewhere));
    assert!(matches!(subject.matches[2].placement, Placement::SameFile));
    assert!(matches!(
        subject.matches[2].baseline,
        BaselineState::Unchanged
    ));
}

#[test]
fn overlap_counts_shared_and_union() {
    assert_eq!(overlap(&[1, 2, 3], &[2, 3, 4, 5]), (2, 5));
    assert_eq!(overlap(&[], &[]), (0, 0));
}
