//! Checking a ticket before it is published (ADR 0053): the sections another
//! agent needs, acceptance criteria that each name their proof, and cited
//! locations that exist on the tree. Whether the content is right stays a
//! judgment; whether it is complete and points at real code is computed.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::Serialize;

use crate::Result;
use crate::repository::{RepositoryView, validate_path};

/// The sections, in the order the ticket playbook writes them.
pub const SECTIONS: [&str; 6] = [
    "Outcome",
    "Current behavior",
    "Scope",
    "Acceptance criteria",
    "Blocked by",
    "Decisions and risks",
];

const CITED_FILE_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Serialize, JsonSchema)]
pub struct TicketCheck {
    pub schema_version: u32,
    pub tree: String,
    pub ok: bool,
    pub problems: Vec<Problem>,
    /// Criterion identifiers, to become run criteria with the same names.
    pub criteria: Vec<String>,
    /// `path:line` citations that resolved.
    pub citations: usize,
}

#[derive(Serialize, JsonSchema)]
pub struct Problem {
    pub line: usize,
    pub problem: String,
}

pub fn check(repository: &dyn RepositoryView, reference: &str, text: &str) -> Result<TicketCheck> {
    let tree = repository.tree(reference)?;
    let mut problems = Vec::new();
    let mut problem = |line: usize, text: String| {
        problems.push(Problem {
            line,
            problem: text,
        })
    };
    let headings: Vec<(usize, &str)> = text
        .lines()
        .enumerate()
        .filter_map(|(index, line)| Some((index + 1, line.strip_prefix("## ")?.trim())))
        .collect();
    for section in SECTIONS {
        if !headings
            .iter()
            .any(|(_, heading)| heading.eq_ignore_ascii_case(section))
        {
            problem(0, format!("missing the `## {section}` section"));
        }
    }
    let section_of = |line: usize| {
        headings
            .iter()
            .rev()
            .find(|(start, _)| *start <= line)
            .map(|(_, heading)| heading.to_ascii_lowercase())
    };
    let mut criteria = Vec::new();
    let mut seen = BTreeSet::new();
    let mut citations = 0;
    let entries = repository.entries(&tree)?;
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let section = section_of(number);
        if section.as_deref() == Some("acceptance criteria")
            && let Some(item) = line.trim_start().strip_prefix("- ")
        {
            let Some((id, rest)) = item.split_once(':') else {
                problem(
                    number,
                    "a criterion starts with its identifier, as `- A1: ...`".into(),
                );
                continue;
            };
            let id = id.trim().to_owned();
            if id.is_empty() || id.contains(char::is_whitespace) {
                problem(
                    number,
                    "a criterion identifier is one word, such as A1".into(),
                );
            } else if !seen.insert(id.clone()) {
                problem(number, format!("criterion {id} appears twice"));
            }
            match rest.split_once("Proof:") {
                Some((behavior, proof)) => {
                    if behavior.trim().len() < 8 {
                        problem(
                            number,
                            format!("criterion {id} states no observable behavior"),
                        );
                    }
                    if proof.trim().is_empty() {
                        problem(number, format!("criterion {id} names no proof"));
                    }
                }
                None => problem(
                    number,
                    format!(
                        "criterion {id} needs `Proof:` with the check and case, or who attests it"
                    ),
                ),
            }
            criteria.push(id);
        }
        for (path, cited) in cited_locations(line) {
            if validate_path(&path).is_err() {
                continue;
            }
            let Some(entry) = entries
                .iter()
                .find(|entry| entry.path == path && entry.is_regular())
            else {
                problem(
                    number,
                    format!("{path} is not a file on tree {}", short(&tree)),
                );
                continue;
            };
            let Some(last) = cited else {
                citations += 1;
                continue;
            };
            let lines = repository
                .blob(&entry.object, CITED_FILE_LIMIT)
                .map(|bytes| String::from_utf8_lossy(&bytes).lines().count())
                .unwrap_or(0);
            if last == 0 || last > lines {
                problem(
                    number,
                    format!("{path} has {lines} lines; line {last} does not exist"),
                );
            } else {
                citations += 1;
            }
        }
    }
    if criteria.is_empty() {
        problem(0, "no acceptance criterion".into());
    }
    Ok(TicketCheck {
        schema_version: 1,
        ok: problems.is_empty(),
        tree,
        problems,
        criteria,
        citations,
    })
}

fn short(tree: &str) -> &str {
    tree.get(..12).unwrap_or(tree)
}

/// `path:line` or `path:first-last` in backticks, with the last line cited.
fn cited_locations(line: &str) -> Vec<(String, Option<usize>)> {
    line.split('`')
        .skip(1)
        .step_by(2)
        .filter_map(|quoted| {
            let (path, lines) = match quoted.rsplit_once(':') {
                Some((path, lines))
                    if !lines.is_empty()
                        && lines.chars().all(|c| c.is_ascii_digit() || c == '-') =>
                {
                    let last = lines.rsplit('-').next()?.parse().ok()?;
                    (path, Some(last))
                }
                _ => (quoted, None),
            };
            // Only what looks like a repository file: a slash or an extension, no spaces.
            let plausible = !path.contains(char::is_whitespace)
                && (path.contains('/') || path.contains('.'))
                && !path.starts_with('-')
                && !path.contains("://");
            (plausible && lines.is_some()).then(|| (path.to_owned(), lines))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_backticked_locations_with_lines_are_checked() {
        assert_eq!(
            cited_locations("see `src/cart.py:4` and `cart.py:2-9`, not `npm test` or `a b:1`"),
            [
                ("src/cart.py".to_owned(), Some(4)),
                ("cart.py".to_owned(), Some(9))
            ]
        );
    }
}
