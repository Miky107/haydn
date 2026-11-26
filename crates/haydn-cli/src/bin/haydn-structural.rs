use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use haydn_analysis::syntax_protocol::{
    Call, Context, Coverage, Dialect, Fact, FilePair, FileReport, Function, Grammar,
    MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, MAX_SOURCE_BYTES, METHOD, PARSER, PROVIDER_ID, Provider,
    Request, Response, Source, Span, VERSION,
};
use haydn_analysis::unit_protocol as units;
use serde::Deserialize;
use tree_sitter::{Language, Node, ParseOptions, ParseState, Parser, Tree};

#[path = "haydn-structural/complexity.rs"]
mod complexity;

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
    let header: Header = serde_json::from_slice(&input)?;
    if header.schema_version != VERSION {
        return Err("unsupported structural request version".into());
    }
    let bytes = if header.operation == "measure_complexity" {
        serde_json::to_vec(&complexity::measure(serde_json::from_slice(&input)?)?)?
    } else if header.operation == "extract_units" {
        let request: units::Request = serde_json::from_slice(&input)?;
        serde_json::to_vec(&units::Response {
            schema_version: VERSION,
            provider: provider(units::METHOD),
            tree: request.tree,
            files: request
                .files
                .into_iter()
                .map(extract_file)
                .collect::<Result<_>>()?,
        })?
    } else {
        let request: Request = serde_json::from_slice(&input)?;
        serde_json::to_vec(&Response {
            schema_version: VERSION,
            provider: provider(METHOD),
            baseline: request.baseline,
            candidate: request.candidate,
            files: request
                .files
                .into_iter()
                .map(compare_file)
                .collect::<Result<_>>()?,
        })?
    };
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err("result exceeds the structural output limit".into());
    }
    let mut stdout = io::stdout().lock();
    stdout.write_all(&bytes)?;
    writeln!(stdout)?;
    Ok(())
}

#[derive(Deserialize)]
struct Header {
    schema_version: u32,
    operation: String,
}

fn provider(method: &str) -> Provider {
    Provider {
        id: PROVIDER_ID.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        method: method.to_owned(),
        parser: PARSER.to_owned(),
    }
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
        Dialect::Julia => tree_sitter_julia::LANGUAGE,
        Dialect::CSharp => tree_sitter_c_sharp::LANGUAGE,
        Dialect::Kotlin => tree_sitter_kotlin_ng::LANGUAGE,
        Dialect::Swift => tree_sitter_swift::LANGUAGE,
        Dialect::Php => tree_sitter_php::LANGUAGE_PHP,
        Dialect::Ruby => tree_sitter_ruby::LANGUAGE,
    }
    .into()
}

fn analyze(parser: &mut Parser, dialect: Dialect, source: Source) -> (Coverage, Functions) {
    match parse(parser, source) {
        Ok((text, tree)) => collect_functions(tree.root_node(), dialect, &text).map_or_else(
            || (Coverage::AnalysisLimit, Functions::new()),
            |functions| (Coverage::Parsed, functions),
        ),
        Err(coverage) => (coverage, Functions::new()),
    }
}

fn parse(parser: &mut Parser, source: Source) -> std::result::Result<(String, Tree), Coverage> {
    let text = match source {
        Source::Text { text } => text,
        Source::Absent => return Err(Coverage::Absent),
        Source::Unavailable => return Err(Coverage::SourceUnavailable),
    };
    if text.len() > MAX_SOURCE_BYTES {
        return Err(Coverage::ParseLimit);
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
        return Err(Coverage::ParseLimit);
    };
    if tree.root_node().has_error() {
        return Err(Coverage::SyntaxError);
    }
    Ok((text, tree))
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
        Dialect::Julia => match node.kind() {
            "function_definition" | "arrow_function_expression" => true,
            "assignment" => node.child(0).and_then(called).is_some(),
            _ => false,
        },
        Dialect::CSharp => matches!(
            node.kind(),
            "method_declaration"
                | "constructor_declaration"
                | "local_function_statement"
                | "lambda_expression"
                | "anonymous_method_expression"
        ),
        Dialect::Kotlin => matches!(
            node.kind(),
            "function_declaration" | "anonymous_function" | "lambda_literal"
        ),
        Dialect::Swift => matches!(
            node.kind(),
            "function_declaration"
                | "init_declaration"
                | "protocol_function_declaration"
                | "lambda_literal"
        ),
        Dialect::Php => matches!(
            node.kind(),
            "function_definition" | "method_declaration" | "arrow_function" | "anonymous_function"
        ),
        Dialect::Ruby => matches!(node.kind(), "method" | "singleton_method" | "lambda"),
    }
}

/// The callee of a Julia call signature, under any return type or `where`.
fn called(mut node: Node<'_>) -> Option<Node<'_>> {
    loop {
        match node.kind() {
            "call_expression" => return node.child(0),
            "typed_expression" | "where_expression" | "signature" => node = node.child(0)?,
            _ => return None,
        }
    }
}

fn function_name(node: Node<'_>, dialect: Dialect, text: &str) -> Option<String> {
    if !function_kind(node, dialect) {
        return None;
    }
    let name = match (dialect, node.kind()) {
        (Dialect::Julia, "function_definition") => children(node)
            .find(|child| child.kind() == "signature")
            .and_then(called),
        (Dialect::Julia, "assignment") => node.child(0).and_then(called),
        _ => node.child_by_field_name("name"),
    };
    name.or_else(|| assigned_name(node))
        .map(|name| text[name.byte_range()].to_owned())
}

/// The binding an anonymous function is assigned to, if any.
fn assigned_name(node: Node<'_>) -> Option<Node<'_>> {
    let parent = node.parent()?;
    let field = match parent.kind() {
        "variable_declarator" | "public_field_definition" => "name",
        "pair" => "key",
        "field_definition" => "property",
        "assignment" | "assignment_expression" => "left",
        "property_declaration" => {
            return match parent.child_by_field_name("name") {
                Some(pattern) => pattern.child_by_field_name("bound_identifier"),
                None => children(parent)
                    .find(|child| child.kind() == "variable_declaration")
                    .and_then(|binding| binding.named_child(0)),
            };
        }
        _ => return None,
    };
    parent
        .child_by_field_name(field)
        .or_else(|| parent.child(0))
        .filter(|name| *name != node)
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
                | "struct_declaration"
                | "object_declaration"
                | "protocol_declaration"
                | "trait_declaration"
                | "class"
                | "module"
                | "mod_item"
                | "trait_item"
                | "internal_module"
                | "module_definition"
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
    let mut pending = body_nodes(node);
    pending.reverse();
    while let Some(descendant) = pending.pop() {
        budget.spend(16)?;
        if function_kind(descendant, dialect) {
            continue;
        }
        if matches!(
            descendant.kind(),
            "call"
                | "call_expression"
                | "method_invocation"
                | "invocation_expression"
                | "function_call_expression"
                | "member_call_expression"
                | "nullsafe_member_call_expression"
                | "scoped_call_expression"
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

/// The parts of a function that make up its body.
fn body_nodes(node: Node<'_>) -> Vec<Node<'_>> {
    if let Some(body) = node.child_by_field_name("body") {
        return vec![body];
    }
    match node.kind() {
        "function_definition" => children(node)
            .filter(|child| child.is_named() && child.kind() != "signature")
            .collect(),
        "assignment" | "arrow_function_expression" => {
            children(node).skip(1).filter(Node::is_named).collect()
        }
        "lambda_literal" => children(node)
            .filter(|child| {
                child.is_named()
                    && !matches!(child.kind(), "lambda_parameters" | "lambda_function_type")
            })
            .collect(),
        _ => children(node)
            .filter(|child| child.kind() == "function_body")
            .collect(),
    }
}

fn control_construct(node: Node<'_>) -> bool {
    node.is_named()
        && matches!(
            node.kind(),
            "if_statement"
                | "if_expression"
                | "conditional_expression"
                | "ternary_expression"
                | "elif_clause"
                | "elseif_clause"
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
                | "foreach_statement"
                | "switch_section"
                | "switch_expression_arm"
                | "do_while_statement"
                | "when_entry"
                | "catch_block"
                | "guard_statement"
                | "repeat_while_statement"
                | "switch_entry"
                | "else_if_clause"
                | "case_statement"
                | "match_conditional_expression"
                | "if"
                | "elsif"
                | "unless"
                | "while"
                | "until"
                | "for"
                | "when"
                | "rescue"
                | "conditional"
                | "if_modifier"
                | "unless_modifier"
                | "while_modifier"
                | "until_modifier"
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

fn extract_file(file: units::File) -> Result<units::FileUnits> {
    let Some(dialect) = Dialect::for_path(&file.path) else {
        return Ok(units::FileUnits {
            path: file.path,
            dialect: None,
            grammar: None,
            coverage: match file.source {
                Source::Absent => Coverage::Absent,
                _ => Coverage::GrammarUnavailable,
            },
            units: Vec::new(),
        });
    };
    let language = grammar(dialect);
    let (package, version) = dialect.grammar_identity();
    let mut parser = Parser::new();
    parser.set_language(&language)?;
    let (coverage, units) = match parse(&mut parser, file.source) {
        Ok((text, tree)) => collect_units(tree.root_node(), dialect, &text)
            .map_or((Coverage::AnalysisLimit, Vec::new()), |units| {
                (Coverage::Parsed, units)
            }),
        Err(coverage) => (coverage, Vec::new()),
    };
    Ok(units::FileUnits {
        path: file.path,
        dialect: Some(dialect),
        grammar: Some(Grammar {
            package: package.to_owned(),
            version: version.to_owned(),
            abi_version: language.abi_version(),
        }),
        coverage,
        units,
    })
}

fn collect_units(root: Node<'_>, dialect: Dialect, text: &str) -> Option<Vec<units::Unit>> {
    let mut budget = Budget(8 * 1024 * 1024);
    let exports = Exports::collect(root, dialect, text, &mut budget)?;
    let mut found = Vec::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        budget.spend(16)?;
        let declared = function_name(node, dialect, text)
            .map(|name| (name, units::UnitKind::Function))
            .or_else(|| type_name(node, dialect, text).map(|name| (name, units::UnitKind::Type)));
        if let Some((name, kind)) = declared {
            let symbol = lexical_symbol(node, dialect, text, name, &mut budget)?;
            let (size, shape) = match kind {
                units::UnitKind::Function => shape(node, &mut budget)?,
                units::UnitKind::Type => (0, Vec::new()),
            };
            found.push(units::Unit {
                exported: exported(node, dialect, text, &symbol, &exports),
                signature: signature(node, dialect, text, &mut budget)?,
                digest: format!(
                    "{:016x}",
                    fnv64(syntax_key(node, text, &mut budget)?.as_bytes())
                ),
                span: span(node),
                symbol,
                kind,
                size,
                shape,
            });
        }
        push_children(node, &mut pending);
    }
    Some(found)
}

fn type_name(node: Node<'_>, dialect: Dialect, text: &str) -> Option<String> {
    let declared = match dialect {
        Dialect::Rust => matches!(
            node.kind(),
            "struct_item" | "enum_item" | "union_item" | "trait_item" | "type_item"
        ),
        Dialect::Go => matches!(node.kind(), "type_spec" | "type_alias"),
        Dialect::Java => matches!(
            node.kind(),
            "class_declaration"
                | "interface_declaration"
                | "enum_declaration"
                | "record_declaration"
                | "annotation_type_declaration"
        ),
        Dialect::Python => node.kind() == "class_definition",
        Dialect::CSharp => matches!(
            node.kind(),
            "class_declaration"
                | "struct_declaration"
                | "interface_declaration"
                | "enum_declaration"
                | "record_declaration"
                | "delegate_declaration"
        ),
        Dialect::Kotlin => matches!(node.kind(), "class_declaration" | "object_declaration"),
        Dialect::Php => matches!(
            node.kind(),
            "class_declaration"
                | "interface_declaration"
                | "trait_declaration"
                | "enum_declaration"
        ),
        Dialect::Ruby => matches!(node.kind(), "class" | "module"),
        Dialect::Swift => {
            node.kind() == "protocol_declaration"
                || (node.kind() == "class_declaration"
                    && node
                        .child_by_field_name("declaration_kind")
                        .is_some_and(|kind| kind.kind() != "extension"))
        }
        Dialect::Julia => {
            let declared = matches!(
                node.kind(),
                "struct_definition" | "abstract_definition" | "primitive_definition"
            );
            let mut name = children(node).find(|child| declared && child.kind() == "type_head")?;
            while name.kind() != "identifier" {
                name = name.named_child(0)?;
            }
            return Some(text[name.byte_range()].to_owned());
        }
        Dialect::JavaScript | Dialect::TypeScript | Dialect::Tsx => matches!(
            node.kind(),
            "class_declaration"
                | "abstract_class_declaration"
                | "interface_declaration"
                | "type_alias_declaration"
                | "enum_declaration"
        ),
    };
    let name = node.child_by_field_name("name").filter(|_| declared)?;
    Some(text[name.byte_range()].to_owned())
}

fn children<'a>(node: Node<'a>) -> impl Iterator<Item = Node<'a>> {
    (0..node.child_count()).filter_map(move |index| node.child(index))
}

/// Names a file lists as its public surface: `__all__` in Python, export
/// clauses in JavaScript and TypeScript.
#[derive(Default)]
struct Exports {
    listed: BTreeSet<String>,
    exclusive: bool,
}

impl Exports {
    fn collect(root: Node<'_>, dialect: Dialect, text: &str, budget: &mut Budget) -> Option<Self> {
        let mut exports = Self::default();
        let mut pending = vec![root];
        while let Some(node) = pending.pop() {
            budget.spend(16)?;
            let names = match (dialect, node.kind()) {
                (Dialect::Python, "assignment" | "augmented_assignment")
                    if node.parent().and_then(|statement| statement.parent()) == Some(root)
                        && node
                            .child_by_field_name("left")
                            .is_some_and(|left| &text[left.byte_range()] == "__all__") =>
                {
                    exports.exclusive = true;
                    node.child_by_field_name("right")
                }
                (Dialect::Julia, "export_statement") => Some(node),
                (Dialect::JavaScript | Dialect::TypeScript | Dialect::Tsx, "export_clause")
                    if node.parent().is_some_and(|statement| {
                        statement.child_by_field_name("source").is_none()
                    }) =>
                {
                    Some(node)
                }
                _ => {
                    push_children(node, &mut pending);
                    continue;
                }
            };
            for name in names.into_iter().flat_map(children) {
                let name = match name.kind() {
                    "export_specifier" => name.child_by_field_name("name"),
                    "string" => children(name).find(|part| part.kind() == "string_content"),
                    "identifier" => Some(name),
                    _ => None,
                };
                if let Some(name) = name {
                    budget.spend(name.byte_range().len())?;
                    exports.listed.insert(text[name.byte_range()].to_owned());
                }
            }
        }
        Some(exports)
    }
}

fn exported(
    node: Node<'_>,
    dialect: Dialect,
    text: &str,
    symbol: &[String],
    exports: &Exports,
) -> bool {
    let mut ancestor = node.parent();
    while let Some(scope) = ancestor {
        if function_kind(scope, dialect) {
            return false;
        }
        ancestor = scope.parent();
    }
    let name = symbol.last().map_or("", String::as_str);
    match dialect {
        Dialect::Rust => children(node).any(|child| {
            child.kind() == "visibility_modifier" && &text[child.byte_range()] == "pub"
        }),
        Dialect::Go => name.starts_with(char::is_uppercase),
        Dialect::Php if matches!(node.kind(), "arrow_function" | "anonymous_function") => false,
        Dialect::Ruby => node.kind() != "method" || ruby_public(node, text),
        Dialect::Java | Dialect::CSharp | Dialect::Kotlin | Dialect::Swift | Dialect::Php => {
            let mut scope = Some(node);
            while let Some(current) = scope {
                if (current == node || type_name(current, dialect, text).is_some())
                    && !declared_public(current, dialect, text)
                {
                    return false;
                }
                scope = current.parent();
            }
            true
        }
        Dialect::Python => {
            let public = |part: &String| {
                !part.starts_with('_') || (part.starts_with("__") && part.ends_with("__"))
            };
            match symbol.split_first() {
                Some((first, rest)) if exports.exclusive => {
                    exports.listed.contains(first) && rest.iter().all(public)
                }
                _ => symbol.iter().all(public),
            }
        }
        Dialect::Julia => exports.listed.contains(name),
        Dialect::JavaScript | Dialect::TypeScript | Dialect::Tsx => {
            script_exported(node, text)
                || (symbol.len() == 1 && exports.listed.contains(name) && top_level(node))
        }
    }
}

/// Whether a declaration's own modifiers, or its interface, make it public.
fn declared_public(node: Node<'_>, dialect: Dialect, text: &str) -> bool {
    let interface = node.parent().is_some_and(|parent| {
        matches!(parent.kind(), "interface_body" | "protocol_body")
            || parent.parent().is_some_and(|owner| {
                parent.kind() == "declaration_list" && owner.kind() == "interface_declaration"
            })
    });
    let modifiers: Vec<&str> = children(node)
        .filter(|child| matches!(child.kind(), "modifiers" | "modifier"))
        .flat_map(|child| {
            let nested: Vec<_> = children(child).collect();
            if nested.is_empty() {
                vec![child]
            } else {
                nested
            }
        })
        .map(|modifier| &text[modifier.byte_range()])
        .collect();
    match dialect {
        Dialect::Kotlin => !modifiers
            .iter()
            .any(|modifier| matches!(*modifier, "private" | "internal" | "protected")),
        Dialect::Swift => {
            interface
                || modifiers
                    .iter()
                    .any(|modifier| modifier.starts_with("public") || modifier.starts_with("open"))
        }
        Dialect::Php => children(node)
            .filter(|child| child.kind() == "visibility_modifier")
            .all(|modifier| &text[modifier.byte_range()] == "public"),
        _ => interface || modifiers.contains(&"public"),
    }
}

/// Whether a Ruby method escapes `private` and `protected`, either as a
/// prefix call or as a bare section marker earlier in the same body.
fn ruby_public(node: Node<'_>, text: &str) -> bool {
    let hiding = |marker: Node<'_>| matches!(&text[marker.byte_range()], "private" | "protected");
    if let Some(call) = node
        .parent()
        .filter(|parent| parent.kind() == "argument_list")
        .and_then(|arguments| arguments.parent())
        .and_then(|call| call.child_by_field_name("method"))
    {
        return !hiding(call);
    }
    let mut sibling = node.prev_named_sibling();
    while let Some(marker) = sibling {
        if marker.kind() == "identifier"
            && matches!(
                &text[marker.byte_range()],
                "private" | "protected" | "public"
            )
        {
            return !hiding(marker);
        }
        sibling = marker.prev_named_sibling();
    }
    true
}

fn top_level(node: Node<'_>) -> bool {
    let declaration = match node.parent() {
        Some(parent) if parent.kind() == "variable_declarator" => parent.parent(),
        _ => Some(node),
    };
    declaration
        .and_then(|declaration| declaration.parent())
        .is_some_and(|parent| parent.parent().is_none())
}

fn script_exported(node: Node<'_>, text: &str) -> bool {
    let declaration = match node.parent() {
        Some(parent) if parent.kind() == "variable_declarator" => parent.parent(),
        _ => Some(node),
    };
    if declaration
        .and_then(|declaration| declaration.parent())
        .is_some_and(|parent| parent.kind() == "export_statement")
    {
        return true;
    }
    if let Some(target) = node
        .parent()
        .filter(|parent| parent.kind() == "assignment_expression")
        .and_then(|parent| parent.child_by_field_name("left"))
    {
        let target = &text[target.byte_range()];
        return target.starts_with("exports.") || target.starts_with("module.exports");
    }
    let member = match node.parent() {
        Some(field) if matches!(field.kind(), "field_definition" | "public_field_definition") => {
            field
        }
        _ if node.kind() == "method_definition" => node,
        _ => return false,
    };
    let hidden = children(member).any(|child| {
        child.kind() == "accessibility_modifier" && &text[child.byte_range()] != "public"
    }) || ["name", "property"]
        .into_iter()
        .filter_map(|field| member.child_by_field_name(field))
        .any(|name| name.kind() == "private_property_identifier");
    !hidden
        && member
            .parent()
            .filter(|body| body.kind() == "class_body")
            .and_then(|body| body.parent())
            .is_some_and(|class| script_exported(class, text))
}

fn signature(node: Node<'_>, dialect: Dialect, text: &str, budget: &mut Budget) -> Option<String> {
    let class = matches!(
        node.kind(),
        "class_definition"
            | "class_declaration"
            | "abstract_class_declaration"
            | "object_declaration"
            | "trait_declaration"
            | "class"
            | "module"
    );
    let mut signature = String::new();
    let mut end = None;
    let mut pending = vec![node];
    while let Some(current) = pending.pop() {
        budget.spend(16)?;
        let body = current.parent().is_some_and(|parent| {
            (function_kind(parent, dialect) && body_nodes(parent).contains(&current))
                || (class
                    && parent == node
                    && (parent.child_by_field_name("body") == Some(current)
                        || current.kind() == "class_body"))
        });
        if current.is_extra() || body {
            continue;
        }
        if current.child_count() > 0 {
            push_children(current, &mut pending);
            continue;
        }
        let token = &text[current.byte_range()];
        budget.spend(token.len())?;
        if end.is_some_and(|end| end < current.start_byte()) {
            signature.push(' ');
        }
        signature.push_str(token);
        end = Some(current.end_byte());
    }
    Some(signature)
}

fn shape(node: Node<'_>, budget: &mut Budget) -> Option<(usize, Vec<u32>)> {
    let mut kinds = Vec::new();
    let mut pending = vec![node];
    while let Some(current) = pending.pop() {
        budget.spend(16)?;
        if !current.is_extra() {
            kinds.push(current.kind());
            push_children(current, &mut pending);
        }
    }
    let shingles: BTreeSet<u32> = kinds
        .windows(units::SHINGLE.min(kinds.len()).max(1))
        .map(|window| fnv32(window.join("\u{1f}").as_bytes()))
        .collect();
    Some((kinds.len(), shingles.into_iter().collect()))
}

fn fnv32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
    })
}

fn fnv64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}
