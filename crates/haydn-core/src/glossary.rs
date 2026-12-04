//! The project's glossary (ADR 0100): a term, its definition and the aliases
//! to avoid. Haydn keeps it in its own home, never in the repository, and
//! only warns: text a run writes that uses an avoided alias gets a message
//! naming the term to use. Code is never read, because identifiers depend
//! on the language.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Result;

const TERM_LIMIT: usize = 80;
const DEFINITION_LIMIT: usize = 500;
const MAX_ALIASES: usize = 32;
const MAX_TERMS: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Term {
    pub term: String,
    pub definition: String,
    /// Words that mean this term and are not to be used.
    #[serde(default)]
    pub avoid: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Glossary {
    #[serde(default, rename = "term")]
    pub terms: Vec<Term>,
}

/// An avoided alias found in a text, and the term to use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Warning {
    pub alias: String,
    pub use_term: String,
}

impl Warning {
    pub fn message(&self) -> String {
        format!(
            "glossary: \"{}\" is an avoided alias; use \"{}\"",
            self.alias, self.use_term
        )
    }
}

fn plain(value: &str, limit: usize) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= limit
        && !value.chars().any(char::is_control)
}

/// Lowercase, with every run of whitespace one space, so a match ignores
/// case and line breaks.
fn normal(text: &str) -> String {
    text.split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn word_char(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// Whether `alias` (already normal) stands in `text` (already normal) as
/// whole words.
fn contains_words(text: &str, alias: &str) -> bool {
    let mut from = 0;
    while let Some(found) = text[from..].find(alias) {
        let start = from + found;
        let end = start + alias.len();
        let before = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !word_char(c));
        let after = text[end..].chars().next().is_none_or(|c| !word_char(c));
        if before && after {
            return true;
        }
        from = start + text[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

impl Glossary {
    pub fn parse(text: &str) -> Result<Self> {
        let glossary: Self = toml::from_str(text)?;
        glossary.check()?;
        Ok(glossary)
    }

    pub fn to_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Terms are unique, and an alias is not a term and belongs to one.
    fn check(&self) -> Result<()> {
        if self.terms.len() > MAX_TERMS {
            return Err(format!("a glossary holds at most {MAX_TERMS} terms").into());
        }
        let mut names = BTreeSet::new();
        for term in &self.terms {
            if !plain(&term.term, TERM_LIMIT) || !plain(&term.definition, DEFINITION_LIMIT) {
                return Err(format!(
                    "a term is 1 to {TERM_LIMIT} printable characters and its definition 1 to {DEFINITION_LIMIT}"
                )
                .into());
            }
            if !names.insert(normal(&term.term)) {
                return Err(format!("the term {:?} appears twice", term.term).into());
            }
        }
        let mut aliases = BTreeSet::new();
        for term in &self.terms {
            if term.avoid.len() > MAX_ALIASES {
                return Err(format!("a term avoids at most {MAX_ALIASES} aliases").into());
            }
            for alias in &term.avoid {
                if !plain(alias, TERM_LIMIT) {
                    return Err(
                        format!("an alias is 1 to {TERM_LIMIT} printable characters").into(),
                    );
                }
                let alias = normal(alias);
                if names.contains(&alias) {
                    return Err(format!("the alias {alias:?} is itself a term").into());
                }
                if !aliases.insert(alias.clone()) {
                    return Err(format!("the alias {alias:?} is avoided for two terms").into());
                }
            }
        }
        Ok(())
    }

    /// Add a term, or replace the one of that name.
    pub fn add(&mut self, term: Term) -> Result<()> {
        let mut grown = self.clone();
        let key = normal(&term.term);
        match grown
            .terms
            .iter()
            .position(|held| normal(&held.term) == key)
        {
            Some(at) => grown.terms[at] = term,
            None => grown.terms.push(term),
        }
        grown.check()?;
        *self = grown;
        Ok(())
    }

    /// Every avoided alias in `text`, once each, and the term to use. Only
    /// text that is not code is passed in.
    pub fn warnings(&self, text: &str) -> Vec<Warning> {
        let text = normal(text);
        let mut found = Vec::new();
        for term in &self.terms {
            for alias in &term.avoid {
                if contains_words(&text, &normal(alias)) {
                    found.push(Warning {
                        alias: alias.clone(),
                        use_term: term.term.clone(),
                    });
                }
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glossary() -> Glossary {
        let mut glossary = Glossary::default();
        glossary
            .add(Term {
                term: "workspace".to_owned(),
                definition: "A checkout and its run state.".to_owned(),
                avoid: vec!["project".to_owned(), "work tree".to_owned()],
            })
            .unwrap();
        glossary
    }

    #[test]
    fn an_avoided_alias_names_the_term_to_use() {
        let found = glossary().warnings("Open the Project before the run");
        assert_eq!(
            found,
            vec![Warning {
                alias: "project".to_owned(),
                use_term: "workspace".to_owned()
            }]
        );
        assert!(found[0].message().contains("use \"workspace\""));
    }

    #[test]
    fn a_match_is_whole_words_ignoring_case_and_line_breaks() {
        let glossary = glossary();
        assert!(
            glossary
                .warnings("projects and subprojects, project_id")
                .is_empty()
        );
        assert_eq!(glossary.warnings("a WORK\n  tree here").len(), 1);
        assert_eq!(glossary.warnings("(project) and project.").len(), 1);
        assert!(glossary.warnings("the workspace").is_empty());
    }

    #[test]
    fn an_alias_is_reported_once_however_often_it_appears() {
        assert_eq!(glossary().warnings("project project project").len(), 1);
    }

    #[test]
    fn an_alias_cannot_be_a_term_or_belong_to_two() {
        let mut glossary = glossary();
        let clash = |term: &str, avoid: &[&str]| Term {
            term: term.to_owned(),
            definition: "d".to_owned(),
            avoid: avoid.iter().map(|alias| (*alias).to_owned()).collect(),
        };
        assert!(glossary.add(clash("run", &["Workspace"])).is_err());
        assert!(glossary.add(clash("run", &["PROJECT"])).is_err());
        assert!(glossary.add(clash("workspace", &["project"])).is_ok());
        assert_eq!(glossary.terms.len(), 1);
    }

    #[test]
    fn the_glossary_reads_back_what_it_wrote() {
        let glossary = glossary();
        assert_eq!(
            Glossary::parse(&glossary.to_toml().unwrap()).unwrap(),
            glossary
        );
        assert!(Glossary::parse("[[term]]\nterm = \"a\"\ndefinition = \"d\"\nbogus = 1").is_err());
    }

    #[test]
    fn a_term_added_again_replaces_its_definition() {
        let mut glossary = glossary();
        glossary
            .add(Term {
                term: "Workspace".to_owned(),
                definition: "Changed.".to_owned(),
                avoid: Vec::new(),
            })
            .unwrap();
        assert_eq!(glossary.terms.len(), 1);
        assert!(glossary.warnings("project").is_empty());
    }
}
