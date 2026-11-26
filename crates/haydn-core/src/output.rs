use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::redact::{self, Redaction};

#[derive(Debug, Default)]
pub struct Output {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct ReceiptOutput {
    pub text: String,
    pub truncated: bool,
    /// Secrets replaced in `text`, by kind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redactions: Vec<Redaction>,
}

impl ReceiptOutput {
    /// Redact any secret still in `text`; earlier counts are kept.
    pub fn redact(&mut self) {
        let (text, found) = redact::redact(&self.text);
        self.text = text;
        redact::merge(&mut self.redactions, found);
    }
}

impl Output {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    /// The output as a receipt keeps it, with secrets redacted.
    pub fn receipt(&self) -> ReceiptOutput {
        let (text, redactions) = redact::redact(&self.text());
        ReceiptOutput {
            text,
            truncated: self.truncated,
            redactions,
        }
    }
}
