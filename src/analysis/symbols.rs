//! Unit lists from a language server's document symbols (ADRs 0010, 0022
//! and 0023). The server's ranges keep its negotiated encoding; a byte span
//! is added only where the range maps onto the exact source it listed.

use schemars::JsonSchema;
use serde::Serialize;

use super::definitions::{Encoding, Range, offset_at};
use super::ports::{SnapshotReader, SymbolLister};
use crate::{Result, source::SourceLines, syntax_protocol::Span};

pub const VERSION: u32 = 1;
pub const METHOD: &str = "lsp_document_symbol_v1";
pub const MAX_SYMBOLS: usize = 4096;
const MAX_PARTS: usize = 32;

pub struct SymbolInput<'a> {
    pub tree: &'a str,
    pub path: &'a str,
    pub language: &'a str,
    pub text: &'a str,
}

pub struct SymbolObservation {
    pub server: String,
    pub version: String,
    pub encoding: Encoding,
    pub symbols: Vec<ServerSymbol>,
}

/// One document symbol, qualified by its enclosing symbols.
pub struct ServerSymbol {
    pub symbol: Vec<String>,
    pub kind: u32,
    pub range: Range,
}

#[derive(Serialize, JsonSchema)]
pub struct SymbolList {
    pub schema_version: u32,
    pub tree: String,
    pub path: String,
    pub method: &'static str,
    pub server: Option<ServerIdentity>,
    pub coverage: ListCoverage,
    pub units: Vec<ListedUnit>,
    pub diagnostic: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct ServerIdentity {
    pub name: String,
    pub version: String,
    pub encoding: Encoding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ListCoverage {
    Listed,
    /// Some ranges do not map onto the source; their spans stay unresolved.
    Partial,
    SourceUnavailable,
    ServerUnavailable,
}

#[derive(Serialize, JsonSchema)]
pub struct ListedUnit {
    pub symbol: Vec<String>,
    pub kind: ListedKind,
    /// The LSP `SymbolKind` as the server reported it.
    pub lsp_kind: u32,
    /// The server's range, in its negotiated encoding.
    pub range: Range,
    pub span: Option<Span>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ListedKind {
    Function,
    Type,
    Other,
}

impl ListedKind {
    fn of(kind: u32) -> Self {
        match kind {
            6 | 9 | 12 => Self::Function,
            5 | 10 | 11 | 23 => Self::Type,
            _ => Self::Other,
        }
    }
}

/// List the units of PATH on TREE as LISTER's server reports them.
pub fn list(
    lister: &dyn SymbolLister,
    snapshots: &dyn SnapshotReader,
    tree: &str,
    path: &str,
    language: &str,
) -> SymbolList {
    let mut list = SymbolList {
        schema_version: VERSION,
        tree: tree.to_owned(),
        path: path.to_owned(),
        method: METHOD,
        server: None,
        coverage: ListCoverage::SourceUnavailable,
        units: Vec::new(),
        diagnostic: None,
    };
    let text = match snapshots.text_sources(tree, &[path]) {
        Ok(sources) => sources
            .into_iter()
            .find(|(found, _)| found == path)
            .and_then(|(_, text)| text),
        Err(error) => {
            list.diagnostic = Some(error.to_string());
            return list;
        }
    };
    let Some(text) = text else {
        return list;
    };
    let input = SymbolInput {
        tree,
        path,
        language,
        text: &text,
    };
    let observation = match lister.list(&input).and_then(validate) {
        Ok(observation) => observation,
        Err(error) => {
            list.coverage = ListCoverage::ServerUnavailable;
            list.diagnostic = Some(error.to_string());
            return list;
        }
    };
    let lines = SourceLines::from_text(Some(&text));
    list.units = observation
        .symbols
        .into_iter()
        .map(|symbol| ListedUnit {
            span: span(&text, &lines, symbol.range, observation.encoding),
            kind: ListedKind::of(symbol.kind),
            lsp_kind: symbol.kind,
            symbol: symbol.symbol,
            range: symbol.range,
        })
        .collect();
    list.coverage = if list.units.iter().all(|unit| unit.span.is_some()) {
        ListCoverage::Listed
    } else {
        ListCoverage::Partial
    };
    list.server = Some(ServerIdentity {
        name: observation.server,
        version: observation.version,
        encoding: observation.encoding,
    });
    list
}

fn validate(observation: SymbolObservation) -> Result<SymbolObservation> {
    let invalid = |value: &str| {
        value.trim().is_empty() || value.len() > 1024 || value.chars().any(char::is_control)
    };
    if invalid(&observation.server) || invalid(&observation.version) {
        return Err("language server reported an invalid identity".into());
    }
    if observation.symbols.len() > MAX_SYMBOLS {
        return Err("language server listed more symbols than the limit".into());
    }
    if observation.symbols.iter().any(|symbol| {
        symbol.symbol.is_empty()
            || symbol.symbol.len() > MAX_PARTS
            || symbol.symbol.iter().any(|part| invalid(part))
    }) {
        return Err("language server listed an invalid symbol name".into());
    }
    Ok(observation)
}

fn span(text: &str, lines: &SourceLines<'_>, range: Range, encoding: Encoding) -> Option<Span> {
    let start_byte = offset_at(text, range.start, encoding)?;
    let end_byte = offset_at(text, range.end, encoding)?;
    let span = Span {
        start_byte,
        end_byte,
        start_line: lines.line_at(start_byte)?,
        end_line: lines.line_at(end_byte)?,
    };
    lines.slice(span).map(|_| span)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::definitions::Position;

    const SOURCE: &str = "class Store:\n    def save(self, row):\n        return \"\u{e9}\u{1f600}\"\n\ndef load(path):\n    return 1\n";

    struct Snapshot;

    impl SnapshotReader for Snapshot {
        fn text_sources(
            &self,
            tree: &str,
            paths: &[&str],
        ) -> Result<Vec<(String, Option<String>)>> {
            Ok(paths
                .iter()
                .map(|path| {
                    let text = (tree == "present").then(|| SOURCE.to_owned());
                    ((*path).to_owned(), text)
                })
                .collect())
        }
    }

    /// The fake adapter: a recorded observation in place of a server.
    struct Recorded(Vec<(&'static [&'static str], u32, [usize; 4])>);

    impl SymbolLister for Recorded {
        fn list(&self, input: &SymbolInput<'_>) -> Result<SymbolObservation> {
            assert_eq!((input.path, input.language), ("store.py", "python"));
            if self.0.is_empty() {
                return Err("server stopped".into());
            }
            let at = |line, character| Position { line, character };
            Ok(SymbolObservation {
                server: "recorded".into(),
                version: "1".into(),
                encoding: Encoding::Utf16,
                symbols: self
                    .0
                    .iter()
                    .map(|(symbol, kind, [a, b, c, d])| ServerSymbol {
                        symbol: symbol.iter().map(|part| (*part).to_owned()).collect(),
                        kind: *kind,
                        range: Range {
                            start: at(*a, *b),
                            end: at(*c, *d),
                        },
                    })
                    .collect(),
            })
        }
    }

    #[test]
    fn ranges_map_to_byte_spans_in_the_negotiated_encoding() {
        let lister = Recorded(vec![
            (&["Store"], 5, [0, 0, 2, 20]),
            (&["Store", "save"], 6, [1, 4, 2, 20]),
            (&["load"], 12, [4, 0, 5, 12]),
            (&["ghost"], 13, [9, 0, 9, 4]),
        ]);
        let list = list(&lister, &Snapshot, "present", "store.py", "python");
        assert_eq!(list.coverage, ListCoverage::Partial);
        let spans: Vec<_> = list.units.iter().map(|unit| unit.span).collect();
        let save = &SOURCE[spans[1].unwrap().start_byte..spans[1].unwrap().end_byte];
        assert!(save.starts_with("def save") && save.ends_with("\u{1f600}\""));
        assert_eq!(spans[0].unwrap().end_byte, spans[1].unwrap().end_byte);
        assert_eq!(
            (spans[2].unwrap().start_line, spans[2].unwrap().end_line),
            (5, 6)
        );
        assert!(spans[3].is_none());
        let kinds: Vec<_> = list.units.iter().map(|unit| unit.kind).collect();
        assert_eq!(
            kinds,
            [
                ListedKind::Type,
                ListedKind::Function,
                ListedKind::Function,
                ListedKind::Other
            ]
        );
    }

    #[test]
    fn missing_source_and_failed_server_stay_explicit() {
        let lister = Recorded(vec![(&["load"], 12, [4, 0, 5, 12])]);
        let absent = list(&lister, &Snapshot, "absent", "store.py", "python");
        assert_eq!(absent.coverage, ListCoverage::SourceUnavailable);
        let failed = list(
            &Recorded(Vec::new()),
            &Snapshot,
            "present",
            "store.py",
            "python",
        );
        assert_eq!(failed.coverage, ListCoverage::ServerUnavailable);
        assert_eq!(failed.diagnostic.as_deref(), Some("server stopped"));
        let unnamed = Recorded(vec![(&[""], 12, [4, 0, 5, 12])]);
        let unnamed = list(&unnamed, &Snapshot, "present", "store.py", "python");
        assert_eq!(unnamed.coverage, ListCoverage::ServerUnavailable);
    }
}
