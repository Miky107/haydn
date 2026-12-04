//! LCOV tracefiles (ADR 0092): line coverage per file. Haydn intersects the
//! covered lines with the lines the change adds or changes, per touched
//! file, and holds the result to a bar. It knows the format, not the tool
//! or language that wrote it.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Context, Debt, Delta as AnyDelta, Improvements, Listing, Parts, Totals, lines};
use crate::Result;

/// Executions by instrumentable line, by the path the tracefile names.
#[derive(Debug)]
pub struct Report {
    files: BTreeMap<String, BTreeMap<u32, u64>>,
}

pub fn parse(text: &str) -> Result<Report> {
    let mut files: BTreeMap<String, BTreeMap<u32, u64>> = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut records = 0;
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if let Some(path) = line.strip_prefix("SF:") {
            if path.is_empty() {
                return Err(format!("line {}: an SF record names no file", index + 1).into());
            }
            records += 1;
            files.entry(path.to_owned()).or_default();
            current = Some(path.to_owned());
        } else if let Some(data) = line.strip_prefix("DA:") {
            let path = current
                .as_ref()
                .ok_or_else(|| format!("line {}: a DA record before any SF record", index + 1))?;
            let mut fields = data.split(',');
            let number = fields.next().and_then(|field| field.parse::<u32>().ok());
            // A hit count may be fractional or huge in the wild; saturate.
            let hits = fields
                .next()
                .and_then(|field| field.parse::<f64>().ok())
                .filter(|hits| *hits >= 0.0);
            let (Some(number), Some(hits)) = (number, hits) else {
                return Err(format!("line {}: malformed DA record {data:?}", index + 1).into());
            };
            *files
                .get_mut(path)
                .ok_or("a DA record names an unknown file")?
                .entry(number)
                .or_default() += hits as u64;
        } else if line == "end_of_record" {
            current = None;
        }
    }
    if records == 0 {
        return Err("an LCOV report holds at least one SF record".into());
    }
    Ok(Report { files })
}

impl Report {
    /// The lines of the file a tracefile path names: an exact match after
    /// dropping `./`, or an absolute path that ends with the repository path.
    fn lines_of(&self, path: &str) -> Option<&BTreeMap<u32, u64>> {
        self.files
            .iter()
            .find(|(named, _)| {
                let named = named.strip_prefix("./").unwrap_or(named);
                named == path || (named.starts_with('/') && named.ends_with(&format!("/{path}")))
            })
            .map(|(_, lines)| lines)
    }
}

/// How much of one touched file's changed lines the tests execute.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct FileCoverage {
    pub path: String,
    /// Changed lines that count: the instrumentable ones, or every changed
    /// line of a file the report does not name.
    pub lines: u64,
    pub covered: u64,
    /// The report has no record for this file, so it counts as 0%.
    pub absent: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Delta {
    pub files: Listing<FileCoverage>,
    pub lines: u64,
    pub covered: u64,
    /// The bar the percentage is held to.
    pub bar: f64,
}

/// A whole file whose lines cannot be told apart counts as one line.
const WHOLE: u32 = u32::MAX;

/// The coverage of the lines `changed` adds or changes.
pub fn patch(report: &Report, changed: &lines::Changed) -> Vec<FileCoverage> {
    changed
        .iter()
        .map(|(path, ranges)| {
            let Some(executions) = report.lines_of(path) else {
                let lines = ranges
                    .iter()
                    .map(|(start, end)| {
                        if *end == WHOLE {
                            1
                        } else {
                            u64::from(end - start) + 1
                        }
                    })
                    .sum();
                return FileCoverage {
                    path: path.clone(),
                    lines,
                    covered: 0,
                    absent: true,
                };
            };
            let touched: Vec<(&u32, &u64)> = executions
                .iter()
                .filter(|(line, _)| {
                    ranges
                        .iter()
                        .any(|(start, end)| *start <= **line && **line <= *end)
                })
                .collect();
            FileCoverage {
                path: path.clone(),
                lines: touched.len() as u64,
                covered: touched.iter().filter(|(_, hits)| **hits > 0).count() as u64,
                absent: false,
            }
        })
        .collect()
}

pub(super) fn compare(report: &Report, context: &Context<'_>) -> Parts {
    let files = patch(report, context.changed);
    let lines: u64 = files.iter().map(|file| file.lines).sum();
    let covered: u64 = files.iter().map(|file| file.covered).sum();
    let bar = context.bars.patch_coverage();
    let mut debts = Vec::new();
    if lines > 0 && (covered as f64) * 100.0 < bar * (lines as f64) {
        let percent = covered as f64 * 100.0 / lines as f64;
        let absent: Vec<&str> = files
            .iter()
            .filter(|file| file.absent)
            .map(|file| file.path.as_str())
            .collect();
        debts.push(Debt {
            id: "lcov:patch".to_owned(),
            unit: "changed lines".to_owned(),
            detail: format!(
                "{covered} of {lines} added or changed lines are covered ({percent:.1}%), below the bar {bar}%{}",
                if absent.is_empty() {
                    String::new()
                } else {
                    format!("; not in the report (0%): {}", absent.join(", "))
                }
            ),
            value: format!("{percent:.1}"),
        });
    }
    Parts {
        delta: AnyDelta::Lcov(Delta {
            files: Listing::new(files),
            lines,
            covered,
            bar,
        }),
        regressions: Vec::new(),
        debts,
        improvements: Improvements::default(),
        totals: Totals::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::Bars;

    const REPORT: &str = "TN:\nSF:src/a\nDA:1,1\nDA:2,0\nDA:3,4\nDA:10,0\nend_of_record\nSF:/ci/work/src/b\nDA:1,1\nend_of_record\n";

    fn changed(files: &[(&str, &[(u32, u32)])]) -> lines::Changed {
        files
            .iter()
            .map(|(path, ranges)| ((*path).to_owned(), ranges.to_vec()))
            .collect()
    }

    #[test]
    fn only_the_changed_instrumentable_lines_count() {
        let report = parse(REPORT).unwrap();
        let found = patch(&report, &changed(&[("src/a", &[(2, 3)])]));
        assert_eq!(
            found,
            [FileCoverage {
                path: "src/a".into(),
                lines: 2,
                covered: 1,
                absent: false
            }]
        );
    }

    #[test]
    fn an_absolute_tracefile_path_matches_by_its_ending() {
        let report = parse(REPORT).unwrap();
        let found = patch(&report, &changed(&[("src/b", &[(1, 1)])]));
        assert_eq!((found[0].lines, found[0].covered), (1, 1));
        // A suffix must be a whole path component.
        assert!(patch(&report, &changed(&[("rc/b", &[(1, 1)])]))[0].absent);
    }

    #[test]
    fn a_changed_file_the_report_lacks_counts_as_zero() {
        let report = parse(REPORT).unwrap();
        let found = patch(
            &report,
            &changed(&[("src/new", &[(1, 5)]), ("src/w", &[(1, u32::MAX)])]),
        );
        assert_eq!(
            (found[0].lines, found[0].covered, found[0].absent),
            (5, 0, true)
        );
        assert_eq!(found[1].lines, 1);
    }

    fn debts(changed: &lines::Changed, bars: &Bars) -> Vec<Debt> {
        let parts = compare(
            &parse(REPORT).unwrap(),
            &Context {
                changed,
                bars,
                quality: &Default::default(),
            },
        );
        parts.debts
    }

    #[test]
    fn below_the_bar_is_a_debt_and_at_it_is_not() {
        let touched = changed(&[("src/a", &[(1, 3)])]);
        // 2 of 3 covered: 66.7%, under the default 80.
        let owed = debts(&touched, &Bars::default());
        assert_eq!(owed.len(), 1);
        assert_eq!(owed[0].id, "lcov:patch");
        assert_eq!(owed[0].value, "66.7");
        let lenient = Bars::new([("patch_coverage".to_owned(), 66.0)].into()).unwrap();
        assert!(debts(&touched, &lenient).is_empty());
        let covered = changed(&[("src/a", &[(1, 1)])]);
        assert!(debts(&covered, &Bars::default()).is_empty());
    }

    #[test]
    fn a_change_that_adds_no_lines_owes_nothing() {
        assert!(debts(&changed(&[]), &Bars::default()).is_empty());
    }

    #[test]
    fn malformed_reports_are_refused() {
        assert!(parse("").is_err());
        assert!(parse("DA:1,1\n").is_err());
        assert!(parse("SF:a\nDA:x,1\n").is_err());
    }
}
