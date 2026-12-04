//! The part of XML 1.0 a test report needs: elements and their attributes.
//! Text, comments, processing instructions, CDATA and the document type
//! declaration are read past; an entity other than the five predefined ones
//! and numeric references is refused, so nothing expands.

use crate::Result;

const MAX_DEPTH: usize = 128;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Element {
    /// The name without a namespace prefix.
    pub name: String,
    pub attributes: Vec<(String, String)>,
    pub children: Vec<Element>,
}

impl Element {
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

pub(super) fn parse(text: &str) -> Result<Element> {
    let mut reader = Reader {
        bytes: text.as_bytes(),
        text,
        at: 0,
    };
    let mut open: Vec<Element> = Vec::new();
    let mut root: Option<Element> = None;
    loop {
        reader.until_markup();
        if reader.at >= reader.bytes.len() {
            break;
        }
        if reader.starts("<!--") {
            reader.skip_to("-->")?;
        } else if reader.starts("<![CDATA[") {
            reader.skip_to("]]>")?;
        } else if reader.starts("<?") {
            reader.skip_to("?>")?;
        } else if reader.starts("<!") {
            reader.skip_declaration()?;
        } else if reader.starts("</") {
            reader.at += 2;
            let name = reader.name()?;
            reader.space();
            reader.expect(b'>')?;
            let element = open
                .pop()
                .ok_or_else(|| reader.error("an end tag closes nothing"))?;
            if element.name != name {
                return Err(reader.error(&format!(
                    "end tag {name} does not match start tag {}",
                    element.name
                )));
            }
            close(&mut open, &mut root, element, &reader)?;
        } else {
            reader.at += 1;
            let name = reader.name()?;
            let mut element = Element {
                name,
                attributes: Vec::new(),
                children: Vec::new(),
            };
            let empty = loop {
                reader.space();
                match reader.peek() {
                    Some(b'>') => {
                        reader.at += 1;
                        break false;
                    }
                    Some(b'/') => {
                        reader.at += 1;
                        reader.expect(b'>')?;
                        break true;
                    }
                    Some(_) => {
                        let key = reader.name()?;
                        reader.space();
                        reader.expect(b'=')?;
                        reader.space();
                        let value = reader.attribute_value()?;
                        if element.attributes.iter().any(|(seen, _)| *seen == key) {
                            return Err(reader.error(&format!("attribute {key} is repeated")));
                        }
                        element.attributes.push((key, value));
                    }
                    None => return Err(reader.error("a start tag is not closed")),
                }
            };
            if empty {
                close(&mut open, &mut root, element, &reader)?;
            } else {
                if open.len() >= MAX_DEPTH {
                    return Err(reader.error("elements nest too deeply"));
                }
                open.push(element);
            }
        }
    }
    if !open.is_empty() {
        return Err(reader.error("an element is not closed"));
    }
    root.ok_or_else(|| "the document has no element".into())
}

fn close(
    open: &mut [Element],
    root: &mut Option<Element>,
    element: Element,
    reader: &Reader<'_>,
) -> Result<()> {
    match open.last_mut() {
        Some(parent) => parent.children.push(element),
        None if root.is_none() => *root = Some(element),
        None => return Err(reader.error("the document has more than one root element")),
    }
    Ok(())
}

struct Reader<'a> {
    bytes: &'a [u8],
    text: &'a str,
    at: usize,
}

impl Reader<'_> {
    fn error(&self, message: &str) -> Box<dyn std::error::Error> {
        format!("invalid XML: {message} at byte {}", self.at).into()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn starts(&self, prefix: &str) -> bool {
        self.bytes[self.at..].starts_with(prefix.as_bytes())
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<()> {
        if self.peek() == Some(byte) {
            self.at += 1;
            Ok(())
        } else {
            Err(self.error(&format!("expected {:?}", char::from(byte))))
        }
    }

    /// Read past character data to the next `<`.
    fn until_markup(&mut self) {
        while self.peek().is_some_and(|byte| byte != b'<') {
            self.at += 1;
        }
    }

    fn skip_to(&mut self, end: &str) -> Result<()> {
        match self.text[self.at..].find(end) {
            Some(offset) => {
                self.at += offset + end.len();
                Ok(())
            }
            None => Err(self.error(&format!("missing {end}"))),
        }
    }

    /// A `<!DOCTYPE ...>` with or without an internal subset.
    fn skip_declaration(&mut self) -> Result<()> {
        let mut depth = 0usize;
        while let Some(byte) = self.peek() {
            self.at += 1;
            match byte {
                b'[' => depth += 1,
                b']' => depth = depth.saturating_sub(1),
                b'>' if depth == 0 => return Ok(()),
                _ => {}
            }
        }
        Err(self.error("a declaration is not closed"))
    }

    fn name(&mut self) -> Result<String> {
        let start = self.at;
        while self
            .peek()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || b"_-.:".contains(&byte))
            || self.peek().is_some_and(|byte| byte >= 0x80)
        {
            self.at += 1;
        }
        if start == self.at {
            return Err(self.error("a name is missing"));
        }
        let name = &self.text[start..self.at];
        Ok(name.rsplit(':').next().unwrap_or(name).to_owned())
    }

    fn attribute_value(&mut self) -> Result<String> {
        let quote = match self.peek() {
            Some(quote @ (b'"' | b'\'')) => quote,
            _ => return Err(self.error("an attribute value is not quoted")),
        };
        self.at += 1;
        let start = self.at;
        while self.peek().is_some_and(|byte| byte != quote) {
            if self.peek() == Some(b'<') {
                return Err(self.error("an attribute value holds `<`"));
            }
            self.at += 1;
        }
        if self.peek().is_none() {
            return Err(self.error("an attribute value is not closed"));
        }
        let raw = &self.text[start..self.at];
        self.at += 1;
        self.decode(raw)
    }

    fn decode(&self, raw: &str) -> Result<String> {
        let mut out = String::with_capacity(raw.len());
        let mut rest = raw;
        while let Some(at) = rest.find('&') {
            out.push_str(&rest[..at]);
            rest = &rest[at + 1..];
            let end = rest
                .find(';')
                .ok_or_else(|| self.error("an entity is not terminated"))?;
            let entity = &rest[..end];
            match entity {
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "amp" => out.push('&'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                _ => {
                    let number = entity.strip_prefix('#').and_then(|digits| {
                        match digits.strip_prefix(['x', 'X']) {
                            Some(hex) => u32::from_str_radix(hex, 16).ok(),
                            None => digits.parse().ok(),
                        }
                    });
                    out.push(
                        number
                            .and_then(char::from_u32)
                            .ok_or_else(|| self.error(&format!("unknown entity &{entity};")))?,
                    );
                }
            }
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nested_elements_with_decoded_attributes() {
        let root = parse(
            "<?xml version=\"1.0\"?><!DOCTYPE x [<!ENTITY a \"b\">]>\n<!-- c -->\
             <ns:suite name='a &amp; b'><case n=\"&#65;&#x42;\"/><![CDATA[<x>]]></ns:suite>",
        )
        .unwrap();
        assert_eq!(root.name, "suite");
        assert_eq!(root.attribute("name"), Some("a & b"));
        assert_eq!(root.children[0].attribute("n"), Some("AB"));
    }

    #[test]
    fn refuses_what_is_not_well_formed() {
        for bad in [
            "",
            "<a>",
            "<a></b>",
            "<a/><b/>",
            "<a n=1/>",
            "<a n=\"&boom;\"/>",
            "<a n=\"1\" n=\"2\"/>",
            "text",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn refuses_unbounded_nesting() {
        let deep = "<a>".repeat(MAX_DEPTH + 1);
        assert!(parse(&deep).is_err());
    }
}
