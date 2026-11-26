use schemars::JsonSchema;
use serde::Serialize;

use crate::syntax_protocol::{Source, Span};

#[derive(Clone, Serialize, JsonSchema)]
pub struct Change {
    pub status: String,
    pub path: String,
}

pub struct SourceLines<'a> {
    text: Option<&'a str>,
    newlines: Vec<usize>,
}

impl<'a> SourceLines<'a> {
    pub fn new(source: &'a Source) -> Self {
        let text = match source {
            Source::Text { text } => Some(text.as_str()),
            _ => None,
        };
        Self::from_text(text)
    }

    pub fn from_text(text: Option<&'a str>) -> Self {
        let newlines = text
            .into_iter()
            .flat_map(str::bytes)
            .enumerate()
            .filter_map(|(index, byte)| (byte == b'\n').then_some(index))
            .collect();
        Self { text, newlines }
    }

    pub fn line_at(&self, offset: usize) -> Option<usize> {
        self.text?
            .is_char_boundary(offset)
            .then(|| self.newlines.partition_point(|index| *index < offset) + 1)
    }

    pub fn slice(&self, span: Span) -> Option<&'a str> {
        if span.start_byte >= span.end_byte
            || Some(span.start_line) != self.line_at(span.start_byte)
            || Some(span.end_line) != self.line_at(span.end_byte)
        {
            return None;
        }
        self.text?.get(span.start_byte..span.end_byte)
    }
}
