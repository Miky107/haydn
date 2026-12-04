//! Research before acting (ADR 0080). A finding of the run journal names
//! where it came from: a pull request, a commit, a URL, or a line of a file.
//! Haydn checks the shape of that source and, where the repository can
//! answer, that it exists. It fetches nothing and wraps no tool the agent
//! researches with: pull requests, history, comments, documents and the web
//! stay the agent's to read.

use crate::Result;
use crate::repository::{RepositoryView, validate_path};

/// The words that describe the accepted sources, for the refusal.
pub const SHAPES: &str = "a pull request (owner/repo#N), a commit, a URL (https://...), path:line, or transcript:SESSION_ID";

/// The longest source kept.
const LIMIT: usize = 500;

/// A source, once its shape is known.
#[derive(Debug, PartialEq, Eq)]
pub enum Source<'a> {
    /// `owner/repo#N`, kept as given.
    Change(&'a str),
    /// A URL, kept as given.
    Url(&'a str),
    /// A line of a file of the current tree.
    Line { path: &'a str, line: u32 },
    /// An abbreviated or full commit name.
    Commit(&'a str),
    /// What an agent took from a host transcript (ADR 0086), kept as given.
    /// Recall calls it an agent summary until a record or a commit confirms it.
    Transcript(&'a str),
}

/// What a source looks like, without asking the repository.
pub fn parse(source: &str) -> std::result::Result<Source<'_>, String> {
    let shape = |reason: &str| format!("the source {source:?} {reason}; use {SHAPES}");
    if source.is_empty()
        || source.chars().count() > LIMIT
        || source.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(shape(
            "must be 1 to 500 characters without spaces or control characters",
        ));
    }
    if source.starts_with(crate::recall::TRANSCRIPT) {
        return crate::recall::transcript_source(source).map(Source::Transcript);
    }
    if let Some(rest) = source
        .strip_prefix("https://")
        .or_else(|| source.strip_prefix("http://"))
    {
        return if rest.is_empty() || rest.starts_with('/') {
            Err(shape("has no host"))
        } else {
            Ok(Source::Url(source))
        };
    }
    if let Some((slug, number)) = source.rsplit_once('#') {
        let word = |part: &str| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        };
        let mut parts = slug.split('/');
        let (owner, repo, extra) = (parts.next(), parts.next(), parts.next());
        if let (Some(owner), Some(repo), None) = (owner, repo, extra)
            && word(owner)
            && word(repo)
            && number.parse::<u64>().is_ok_and(|n| n > 0)
            && number.bytes().all(|b| b.is_ascii_digit())
        {
            return Ok(Source::Change(source));
        }
        return Err(shape("is not a pull request reference"));
    }
    if let Some((path, line)) = source.rsplit_once(':') {
        let Some(line) = line.parse::<u32>().ok().filter(|line| *line > 0) else {
            return Err(shape("names no line after the colon"));
        };
        validate_path(path).map_err(|error| shape(&error.to_string()))?;
        return Ok(Source::Line { path, line });
    }
    if (7..=64).contains(&source.len()) && source.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(Source::Commit(source));
    }
    Err(shape("is none of them"))
}

/// Check `source`: its shape, and for a commit and a `path:line` that the
/// repository has them. A pull request reference and a URL are kept as
/// given, because nothing here may reach the network; so is a transcript.
pub fn check(repository: &dyn RepositoryView, source: &str) -> Result<String> {
    match parse(source)? {
        Source::Change(given) | Source::Url(given) | Source::Transcript(given) => {
            Ok(given.to_owned())
        }
        Source::Commit(name) => {
            repository
                .commit(name)
                .map_err(|_| format!("the commit {name} does not exist in this repository"))?;
            Ok(name.to_owned())
        }
        Source::Line { path, line } => {
            let tree = repository.tree("HEAD")?;
            let entry = repository
                .entries(&tree)?
                .into_iter()
                .find(|entry| entry.path == path && entry.is_regular())
                .ok_or_else(|| format!("{path} is not a file of the current tree"))?;
            let bytes = repository.blob(&entry.object, 16 * 1024 * 1024)?;
            let lines =
                bytes.split(|b| *b == b'\n').count() - usize::from(bytes.last() == Some(&b'\n'));
            if (line as usize) > lines {
                return Err(
                    format!("{path} has {lines} line(s); line {line} does not exist").into(),
                );
            }
            Ok(source.to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_shape_is_recognized() {
        assert_eq!(parse("acme/tool#12"), Ok(Source::Change("acme/tool#12")));
        assert_eq!(
            parse("transcript:s-1"),
            Ok(Source::Transcript("transcript:s-1"))
        );
        assert!(parse("transcript:").is_err());
        assert_eq!(
            parse("https://example.org/a?b=1#frag"),
            Ok(Source::Url("https://example.org/a?b=1#frag"))
        );
        assert_eq!(
            parse("src/lib.rs:40"),
            Ok(Source::Line {
                path: "src/lib.rs",
                line: 40
            })
        );
        assert_eq!(parse("a1b2c3d"), Ok(Source::Commit("a1b2c3d")));
    }

    #[test]
    fn anything_else_names_the_shapes() {
        for bad in [
            "",
            "just words",
            "acme#1",
            "acme/tool#0",
            "acme/tool#x",
            "a/b/c#1",
            "src/lib.rs",
            "src/lib.rs:0",
            "src/lib.rs:x",
            "../x:1",
            "https://",
            "abc",
            "zzzzzzz",
        ] {
            let error = parse(bad).unwrap_err();
            assert!(error.contains("owner/repo#N"), "{bad}: {error}");
        }
    }
}
