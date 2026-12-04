//! Files a check prints into its own output, such as a screenshot, read
//! back from the receipt (ADR 0038). The container keeps no files, so a
//! check that wants to show one prints it between markers:
//!
//! ```text
//! HAYDN-EVIDENCE-BEGIN screen.png
//! <base64>
//! HAYDN-EVIDENCE-END
//! ```

const BEGIN: &str = "HAYDN-EVIDENCE-BEGIN ";
const END: &str = "HAYDN-EVIDENCE-END";
const FILES: usize = 32;

/// One printed file, or why it could not be read back.
pub struct Printed {
    pub name: String,
    pub bytes: Result<Vec<u8>, String>,
}

pub fn printed(output: &str) -> Vec<Printed> {
    let mut found = Vec::new();
    let mut lines = output.lines();
    while let Some(line) = lines.next() {
        let Some(name) = line.trim().strip_prefix(BEGIN) else {
            continue;
        };
        let name = name.trim().to_owned();
        let mut body = String::new();
        let mut closed = false;
        for line in lines.by_ref() {
            if line.trim() == END {
                closed = true;
                break;
            }
            body.push_str(line.trim());
        }
        let bytes = if !safe_name(&name) {
            Err("a file name is letters, digits, '.', '-' and '_'".to_owned())
        } else if !closed {
            Err("the output ends before HAYDN-EVIDENCE-END; it was cut at its limit".to_owned())
        } else {
            decode(&body).ok_or_else(|| "the body is not base64".to_owned())
        };
        found.push(Printed { name, bytes });
        if found.len() == FILES {
            break;
        }
    }
    found
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn decode(text: &str) -> Option<Vec<u8>> {
    let value = |byte: u8| -> Option<u32> {
        Some(match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let text = text.trim_end_matches('=');
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for byte in text.bytes().filter(|byte| !byte.is_ascii_whitespace()) {
        buffer = (buffer << 6) | value(byte)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Standard base64 of `bytes`, the form a check prints a file in.
pub fn encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let word = chunk.iter().enumerate().fold(0u32, |word, (index, byte)| {
            word | (u32::from(*byte) << (16 - 8 * index))
        });
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(char::from(
                    ALPHABET[(word >> (18 - 6 * index) & 63) as usize],
                ));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_round_trips_through_decode() {
        for bytes in [&b""[..], b"h", b"he", b"hel", b"hello", &[0, 255, 128, 7]] {
            assert_eq!(decode(&encode(bytes)).as_deref(), Some(bytes));
        }
        assert_eq!(encode(b"hello"), "aGVsbG8=");
    }

    #[test]
    fn printed_files_are_read_back_and_bad_ones_say_why() {
        let output = "noise\nHAYDN-EVIDENCE-BEGIN a.txt\naGVs\nbG8=\nHAYDN-EVIDENCE-END\n\
                      HAYDN-EVIDENCE-BEGIN ../x\nAA==\nHAYDN-EVIDENCE-END\n\
                      HAYDN-EVIDENCE-BEGIN cut.png\niVBO";
        let found = printed(output);
        assert_eq!(found[0].bytes.as_deref(), Ok(&b"hello"[..]));
        assert!(found[1].bytes.is_err());
        assert!(found[2].bytes.as_ref().unwrap_err().contains("cut"));
    }
}
