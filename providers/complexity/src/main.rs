use std::io::{self, Read, Write};
use std::path::Path;

use rust_code_analysis::{
    FuncSpace, JavascriptParser, ParserTrait, PythonParser, RustParser, SpaceKind, TsxParser,
    TypescriptParser, metrics,
};

#[path = "../../../crates/haydn-analysis/src/complexity_protocol.rs"]
pub mod complexity_protocol;
#[path = "../../../crates/haydn-analysis/src/syntax_protocol.rs"]
pub mod syntax_protocol;

use complexity_protocol::{
    EXECUTABLE, FileInput, FileOutput, METHOD, Observation, PARSER, PROVIDER, PROVIDER_VERSION,
    Request, Response, Scores, Unit, VERSION, grammar_version,
};
use syntax_protocol::{Dialect, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, MAX_SOURCE_BYTES};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() {
    if let Err(error) = run() {
        eprintln!("{EXECUTABLE}: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut input = Vec::new();
    io::stdin()
        .take((MAX_REQUEST_BYTES + 1) as u64)
        .read_to_end(&mut input)?;
    if input.len() > MAX_REQUEST_BYTES {
        return Err("complexity request exceeded the input limit".into());
    }
    let request: Request = serde_json::from_slice(&input)?;
    if request.schema_version != VERSION {
        return Err("unsupported complexity request version".into());
    }
    let response = Response {
        schema_version: VERSION,
        provider: PROVIDER.to_owned(),
        provider_version: PROVIDER_VERSION.to_owned(),
        method: METHOD.to_owned(),
        parser: PARSER.to_owned(),
        baseline: request.baseline,
        candidate: request.candidate,
        files: request
            .files
            .into_iter()
            .map(measure_file)
            .collect::<Result<_>>()?,
    };
    let output = serde_json::to_vec(&response)?;
    if output.len() > MAX_RESPONSE_BYTES {
        return Err("complexity response exceeded the output limit".into());
    }
    io::stdout().lock().write_all(&output)?;
    Ok(())
}

fn measure_file(file: FileInput) -> Result<FileOutput> {
    if Dialect::for_path(&file.path) != Some(file.dialect) {
        return Err("path does not match the requested metric dialect".into());
    }
    let grammar = grammar_version(file.dialect).ok_or("unsupported metric dialect")?;
    let path = Path::new(&file.path);
    let before = file
        .before
        .map(|text| measure(file.dialect, path, text))
        .transpose()?;
    let after = file
        .after
        .map(|text| measure(file.dialect, path, text))
        .transpose()?;
    Ok(FileOutput {
        path: file.path,
        dialect: file.dialect,
        grammar: grammar.to_owned(),
        before,
        after,
    })
}

fn measure(dialect: Dialect, path: &Path, text: String) -> Result<Observation> {
    if text.len() > MAX_SOURCE_BYTES {
        return Err("metric source exceeded the size limit".into());
    }
    let source = text.into_bytes();
    match dialect {
        Dialect::Rust => from_parser::<RustParser>(path, source),
        Dialect::Python => from_parser::<PythonParser>(path, source),
        Dialect::JavaScript => from_parser::<JavascriptParser>(path, source),
        Dialect::TypeScript => from_parser::<TypescriptParser>(path, source),
        Dialect::Tsx => from_parser::<TsxParser>(path, source),
        Dialect::Go | Dialect::Java => Err("unsupported metric dialect".into()),
    }
}

fn from_parser<P: ParserTrait>(path: &Path, source: Vec<u8>) -> Result<Observation> {
    let parser = P::new(source, path, None);
    if parser.get_root().has_error() {
        return Ok(Observation::SyntaxError);
    }
    let mut pending: Vec<FuncSpace> = metrics(&parser, path).into_iter().collect();
    let mut units = Vec::new();
    while let Some(space) = pending.pop() {
        if space.kind == SpaceKind::Function
            && let Some(name) = space.name
        {
            units.push(Unit {
                name,
                start_line: space.start_line,
                end_line: space.end_line,
                span: None,
                scores: Scores {
                    cyclomatic: score(space.metrics.cyclomatic.cyclomatic())?,
                    cognitive: score(space.metrics.cognitive.cognitive())?,
                },
                contributions: Vec::new(),
            });
        }
        pending.extend(space.spaces.into_iter().rev());
    }
    Ok(Observation::Measured { units })
}

fn score(value: f64) -> Result<u32> {
    if (0.0..=f64::from(u32::MAX)).contains(&value) && value.fract() == 0.0 {
        Ok(value as u32)
    } else {
        Err("metric provider returned a non-integer score".into())
    }
}
