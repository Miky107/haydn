//! A stdio language server as a `SymbolLister`: one session per document,
//! `textDocument/documentSymbol` in hierarchical or flat form.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

use serde::{Deserialize, Serialize, de::IgnoredAny};

use super::wire::{self, Wire};
use super::{
    DidOpenTextDocumentParams, GeneralCapabilities, InitializedParams, Location, ROOT, ServerInfo,
    TextDocumentIdentifier, TextDocumentItem, file_uri, local_path,
};
use crate::{
    Result,
    analysis::{
        definitions::{Encoding, Range},
        ports::SymbolLister,
        symbols::{MAX_SYMBOLS, ServerSymbol, SymbolInput, SymbolObservation},
    },
    repository::validate_path,
};

const MAX_DEPTH: usize = 32;

/// A language server started as PROGRAM ARGS, speaking LSP on stdio.
pub struct StdioSymbols {
    program: PathBuf,
    args: Vec<String>,
}

impl StdioSymbols {
    pub fn new(program: PathBuf, args: Vec<String>) -> Self {
        Self { program, args }
    }
}

impl SymbolLister for StdioSymbols {
    fn list(&self, input: &SymbolInput<'_>) -> Result<SymbolObservation> {
        validate_path(input.path)?;
        let mut command = Command::new(&self.program);
        command.args(&self.args).current_dir("/");
        let uri = file_uri(&format!("{ROOT}/{}", input.path));
        let language = input.language.to_owned();
        let text = input.text.to_owned();
        wire::exchange(command, move |wire| {
            run_symbols(wire, &uri, &language, &text)
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Handshake {
    capabilities: Capabilities,
    server_info: ServerInfo,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Capabilities {
    #[serde(default)]
    document_symbol_provider: Option<Capability>,
    position_encoding: Option<Encoding>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Capability {
    Enabled(bool),
    Options(#[allow(dead_code)] BTreeMap<String, IgnoredAny>),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InitializeParams {
    process_id: Option<u32>,
    root_uri: String,
    capabilities: ClientCapabilities,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClientCapabilities {
    general: GeneralCapabilities,
    text_document: TextDocumentCapabilities,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TextDocumentCapabilities {
    document_symbol: DocumentSymbolCapabilities,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DocumentSymbolCapabilities {
    hierarchical_document_symbol_support: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DocumentSymbolParams<'a> {
    text_document: TextDocumentIdentifier<'a>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Symbols {
    Nested(Vec<DocumentSymbol>),
    Flat(Vec<SymbolInformation>),
}

#[derive(Deserialize)]
struct DocumentSymbol {
    name: String,
    kind: u32,
    range: Range,
    #[serde(default)]
    children: Vec<DocumentSymbol>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SymbolInformation {
    name: String,
    kind: u32,
    location: Location,
    #[serde(default)]
    container_name: Option<String>,
}

fn run_symbols(mut wire: Wire, uri: &str, language: &str, text: &str) -> Result<SymbolObservation> {
    wire.send(
        "initialize",
        InitializeParams {
            process_id: None,
            root_uri: file_uri(ROOT),
            capabilities: ClientCapabilities {
                general: GeneralCapabilities {
                    position_encodings: [Encoding::Utf8, Encoding::Utf16, Encoding::Utf32],
                },
                text_document: TextDocumentCapabilities {
                    document_symbol: DocumentSymbolCapabilities {
                        hierarchical_document_symbol_support: true,
                    },
                },
            },
        },
        Some(1),
    )?;
    let handshake: Handshake = wire.response(1)?;
    if !matches!(
        handshake.capabilities.document_symbol_provider,
        Some(Capability::Enabled(true) | Capability::Options(_))
    ) {
        return Err("language server did not advertise document symbols".into());
    }
    let encoding = handshake
        .capabilities
        .position_encoding
        .unwrap_or(Encoding::Utf16);
    wire.send("initialized", InitializedParams {}, None)?;
    wire.send(
        "textDocument/didOpen",
        DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri,
                language_id: language,
                version: 1,
                text,
            },
        },
        None,
    )?;
    wire.send(
        "textDocument/documentSymbol",
        DocumentSymbolParams {
            text_document: TextDocumentIdentifier { uri },
        },
        Some(2),
    )?;
    let response: Option<Symbols> = wire.response(2)?;
    let mut symbols = Vec::new();
    match response {
        None => {}
        Some(Symbols::Nested(nested)) => flatten(&mut symbols, &[], nested, 0)?,
        Some(Symbols::Flat(flat)) => {
            for entry in flat {
                if local_path(&entry.location.uri) != local_path(uri) {
                    return Err("language server listed a symbol outside the document".into());
                }
                let container = entry.container_name.filter(|name| !name.is_empty());
                symbols.push(ServerSymbol {
                    symbol: container.into_iter().chain([entry.name]).collect(),
                    kind: entry.kind,
                    range: entry.location.range,
                });
            }
        }
    }
    wire.send("shutdown", (), Some(3))?;
    wire.response::<()>(3)
        .map_err(|_| "the language server returned an invalid shutdown response")?;
    wire.send("exit", (), None)?;
    wire.finish()?;
    let ServerInfo { name, version } = handshake.server_info;
    Ok(SymbolObservation {
        server: name,
        version,
        encoding,
        symbols,
    })
}

fn flatten(
    out: &mut Vec<ServerSymbol>,
    parent: &[String],
    nested: Vec<DocumentSymbol>,
    depth: usize,
) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err("language server nested symbols beyond the limit".into());
    }
    for entry in nested {
        if out.len() >= MAX_SYMBOLS {
            return Err("language server listed more symbols than the limit".into());
        }
        let symbol: Vec<String> = parent.iter().cloned().chain([entry.name]).collect();
        out.push(ServerSymbol {
            symbol: symbol.clone(),
            kind: entry.kind,
            range: entry.range,
        });
        flatten(out, &symbol, entry.children, depth + 1)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::ports::SnapshotReader;
    use crate::analysis::symbols::{ListCoverage, list};

    const SOURCE: &str = "class Store:\n    def save(self, row):\n        return \"\u{e9}\u{1f600}\"\n\ndef load(path):\n    return 1\n";

    struct Snapshot;

    impl SnapshotReader for Snapshot {
        fn text_sources(&self, _: &str, paths: &[&str]) -> Result<Vec<(String, Option<String>)>> {
            Ok(paths
                .iter()
                .map(|path| ((*path).to_owned(), Some(SOURCE.to_owned())))
                .collect())
        }
    }

    fn server(mode: &str) -> StdioSymbols {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_lsp.py");
        StdioSymbols::new("python3".into(), vec![script.into(), mode.into()])
    }

    fn spans(mode: &str) -> Vec<(String, u32, &'static str)> {
        let listed = list(&server(mode), &Snapshot, "tree", "pkg/store.py", "python");
        assert_eq!(
            listed.coverage,
            ListCoverage::Listed,
            "{:?}",
            listed.diagnostic
        );
        listed
            .units
            .iter()
            .map(|unit| {
                let span = unit.span.expect("mapped");
                (
                    unit.symbol.join("."),
                    unit.lsp_kind,
                    &SOURCE[span.start_byte..span.end_byte],
                )
            })
            .collect()
    }

    #[test]
    fn hierarchical_and_flat_symbols_map_in_each_encoding() {
        let save = "def save(self, row):\n        return \"\u{e9}\u{1f600}\"";
        let expected = vec![
            ("Store".to_owned(), 5, &SOURCE[..save.len() + 17]),
            ("Store.save".to_owned(), 6, save),
            ("load".to_owned(), 12, "def load(path):\n    return 1"),
        ];
        for mode in ["--utf-16", "--utf-8", "--flat"] {
            assert_eq!(spans(mode), expected, "{mode}");
        }
    }

    #[test]
    fn a_server_without_document_symbols_is_unavailable() {
        let listed = list(&server("--no-symbols"), &Snapshot, "tree", "a.py", "python");
        assert_eq!(listed.coverage, ListCoverage::ServerUnavailable);
        assert!(
            listed
                .diagnostic
                .is_some_and(|text| text.contains("did not advertise"))
        );
        assert!(listed.server.is_none() && listed.units.is_empty());
    }
}
