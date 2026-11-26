//! Function-local cyclomatic and cognitive scores over the pinned
//! grammars that no other bundled meter covers.

use haydn_analysis::complexity_protocol::{
    Contribution, FileInput, FileOutput, Observation, Response, Scores, TREE_METHOD,
    TREE_PROVIDER_VERSION, Unit, VERSION, tree_grammar,
};
use haydn_analysis::syntax_protocol::{Coverage, Dialect, PARSER, PROVIDER_ID, Source};
use serde::Deserialize;
use tree_sitter::{Node, Parser};

use super::{Result, body_nodes, children, function_kind, function_name, grammar, parse, span};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    schema_version: u32,
    #[serde(rename = "operation")]
    _operation: String,
    baseline: String,
    candidate: String,
    files: Vec<FileInput>,
}

pub fn measure(request: Request) -> Result<Response> {
    if request.schema_version != VERSION {
        return Err("unsupported complexity request version".into());
    }
    Ok(Response {
        schema_version: VERSION,
        baseline: request.baseline,
        candidate: request.candidate,
        provider: PROVIDER_ID.to_owned(),
        provider_version: TREE_PROVIDER_VERSION.to_owned(),
        method: TREE_METHOD.to_owned(),
        parser: PARSER.to_owned(),
        files: request
            .files
            .into_iter()
            .map(measure_file)
            .collect::<Result<_>>()?,
    })
}

fn measure_file(file: FileInput) -> Result<FileOutput> {
    let Some(package) = tree_grammar(file.dialect) else {
        return Err("no complexity profile for the requested dialect".into());
    };
    let mut parser = Parser::new();
    parser.set_language(&grammar(file.dialect))?;
    let mut observe = |text: Option<String>| -> Result<Option<Observation>> {
        let Some(text) = text else {
            return Ok(None);
        };
        Ok(Some(match parse(&mut parser, Source::Text { text }) {
            Ok((text, tree)) => Observation::Measured {
                units: units(tree.root_node(), file.dialect, &text),
            },
            Err(Coverage::SyntaxError) => Observation::SyntaxError,
            Err(_) => return Err("source exceeds the complexity parse limit".into()),
        }))
    };
    let before = observe(file.before)?;
    let after = observe(file.after)?;
    Ok(FileOutput {
        path: file.path,
        dialect: file.dialect,
        grammar: package.to_owned(),
        before,
        after,
    })
}

fn units(root: Node<'_>, dialect: Dialect, text: &str) -> Vec<Unit> {
    let mut units = Vec::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if let Some(name) = function_name(node, dialect, text) {
            units.push(score(node, name, dialect, text));
        }
        pending.extend(children(node));
    }
    units
}

enum Task<'a> {
    Visit(Node<'a>, u32),
    Branch(Node<'a>, u32, bool),
    Alternative(Node<'a>, u32),
}

struct Meter<'a> {
    dialect: Dialect,
    text: &'a str,
    cyclomatic: u32,
    contributions: Vec<Contribution>,
    pending: Vec<Task<'a>>,
}

fn score(node: Node<'_>, name: String, dialect: Dialect, text: &str) -> Unit {
    let mut meter = Meter {
        dialect,
        text,
        cyclomatic: 1,
        contributions: Vec::new(),
        pending: body_nodes(node)
            .into_iter()
            .map(|body| Task::Visit(body, 0))
            .collect(),
    };
    while let Some(task) = meter.pending.pop() {
        match task {
            Task::Visit(node, nesting) => meter.visit(node, nesting),
            Task::Branch(node, nesting, flat) => meter.branch(node, nesting, flat),
            Task::Alternative(node, nesting) => meter.alternative(node, nesting),
        }
    }
    meter.contributions.sort_by_key(|item| item.byte);
    let span = span(node);
    Unit {
        name,
        start_line: span.start_line,
        end_line: span.end_line,
        span: Some(span),
        scores: Scores {
            cyclomatic: meter.cyclomatic,
            cognitive: meter.contributions.iter().map(|item| item.increment).sum(),
        },
        contributions: meter.contributions,
    }
}

impl<'a> Meter<'a> {
    fn visit(&mut self, node: Node<'a>, nesting: u32) {
        if !node.is_named() || function_kind(node, self.dialect) {
            return;
        }
        let mut inner = nesting;
        match node.kind() {
            "if_modifier" | "unless_modifier" | "guard_statement" => {
                return self.pending.push(Task::Branch(node, nesting, false));
            }
            kind if conditional(kind) => {
                return self.pending.push(Task::Branch(node, nesting, false));
            }
            "elseif_clause" | "else_if_clause" | "elsif" => {
                return self.pending.push(Task::Branch(node, nesting, true));
            }
            "do_statement" if self.dialect == Dialect::Swift => {}
            "for_statement"
            | "enhanced_for_statement"
            | "foreach_statement"
            | "for_in_statement"
            | "while_statement"
            | "do_statement"
            | "do_while_statement"
            | "repeat_while_statement"
            | "while"
            | "until"
            | "for"
            | "while_modifier"
            | "until_modifier"
            | "catch_clause"
            | "catch_block"
            | "rescue"
            | "rescue_modifier"
            | "ternary_expression"
            | "conditional_expression"
            | "conditional" => {
                self.cyclomatic += 1;
                self.add(node, 1 + nesting, nesting);
                inner += 1;
            }
            "switch_expression" | "switch_statement" | "when_expression" | "match_expression"
            | "case" | "case_match" => {
                self.add(node, 1 + nesting, nesting);
                inner += 1;
            }
            "switch_block_statement_group"
            | "switch_rule"
            | "switch_section"
            | "switch_expression_arm"
            | "when_entry"
            | "switch_entry"
            | "case_statement"
            | "match_conditional_expression"
            | "when"
            | "in_clause" => {
                if !self.default_case(node) {
                    self.cyclomatic += 1;
                }
            }
            "binary_expression"
            | "binary"
            | "conjunction_expression"
            | "disjunction_expression" => {
                if let Some(operator) = self.logical(node) {
                    self.cyclomatic += 1;
                    let continued = node
                        .parent()
                        .and_then(|parent| self.logical(parent))
                        .is_some_and(|outer| outer == operator);
                    if !continued {
                        self.add(node, 1, nesting);
                    }
                }
            }
            _ => {}
        }
        self.visit_children(node, inner);
    }

    fn visit_children(&mut self, node: Node<'a>, nesting: u32) {
        self.pending
            .extend(children(node).map(|child| Task::Visit(child, nesting)));
    }

    /// An `if`, `else if` or guard: the condition and consequence nest one
    /// level deeper, while each `else if` and `else` adds a flat increment.
    fn branch(&mut self, node: Node<'a>, nesting: u32, flat: bool) {
        self.cyclomatic += 1;
        self.add(node, if flat { 1 } else { 1 + nesting }, nesting);
        let mut cursor = node.walk();
        let alternatives: Vec<_> = node
            .children_by_field_name("alternative", &mut cursor)
            .collect();
        let otherwise = (alternatives.is_empty() && node.kind() != "guard_statement")
            .then(|| children(node).position(|child| child.kind() == "else"))
            .flatten();
        for (index, child) in children(node).enumerate() {
            if alternatives.contains(&child) || otherwise.is_some_and(|start| index >= start) {
                continue;
            }
            self.pending.push(Task::Visit(child, nesting + 1));
        }
        for alternative in alternatives {
            self.pending.push(Task::Alternative(alternative, nesting));
        }
        let Some(start) = otherwise else {
            return;
        };
        let rest: Vec<_> = children(node).skip(start + 1).collect();
        match rest
            .iter()
            .filter(|child| child.is_named())
            .collect::<Vec<_>>()[..]
        {
            [only] if conditional(only.kind()) => {
                self.pending.push(Task::Branch(*only, nesting, true));
            }
            _ => {
                if let Some(keyword) = children(node).nth(start) {
                    self.add(keyword, 1, nesting);
                }
                for child in rest {
                    self.pending.push(Task::Visit(child, nesting + 1));
                }
            }
        }
    }

    fn alternative(&mut self, node: Node<'a>, nesting: u32) {
        if matches!(node.kind(), "elseif_clause" | "else_if_clause" | "elsif") {
            return self.branch(node, nesting, true);
        }
        if let Some(inner) = self.else_if(node) {
            return self.pending.push(Task::Branch(inner, nesting, true));
        }
        self.add(node, 1, nesting);
        self.visit_children(node, nesting + 1);
    }

    /// The `if` an alternative wraps with nothing but an `else` keyword.
    fn else_if(&self, mut node: Node<'a>) -> Option<Node<'a>> {
        loop {
            if conditional(node.kind()) {
                return Some(node);
            }
            let child = node
                .named_child(0)
                .filter(|_| node.named_child_count() == 1)?;
            let before = self.text[node.start_byte()..child.start_byte()].trim();
            let after = self.text[child.end_byte()..node.end_byte()].trim();
            if !matches!(before, "" | "else") || !after.is_empty() {
                return None;
            }
            node = child;
        }
    }

    fn default_case(&self, node: Node<'_>) -> bool {
        let text = self.text[node.byte_range()].trim_start();
        text.starts_with("default")
            || text.starts_with("else")
            || text.strip_prefix('_').is_some_and(|rest| {
                !rest.starts_with(|next: char| next.is_alphanumeric() || next == '_')
            })
    }

    fn logical(&self, node: Node<'_>) -> Option<&'a str> {
        if !matches!(
            node.kind(),
            "binary_expression" | "binary" | "conjunction_expression" | "disjunction_expression"
        ) {
            return None;
        }
        let operator = &self.text[node.child(1)?.byte_range()];
        matches!(operator, "&&" | "||" | "and" | "or").then_some(operator)
    }

    fn add(&mut self, node: Node<'_>, increment: u32, nesting: u32) {
        self.contributions.push(Contribution {
            construct: node.kind().to_owned(),
            increment,
            nesting,
            byte: node.start_byte(),
            line: node.start_position().row + 1,
        });
    }
}

fn conditional(kind: &str) -> bool {
    matches!(kind, "if_statement" | "if_expression" | "if" | "unless")
}
