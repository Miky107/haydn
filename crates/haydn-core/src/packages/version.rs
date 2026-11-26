//! Version order across SemVer, Go module versions and PEP 440 releases.
//! Returns `None` when the order is not defined by the common rules.

use std::cmp::Ordering;

/// Compare the dotted numeric release, then the suffix: a pre-release
/// sorts before its release and a post-release after it.
pub fn compare(a: &str, b: &str) -> Option<Ordering> {
    let (a_release, a_suffix) = split(a)?;
    let (b_release, b_suffix) = split(b)?;
    let length = a_release.len().max(b_release.len());
    let at = |release: &[u64], index| release.get(index).copied().unwrap_or(0);
    for index in 0..length {
        match at(&a_release, index).cmp(&at(&b_release, index)) {
            Ordering::Equal => {}
            order => return Some(order),
        }
    }
    let rank = |suffix: &str| match suffix {
        "" => 1,
        _ if suffix.starts_with("post") || suffix.starts_with('+') => 2,
        _ => 0,
    };
    match rank(a_suffix).cmp(&rank(b_suffix)) {
        Ordering::Equal if a_suffix == b_suffix => (a == b).then_some(Ordering::Equal),
        Ordering::Equal => identifiers(a_suffix, b_suffix),
        order => Some(order),
    }
}

fn split(version: &str) -> Option<(Vec<u64>, &str)> {
    let version = version.strip_prefix('v').unwrap_or(version);
    let end = version
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(version.len());
    let (release, suffix) = version.split_at(end);
    let release = release.strip_suffix('.').unwrap_or(release);
    let numbers = release
        .split('.')
        .map(|part| part.parse().ok())
        .collect::<Option<Vec<u64>>>()?;
    let suffix = suffix.trim_start_matches(['-', '.', '_']);
    Some((numbers, suffix))
}

/// Compare pre-release identifiers: numbers numerically, then text.
fn identifiers(a: &str, b: &str) -> Option<Ordering> {
    let parts = |text: &'_ str| -> Vec<String> {
        let mut parts = Vec::new();
        let mut current = String::new();
        for character in text.chars() {
            let boundary = current
                .chars()
                .last()
                .is_some_and(|last| last.is_ascii_digit() != character.is_ascii_digit());
            if (!character.is_ascii_alphanumeric() || boundary) && !current.is_empty() {
                parts.push(std::mem::take(&mut current));
            }
            if character.is_ascii_alphanumeric() {
                current.push(character);
            }
        }
        if !current.is_empty() {
            parts.push(current);
        }
        parts
    };
    let (a, b) = (parts(a), parts(b));
    for (x, y) in a.iter().zip(&b) {
        let order = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => x.cmp(y),
        };
        if order != Ordering::Equal {
            return Some(order);
        }
    }
    Some(a.len().cmp(&b.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Ordering::*;

    #[test]
    fn orders_common_version_schemes() {
        for (a, b, order) in [
            ("1.2.3", "1.10.0", Some(Less)),
            ("v0.3.0", "v0.2.9", Some(Greater)),
            ("1.0.0-alpha.1", "1.0.0", Some(Less)),
            ("1.0.0-alpha.2", "1.0.0-alpha.10", Some(Less)),
            ("2.0rc1", "2.0", Some(Less)),
            ("2.0.post1", "2.0", Some(Greater)),
            (
                "v0.0.0-20230101000000-abcdef",
                "v0.0.0-20240101000000-012345",
                Some(Less),
            ),
            ("1.0", "1.0.0", None),
            ("abcdef", "1.0.0", None),
        ] {
            assert_eq!(compare(a, b), order, "{a} {b}");
        }
    }
}
