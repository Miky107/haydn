use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use haydn::syntax_protocol::{
    Call, Context, Coverage, Dialect, Fact, FilePair, FileReport, Function, Grammar,
    MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, MAX_SOURCE_BYTES, METHOD, PARSER, PROVIDER_ID, Provider,
    Request, Response, Source, Span, VERSION,
};
use tree_sitter::{Language, Node, ParseOptions, ParseState, Parser};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Functions = BTreeMap<Vec<String>, Vec<FunctionSyntax>>;

struct Budget(usize);

impl Budget {
    fn spend(&mut self, units: usize) -> Option<()> {
        self.0 = self.0.checked_sub(units)?;
        Some(())
    }
}

struct FunctionSyntax {
    info: Function,
    syntax: String,
    calls: BTreeMap<String, Vec<CallSyntax>>,
}

struct CallSyntax {
    info: Call,
    context_key: Vec<(String, Option<String>, Option<String>)>,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{PROVIDER_ID}: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut input = Vec::new();
    io::stdin()
        .take((MAX_REQUEST_BYTES + 1) as u64)
        .read_to_end(&mut input)?;
    if input.len() > MAX_REQUEST_BYTES {
        return Err("request exceeds the structural input limit".into());
    }
    let request: Request = serde_json::from_slice(&input)?;
    if request.schema_version != VERSION {
        return Err("unsupported structural request version".into());
    }
    let response = Response {
        schema_version: VERSION,
        provider: Provider {
            id: PROVIDER_ID.to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            method: METHOD.to_owned(),
            parser: PARSER.to_owned(),
        },
        baseline: request.baseline,
        candidate: request.candidate,
        files: request
            .files
            .into_iter()
            .map(compare_file)
            .collect::<Result<_>>()?,
    };
    let bytes = serde_json::to_vec(&response)?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err("result exceeds the structural output limit".into());
    }
    let mut stdout = io::stdout().lock();
    stdout.write_all(&bytes)?;
    writeln!(stdout)?;
    Ok(())
}

fn compare_file(file: FilePair) -> Result<FileReport> {
    let dialect = Dialect::for_path(&file.path);
    let Some(dialect) = dialect else {
        let coverage = |source: Source| match source {
            Source::Absent => Coverage::Absent,
            _ => Coverage::GrammarUnavailable,
        };
        return Ok(FileReport {
            path: file.path,
            dialect: None,
            grammar: None,
            before: coverage(file.before),
            after: coverage(file.after),
            facts: Vec::new(),
        });
    };
    let language = grammar(dialect);
    let (package, version) = dialect.grammar_identity();
    let mut parser = Parser::new();
    parser.set_language(&language)?;
    let (before, baseline) = analyze(&mut parser, dialect, file.before);
    let (after, candidate) = analyze(&mut parser, dialect, file.after);
    Ok(FileReport {
        path: file.path,
        dialect: Some(dialect),
        grammar: Some(Grammar {
            package: package.to_owned(),
            version: version.to_owned(),
            abi_version: language.abi_version(),
        }),
        before,
        after,
        facts: if before.comparable() && after.comparable() {
            compare_functions(&baseline, &candidate)
        } else {
            Vec::new()
        },
    })
}

fn grammar(dialect: Dialect) -> Language {
    match dialect {
        Dialect::Go => tree_sitter_go::LANGUAGE,
        Dialect::Java => tree_sitter_java::LANGUAGE,
        Dialect::Rust => tree_sitter_rust::LANGUAGE,
        Dialect::Python => tree_sitter_python::LANGUAGE,
        Dialect::JavaScript => tree_sitter_javascript::LANGUAGE,
        Dialect::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        Dialect::Tsx => tree_sitter_typescript::LANGUAGE_TSX,
    }
    .into()
}

fn analyze(parser: &mut Parser, dialect: Dialect, source: Source) -> (Coverage, Functions) {
    let text = match source {
        Source::Text { text } => text,
        Source::Absent => return (Coverage::Absent, Functions::new()),
        Source::Unavailable => return (Coverage::SourceUnavailable, Functions::new()),
    };
    if text.len() > MAX_SOURCE_BYTES {
        return (Coverage::ParseLimit, Functions::new());
    }
    let start = Instant::now();
    let mut progress = |_: &ParseState| {
        if start.elapsed() >= Duration::from_millis(250) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let Some(tree) = parser.parse_with_options(
        &mut |offset, _| &text.as_bytes()[offset..],
        None,
        Some(ParseOptions::new().progress_callback(&mut progress)),
    ) else {
        parser.reset();
        return (Coverage::ParseLimit, Functions::new());
    };
    if tree.root_node().has_error() {
        return (Coverage::SyntaxError, Functions::new());
    }
    collect_functions(tree.root_node(), dialect, &text).map_or_else(
        || (Coverage::AnalysisLimit, Functions::new()),
        |functions| (Coverage::Parsed, functions),
    )
}

fn collect_functions(root: Node<'_>, dialect: Dialect, text: &str) -> Option<Functions> {
    let mut budget = Budget(2 * 1024 * 1024);
    let mut functions = Functions::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        budget.spend(16)?;
        if let Some(name) = function_name(node, dialect, text) {
            let symbol = lexical_symbol(node, dialect, text, name, &mut budget)?;
            let data = inspect_function(node, dialect, text, symbol.clone(), &mut budget)?;
            functions.entry(symbol).or_default().push(data);
        }
        push_children(node, &mut pending);
    }
    Some(functions)
}

fn push_children<'a>(node: Node<'a>, pending: &mut Vec<Node<'a>>) {
    pending.extend(
        (0..node.child_count())
            .rev()
            .filter_map(|index| node.child(index)),
    );
}

fn function_kind(node: Node<'_>, dialect: Dialect) -> bool {
    match dialect {
        Dialect::Rust => matches!(node.kind(), "function_item" | "closure_expression"),
        Dialect::Go => matches!(
            node.kind(),
            "function_declaration" | "method_declaration" | "func_literal"
        ),
        Dialect::Python => matches!(node.kind(), "function_definition" | "lambda"),
        Dialect::Java => matches!(
            node.kind(),
            "method_declaration" | "constructor_declaration" | "lambda_expression"
        ),
        Dialect::JavaScript | Dialect::TypeScript | Dialect::Tsx => matches!(
            node.kind(),
            "function_declaration"
                | "generator_function_declaration"
                | "method_definition"
                | "arrow_function"
                | "function_expression"
                | "generator_function"
        ),
    }
}

fn function_name(node: Node<'_>, dialect: Dialect, text: &str) -> Option<String> {
    if !function_kind(node, dialect) {
        return None;
    }
    node.child_by_field_name("name")
        .or_else(|| {
            let parent = node.parent()?;
            if parent.kind() == "variable_declarator" {
                parent.child_by_field_name("name")
            } else {
                None
            }
        })
        .map(|name| text[name.byte_range()].to_owned())
}

fn lexical_symbol(
    node: Node<'_>,
    dialect: Dialect,
    text: &str,
    name: String,
    budget: &mut Budget,
) -> Option<Vec<String>> {
    budget.spend(name.len())?;
    let mut symbol = vec![name];
    if let Some(receiver) = node.child_by_field_name("receiver") {
        let mut cursor = receiver.walk();
        if let Some(receiver_type) = receiver
            .named_children(&mut cursor)
            .find_map(|parameter| parameter.child_by_field_name("type"))
        {
            budget.spend(receiver_type.byte_range().len())?;
            symbol.push(format!("receiver {}", &text[receiver_type.byte_range()]));
        }
    }
    let mut parent = node.parent();
    while let Some(scope) = parent {
        budget.spend(16)?;
        if let Some(name) = function_name(scope, dialect, text) {
            budget.spend(name.len())?;
            symbol.push(name);
        } else if scope.kind() == "impl_item" {
            if let Some(target) = scope.child_by_field_name("type") {
                let target = &text[target.byte_range()];
                budget.spend(target.len())?;
                let trait_node = scope.child_by_field_name("trait");
                budget.spend(trait_node.map_or(0, |node| node.byte_range().len()))?;
                let owner = trait_node.map_or_else(
                    || format!("impl {target}"),
                    |trait_node| format!("impl {} for {target}", &text[trait_node.byte_range()]),
                );
                symbol.push(owner);
            }
        } else if matches!(
            scope.kind(),
            "class_definition"
                | "class_declaration"
                | "abstract_class_declaration"
                | "interface_declaration"
                | "enum_declaration"
                | "record_declaration"
                | "mod_item"
                | "trait_item"
                | "internal_module"
        ) && let Some(name) = scope.child_by_field_name("name")
        {
            budget.spend(name.byte_range().len())?;
            symbol.push(text[name.byte_range()].to_owned());
        }
        parent = scope.parent();
    }
    symbol.reverse();
    Some(symbol)
}

fn inspect_function(
    node: Node<'_>,
    dialect: Dialect,
    text: &str,
    symbol: Vec<String>,
    budget: &mut Budget,
) -> Option<FunctionSyntax> {
    let mut calls: BTreeMap<String, Vec<CallSyntax>> = BTreeMap::new();
    let mut info = Function {
        symbol,
        span: span(node),
        direct_calls: 0,
        control_constructs: 0,
    };
    let mut pending = Vec::new();
    if let Some(body) = node.child_by_field_name("body") {
        pending.push(body);
    }
    while let Some(descendant) = pending.pop() {
        budget.spend(16)?;
        if function_kind(descendant, dialect) {
            continue;
        }
        if matches!(
            descendant.kind(),
            "call" | "call_expression" | "method_invocation"
        ) {
            info.direct_calls += 1;
            calls
                .entry(syntax_key(descendant, text, budget)?)
                .or_default()
                .push(inspect_call(descendant, node, text, budget)?);
        }
        info.control_constructs += usize::from(control_construct(descendant));
        push_children(descendant, &mut pending);
    }
    Some(FunctionSyntax {
        info,
        syntax: syntax_key(node, text, budget)?,
        calls,
    })
}

fn control_construct(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "if_statement"
            | "if_expression"
            | "conditional_expression"
            | "ternary_expression"
            | "elif_clause"
            | "while_statement"
            | "while_expression"
            | "do_statement"
            | "for_statement"
            | "for_expression"
            | "for_in_statement"
            | "loop_expression"
            | "match_arm"
            | "case_clause"
            | "switch_case"
            | "expression_case"
            | "type_case"
            | "catch_clause"
            | "except_clause"
    )
}

fn inspect_call(
    node: Node<'_>,
    function: Node<'_>,
    text: &str,
    budget: &mut Budget,
) -> Option<CallSyntax> {
    budget.spend(node.byte_range().len())?;
    let mut context = Vec::new();
    let mut context_key = Vec::new();
    let mut child = node;
    while let Some(parent) = child.parent() {
        budget.spend(16)?;
        if parent == function {
            break;
        }
        if control_construct(parent) {
            budget.spend(parent.child_count() as usize)?;
            let kind = parent.kind().to_owned();
            let arm = (0..parent.child_count()).find_map(|index| {
                (parent.child(index) == Some(child))
                    .then(|| parent.field_name_for_child(index))
                    .flatten()
                    .map(str::to_owned)
            });
            let condition = ["condition", "pattern", "value"]
                .into_iter()
                .find_map(|field| parent.child_by_field_name(field));
            budget.spend(condition.map_or(0, |condition| condition.byte_range().len()))?;
            context.push(Context {
                kind: kind.clone(),
                arm: arm.clone(),
                condition: condition.map(|condition| text[condition.byte_range()].to_owned()),
            });
            context_key.push((
                kind,
                arm,
                match condition {
                    Some(condition) => Some(syntax_key(condition, text, budget)?),
                    None => None,
                },
            ));
        }
        child = parent;
    }
    context.reverse();
    context_key.reverse();
    Some(CallSyntax {
        info: Call {
            expression: text[node.byte_range()].to_owned(),
            span: span(node),
            context,
        },
        context_key,
    })
}

fn syntax_key(node: Node<'_>, text: &str, budget: &mut Budget) -> Option<String> {
    let mut key = String::new();
    let mut pending = vec![Some(node)];
    while let Some(item) = pending.pop() {
        budget.spend(16)?;
        let Some(node) = item else {
            key.push(')');
            continue;
        };
        if node.is_extra() {
            continue;
        }
        let kind = node.kind();
        budget.spend(kind.len())?;
        let _ = write!(key, "({}:{kind}", kind.len());
        if node.child_count() == 0 {
            let token = &text[node.byte_range()];
            budget.spend(token.len())?;
            let _ = write!(key, "{}:{token})", token.len());
        } else {
            pending.push(None);
            pending.extend(
                (0..node.child_count())
                    .rev()
                    .filter_map(|index| node.child(index).map(Some)),
            );
        }
    }
    Some(key)
}

fn span(node: Node<'_>) -> Span {
    Span {
        start_byte: node.start_byte(),
        end_byte: node.end_byte(),
        start_line: node.start_position().row + 1,
        end_line: node.end_position().row + 1,
    }
}

fn compare_functions(before: &Functions, after: &Functions) -> Vec<Fact> {
    let mut facts = Vec::new();
    let symbols: BTreeSet<_> = before.keys().chain(after.keys()).collect();
    for symbol in symbols {
        let before = before.get(symbol).map_or(&[][..], Vec::as_slice);
        let after = after.get(symbol).map_or(&[][..], Vec::as_slice);
        match (before, after) {
            ([], [new]) => facts.push(Fact::FunctionAdded {
                function: new.info.clone(),
            }),
            ([old], []) => facts.push(Fact::FunctionRemoved {
                function: old.info.clone(),
            }),
            ([old], [new]) => {
                if old.syntax != new.syntax {
                    facts.push(Fact::FunctionSyntaxChanged {
                        before: old.info.clone(),
                        after: new.info.clone(),
                    });
                    compare_calls(symbol, old, new, &mut facts);
                }
            }
            _ if before
                .iter()
                .map(|old| &old.syntax)
                .eq(after.iter().map(|new| &new.syntax)) => {}
            _ => facts.push(Fact::FunctionCorrespondenceUnresolved {
                symbol: symbol.clone(),
                before: before.iter().map(|entry| entry.info.span).collect(),
                after: after.iter().map(|entry| entry.info.span).collect(),
            }),
        }
    }
    facts
}

fn compare_calls(
    symbol: &[String],
    before: &FunctionSyntax,
    after: &FunctionSyntax,
    facts: &mut Vec<Fact>,
) {
    let keys: BTreeSet<_> = before.calls.keys().chain(after.calls.keys()).collect();
    for key in keys {
        let before = before.calls.get(key).map_or(&[][..], Vec::as_slice);
        let after = after.calls.get(key).map_or(&[][..], Vec::as_slice);
        match (before, after) {
            ([], [new]) => facts.push(Fact::CallAdded {
                symbol: symbol.to_vec(),
                call: new.info.clone(),
            }),
            ([old], []) => facts.push(Fact::CallRemoved {
                symbol: symbol.to_vec(),
                call: old.info.clone(),
            }),
            ([old], [new]) if old.context_key != new.context_key => {
                facts.push(Fact::CallContextChanged {
                    symbol: symbol.to_vec(),
                    before: old.info.clone(),
                    after: new.info.clone(),
                })
            }
            _ if before
                .iter()
                .map(|old| &old.context_key)
                .eq(after.iter().map(|new| &new.context_key)) => {}
            _ => facts.push(Fact::CallCorrespondenceUnresolved {
                symbol: symbol.to_vec(),
                before: before.iter().map(|entry| entry.info.clone()).collect(),
                after: after.iter().map(|entry| entry.info.clone()).collect(),
            }),
        }
    }
}
