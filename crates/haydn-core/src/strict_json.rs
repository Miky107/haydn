//! The representation check every request input passes before typed parsing.
//!
//! Typed deserialization then rejects unknown fields and values outside a
//! field's declared range; this pass rejects what serde would accept
//! silently: malformed UTF-8, unpaired surrogate escapes, duplicate member
//! names after decoding, trailing values, and numbers other than plain
//! nonnegative integers within the interoperable range.

use std::collections::HashSet;

use crate::Result;

/// The largest integer every JSON implementation represents exactly.
pub const MAX_INTEGER: u64 = 9_007_199_254_740_991;
const MAX_DEPTH: usize = 64;

pub fn validate(bytes: &[u8]) -> Result<()> {
    let text = std::str::from_utf8(bytes).map_err(|_| "request input is not valid UTF-8")?;
    let mut scanner = Scanner {
        bytes: text.as_bytes(),
        at: 0,
    };
    scanner.whitespace();
    scanner.value(0)?;
    scanner.whitespace();
    if scanner.at != scanner.bytes.len() {
        return Err(scanner.error("trailing data after the JSON value"));
    }
    Ok(())
}

struct Scanner<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Scanner<'_> {
    fn error(&self, message: &str) -> Box<dyn std::error::Error> {
        format!("request input: {message} at byte {}", self.at).into()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn literal(&mut self, word: &[u8]) -> Result<()> {
        if self.bytes[self.at..].starts_with(word) {
            self.at += word.len();
            Ok(())
        } else {
            Err(self.error("invalid literal"))
        }
    }

    fn value(&mut self, depth: usize) -> Result<()> {
        if depth > MAX_DEPTH {
            return Err(self.error("nesting is too deep"));
        }
        match self.peek() {
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => self.string().map(drop),
            Some(b't') => self.literal(b"true"),
            Some(b'f') => self.literal(b"false"),
            Some(b'n') => self.literal(b"null"),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(self.error("expected a JSON value")),
        }
    }

    fn object(&mut self, depth: usize) -> Result<()> {
        self.at += 1;
        self.whitespace();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Ok(());
        }
        let mut names = HashSet::new();
        loop {
            if self.peek() != Some(b'"') {
                return Err(self.error("expected a member name"));
            }
            let start = self.at;
            let name = self.string()?;
            if !names.insert(name) {
                self.at = start;
                return Err(self.error("duplicate member name"));
            }
            self.whitespace();
            if self.peek() != Some(b':') {
                return Err(self.error("expected ':'"));
            }
            self.at += 1;
            self.whitespace();
            self.value(depth + 1)?;
            self.whitespace();
            match self.peek() {
                Some(b',') => {
                    self.at += 1;
                    self.whitespace();
                }
                Some(b'}') => {
                    self.at += 1;
                    return Ok(());
                }
                _ => return Err(self.error("expected ',' or '}'")),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<()> {
        self.at += 1;
        self.whitespace();
        if self.peek() == Some(b']') {
            self.at += 1;
            return Ok(());
        }
        loop {
            self.value(depth + 1)?;
            self.whitespace();
            match self.peek() {
                Some(b',') => {
                    self.at += 1;
                    self.whitespace();
                }
                Some(b']') => {
                    self.at += 1;
                    return Ok(());
                }
                _ => return Err(self.error("expected ',' or ']'")),
            }
        }
    }

    fn string(&mut self) -> Result<String> {
        self.at += 1;
        let mut decoded = String::new();
        loop {
            let start = self.at;
            while !matches!(self.peek(), None | Some(b'"' | b'\\' | 0..=0x1f)) {
                self.at += 1;
            }
            // The input is valid UTF-8 and the stops are ASCII, so the slice
            // falls on character boundaries.
            decoded.push_str(std::str::from_utf8(&self.bytes[start..self.at])?);
            match self.peek() {
                Some(b'"') => {
                    self.at += 1;
                    return Ok(decoded);
                }
                Some(b'\\') => {
                    self.at += 1;
                    let escape = self
                        .peek()
                        .ok_or_else(|| self.error("unterminated escape"))?;
                    self.at += 1;
                    decoded.push(match escape {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => self.unicode_escape()?,
                        _ => return Err(self.error("invalid escape")),
                    });
                }
                None => return Err(self.error("unterminated string")),
                Some(_) => return Err(self.error("unescaped control character in a string")),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32> {
        let digits = self
            .bytes
            .get(self.at..self.at + 4)
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or_else(|| self.error("invalid unicode escape"))?;
        let unit = u32::from_str_radix(digits, 16)?;
        self.at += 4;
        Ok(unit)
    }

    fn unicode_escape(&mut self) -> Result<char> {
        let unit = self.hex4()?;
        let scalar = match unit {
            0xd800..=0xdbff => {
                if !self.bytes[self.at..].starts_with(b"\\u") {
                    return Err(self.error("unpaired surrogate escape"));
                }
                self.at += 2;
                let low = self.hex4()?;
                if !(0xdc00..=0xdfff).contains(&low) {
                    return Err(self.error("unpaired surrogate escape"));
                }
                0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00)
            }
            0xdc00..=0xdfff => return Err(self.error("unpaired surrogate escape")),
            unit => unit,
        };
        char::from_u32(scalar).ok_or_else(|| self.error("invalid unicode escape"))
    }

    fn number(&mut self) -> Result<()> {
        let start = self.at;
        while matches!(
            self.peek(),
            Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
        ) {
            self.at += 1;
        }
        let token = &self.bytes[start..self.at];
        let canonical =
            token == b"0" || (token[0] != b'0' && token.iter().all(|byte| byte.is_ascii_digit()));
        if !canonical {
            self.at = start;
            return Err(self
                .error("numbers must be nonnegative integers without sign, fraction or exponent"));
        }
        let within = std::str::from_utf8(token)?
            .parse::<u64>()
            .is_ok_and(|number| number <= MAX_INTEGER);
        if !within {
            self.at = start;
            return Err(self.error("integer exceeds 9007199254740991"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::validate;

    #[test]
    fn plain_documents_pass() {
        for input in [
            r#"{"a":[1,0,9007199254740991,"xé😀\ud83d\ude00",true,false,null],"b":{}}"#.as_bytes(),
            b" \n[] ",
            br#"{"a\"b":"\\\/\b\f\n\r\t"}"#,
            "{\"caf\u{e9}\":1}".as_bytes(),
        ] {
            assert!(
                validate(input).is_ok(),
                "{}",
                String::from_utf8_lossy(input)
            );
        }
    }

    #[test]
    fn non_canonical_and_out_of_range_numbers_fail() {
        for number in [
            "-0",
            "-1",
            "1.0",
            "1e0",
            "1E0",
            "01",
            "1.0000000000000001",
            "9007199254740992",
            "18446744073709551616",
        ] {
            let input = format!(r#"{{"n":{number}}}"#);
            assert!(validate(input.as_bytes()).is_err(), "{number}");
        }
    }

    #[test]
    fn duplicate_names_fail_at_any_depth_after_decoding() {
        for input in [
            r#"{"a":1,"a":2}"#,
            r#"{"x":[{"b":{"a":1,"a":2}}]}"#,
            r#"{"x":{"é":1,"\u00e9":2}}"#,
        ] {
            assert!(validate(input.as_bytes()).is_err(), "{input}");
        }
        assert!(validate(br#"{"a":{"a":1},"b":{"a":1}}"#).is_ok());
    }

    #[test]
    fn malformed_text_fails() {
        for input in [
            &b"{\"a\":\"\xff\"}"[..],
            b"\xed\xa0\x80",
            br#"{"a":"\ud800"}"#,
            br#"{"a":"\udc00"}"#,
            br#"{"a":"\ud800A"}"#,
            br#"{"a":1} {"b":2}"#,
            br#"{"a":1}x"#,
            br#"{"a":1,}"#,
            b"{\"a\":\"\x01\"}",
            br#"{"a":"\x"}"#,
            b"",
            b"nul",
        ] {
            assert!(
                validate(input).is_err(),
                "{}",
                String::from_utf8_lossy(input)
            );
        }
    }

    #[test]
    fn deep_nesting_fails() {
        let input = "[".repeat(100) + &"]".repeat(100);
        assert!(validate(input.as_bytes()).is_err());
    }
}
