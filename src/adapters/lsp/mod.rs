mod compilation;
mod wire;

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::analysis::{
    definitions::{
        DefinitionIdentity, DefinitionInput, DefinitionLocation, DefinitionObservation, Encoding,
        Occurrence, Position, Range, position_at,
    },
    ports::DefinitionProvider,
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Serialize};

use crate::{
    Result,
    adapters::oci::{OciBinding, OciCli},
    repository::{RepositoryView, validate_path},
};

use compilation::{Profile, projected};
use wire::{SERVER_SECONDS, Wire};

const ROOT: &str = "/repo/sources";
const SERVER_ARGS: [&str; 6] = [
    "--compile-commands-dir=/repo",
    "--enable-config=false",
    "--background-index=false",
    "--clang-tidy=false",
    "--log=error",
    "-j=1",
];
const URI_ESCAPES: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Language {
    C,
    Cpp,
}

impl Language {
    fn id(self) -> &'static str {
        match self {
            Self::C => "c",
            Self::Cpp => "cpp",
        }
    }

    fn mode(self) -> &'static str {
        match self {
            Self::C => "c",
            Self::Cpp => "c++",
        }
    }

    fn standard(self) -> &'static str {
        match self {
            Self::C => "c17",
            Self::Cpp => "c++17",
        }
    }
}

pub struct Clangd {
    runtime: OciCli,
    executable: String,
    language: Language,
    scratch: PathBuf,
}

impl Clangd {
    pub fn new(
        runtime: OciCli,
        executable: String,
        language: Language,
        scratch: PathBuf,
    ) -> Result<Self> {
        let path = executable
            .strip_prefix('/')
            .ok_or("language server path must be absolute in the selected image")?;
        validate_path(path)?;
        if !scratch.is_absolute() {
            return Err("definition comparison requires an absolute scratch directory".into());
        }
        Ok(Self {
            runtime,
            executable,
            language,
            scratch: fs::canonicalize(scratch)?,
        })
    }

    pub fn binding(&self) -> ServerBinding<'_> {
        ServerBinding {
            runtime: self.runtime.binding(),
            executable: &self.executable,
            scratch_dir: &self.scratch,
        }
    }

    pub fn configure(
        &self,
        repository: &dyn RepositoryView,
        occurrence: Occurrence<'_>,
        database: Option<(&str, &Path)>,
    ) -> ConfiguredClangd<'_> {
        let configuration = match database {
            None => Ok(Profile::isolated(self.language)),
            Some((path, root)) => repository
                .policy_file(occurrence.tree, path)
                .and_then(|text| {
                    Profile::project(path, &text, root, occurrence.path, self.language)
                })
                .map_err(|error| format!("compile database {path:?}: {error}")),
        };
        ConfiguredClangd {
            server: self,
            configuration,
        }
    }
}

pub struct ConfiguredClangd<'a> {
    server: &'a Clangd,
    configuration: std::result::Result<Profile, String>,
}

/// The language server the operator approves for a definition comparison.
#[derive(Serialize)]
pub struct ServerBinding<'a> {
    runtime: OciBinding<'a>,
    executable: &'a str,
    scratch_dir: &'a Path,
}

/// The compile configuration one side of a comparison resolved to.
#[derive(Serialize)]
#[serde(untagged)]
pub enum ConfigurationBinding<'a> {
    Configured {
        configuration_source: Option<&'a str>,
        configuration: Configuration<'a>,
    },
    Unavailable {
        unavailable: &'a str,
    },
}

#[derive(Serialize)]
pub struct Configuration<'a> {
    profile: ProfileMethod,
    executable: &'a str,
    language: &'static str,
    compiler_driver: &'static str,
    compile_directory: String,
    compile_flags: &'a [String],
    server_args: [&'static str; 6],
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ProfileMethod {
    CompilationDatabaseV1,
    IsolatedTranslationUnitV1,
}

impl ConfiguredClangd<'_> {
    pub fn binding(&self) -> ConfigurationBinding<'_> {
        match &self.configuration {
            Ok(profile) => ConfigurationBinding::Configured {
                configuration_source: profile.database.as_deref(),
                configuration: self.configuration(profile),
            },
            Err(error) => ConfigurationBinding::Unavailable { unavailable: error },
        }
    }

    fn configuration<'a>(&'a self, profile: &'a Profile) -> Configuration<'a> {
        Configuration {
            profile: if profile.database.is_some() {
                ProfileMethod::CompilationDatabaseV1
            } else {
                ProfileMethod::IsolatedTranslationUnitV1
            },
            executable: &self.server.executable,
            language: self.server.language.id(),
            compiler_driver: profile.driver,
            compile_directory: projected(&profile.directory),
            compile_flags: &profile.flags,
            server_args: SERVER_ARGS,
        }
    }
}

/// One entry of the `compile_commands.json` written for clangd.
#[derive(Serialize)]
struct CompileCommand<'a> {
    directory: String,
    file: &'a str,
    arguments: Vec<&'a str>,
}

impl DefinitionProvider for ConfiguredClangd<'_> {
    fn resolve(&self, input: &DefinitionInput<'_>) -> Result<DefinitionObservation> {
        let profile = self.configuration.as_ref().map_err(String::as_str)?;
        profile.validate_inputs(input.sources)?;
        let scratch = tempfile::tempdir_in(&self.server.scratch)?;
        let workspace = fs::canonicalize(scratch.path())?.join("workspace");
        fs::create_dir(&workspace)?;
        let sources = workspace.join("sources");
        fs::create_dir(&sources)?;
        fs::set_permissions(&sources, Permissions::from_mode(0o755))?;
        for (path, text) in input.sources {
            validate_path(path)?;
            write_source(&sources, path, text)?;
        }
        source_directory(&sources, &sources.join(&profile.directory))?;
        let source_path = projected(input.occurrence.path);
        let uri = file_uri(&source_path);
        let language_id = self.server.language.id();
        let command = std::iter::once(profile.driver)
            .chain(profile.flags.iter().map(String::as_str))
            .chain([source_path.as_str()])
            .collect::<Vec<_>>();
        let database = serde_json::to_string(&[CompileCommand {
            directory: projected(&profile.directory),
            file: &source_path,
            arguments: command,
        }])?;
        write_source(&workspace, "compile_commands.json", &database)?;

        let mut argv = vec![
            "/usr/bin/timeout".to_string(),
            "-s".into(),
            "KILL".into(),
            format!("{SERVER_SECONDS}s"),
            self.server.executable.clone(),
        ];
        argv.extend(SERVER_ARGS.map(str::to_owned));
        let text = input.sources[input.occurrence.path].clone();
        let byte = input.occurrence.byte;
        // `DefinitionIdentity` in analysis stores the configuration as JSON.
        let configuration = serde_json::to_value(self.configuration(profile))?;
        let identity = self.server.runtime.image().to_owned();
        let mut observation = self
            .server
            .runtime
            .run_session(&workspace, &argv, |command| {
                wire::exchange(command, move |wire| {
                    run_definition(wire, &uri, language_id, text, byte, identity, configuration)
                })
            })?;
        observation
            .provider
            .configuration_source
            .clone_from(&profile.database);
        Ok(observation)
    }
}

fn write_source(root: &Path, path: &str, text: &str) -> Result<()> {
    let path = root.join(path);
    let parent = path.parent().ok_or("missing source directory")?;
    source_directory(root, parent)?;
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(text.as_bytes())?;
    file.set_permissions(Permissions::from_mode(0o444))?;
    Ok(())
}

fn source_directory(root: &Path, path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    for directory in path.ancestors().take_while(|directory| *directory != root) {
        fs::set_permissions(directory, Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn file_uri(path: &str) -> String {
    format!("file://{}", utf8_percent_encode(path, URI_ESCAPES))
}

fn local_path(uri: &str) -> Option<String> {
    let path = uri.strip_prefix("file://")?;
    if !path.starts_with('/') || path.contains(['#', '?']) {
        return None;
    }
    Some(percent_decode_str(path).decode_utf8().ok()?.into_owned())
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
    definition_provider: Option<DefinitionCapability>,
    position_encoding: Option<Encoding>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DefinitionCapability {
    Enabled(bool),
    // Any options object enables the capability; its fields are unused.
    Options(#[allow(dead_code)] std::collections::BTreeMap<String, serde::de::IgnoredAny>),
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
struct GeneralCapabilities {
    position_encodings: [Encoding; 3],
}

#[derive(Serialize)]
struct TextDocumentCapabilities {
    definition: DefinitionClientCapabilities,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DefinitionClientCapabilities {
    link_support: bool,
}

#[derive(Serialize)]
struct InitializedParams {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DidOpenTextDocumentParams<'a> {
    text_document: TextDocumentItem<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TextDocumentItem<'a> {
    uri: &'a str,
    language_id: &'a str,
    version: i32,
    text: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TextDocumentPositionParams<'a> {
    text_document: TextDocumentIdentifier<'a>,
    position: Position,
}

#[derive(Serialize)]
struct TextDocumentIdentifier<'a> {
    uri: &'a str,
}

#[derive(Deserialize)]
struct PublishDiagnosticsParams {
    uri: String,
    #[serde(default)]
    version: Option<i64>,
    diagnostics: Vec<Diagnostic>,
}

#[derive(Deserialize)]
struct Diagnostic {
    #[serde(default)]
    severity: Option<u64>,
}

#[derive(Deserialize)]
struct ServerInfo {
    name: String,
    version: String,
}

#[derive(Deserialize)]
struct Location {
    uri: String,
    range: Range,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Locations {
    Single(Location),
    Multiple(Vec<Location>),
}

fn run_definition(
    mut wire: Wire,
    uri: &str,
    language: &'static str,
    text: String,
    byte: usize,
    artifact: String,
    configuration: serde_json::Value,
) -> Result<DefinitionObservation> {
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
                    definition: DefinitionClientCapabilities {
                        link_support: false,
                    },
                },
            },
        },
        Some(1),
    )?;
    let handshake: Handshake = wire.response(1)?;
    if !matches!(
        handshake.capabilities.definition_provider,
        Some(DefinitionCapability::Enabled(true) | DefinitionCapability::Options(_))
    ) {
        return Err("language server did not advertise definition lookup".into());
    }
    let ServerInfo { name, version } = handshake.server_info;
    if [&name, &version].iter().any(|value| {
        value.trim().is_empty() || value.len() > 1024 || value.chars().any(char::is_control)
    }) {
        return Err("language server reported an invalid identity".into());
    }
    let encoding = handshake
        .capabilities
        .position_encoding
        .unwrap_or(Encoding::Utf16);
    let position = position_at(&text, byte, encoding)
        .ok_or("query byte cannot be encoded for the language server")?;
    wire.send("initialized", InitializedParams {}, None)?;
    wire.send(
        "textDocument/didOpen",
        DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri,
                language_id: language,
                version: 1,
                text: &text,
            },
        },
        None,
    )?;
    let mut coverage_gaps = BTreeSet::new();
    if has_errors(&mut wire, uri)? {
        coverage_gaps.insert("source_diagnostics_errors");
    }
    wire.send(
        "textDocument/definition",
        TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri },
            position,
        },
        Some(2),
    )?;
    let response: Option<Locations> = wire.response(2)?;
    let locations = match response {
        None => Vec::new(),
        Some(Locations::Single(location)) => vec![location],
        Some(Locations::Multiple(locations)) => locations,
    };
    let mut translated = Vec::new();
    for location in locations {
        let path = local_path(&location.uri)
            .and_then(|path| path.strip_prefix(&format!("{ROOT}/")).map(str::to_owned));
        match path {
            Some(path) => translated.push(DefinitionLocation {
                path,
                range: location.range,
            }),
            None => {
                coverage_gaps.insert("definition_target_outside_snapshot");
            }
        }
    }
    wire.send("shutdown", (), Some(3))?;
    wire.response::<()>(3)
        .map_err(|_| "the language server returned an invalid shutdown response")?;
    wire.send("exit", (), None)?;
    wire.finish()?;
    Ok(DefinitionObservation {
        provider: DefinitionIdentity {
            method: "lsp_definition_v1",
            server: name,
            version,
            artifact,
            configuration,
            configuration_source: None,
        },
        encoding,
        locations: translated,
        coverage_gaps,
    })
}

fn has_errors(wire: &mut Wire, uri: &str) -> Result<bool> {
    let expected = local_path(uri);
    loop {
        let incoming = wire.recv()?;
        if incoming.method.as_deref() != Some("textDocument/publishDiagnostics") {
            continue;
        }
        let params = incoming
            .params
            .ok_or("missing language server diagnostics")?;
        let params: PublishDiagnosticsParams = serde_json::from_str(params.get())
            .map_err(|_| "invalid language server diagnostics")?;
        if local_path(&params.uri) != expected {
            continue;
        }
        if params.version.is_some_and(|version| version != 1) {
            return Err(
                "language server reported diagnostics for a different document version".into(),
            );
        }
        return Ok(params
            .diagnostics
            .iter()
            .any(|entry| entry.severity.is_none_or(|severity| severity == 1)));
    }
}
