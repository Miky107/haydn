//! The candidate-side lines a change touches, from the two texts of a file.

use std::collections::BTreeMap;

use crate::Result;
use crate::repository::RepositoryView;

/// Inclusive 1-based line ranges of the candidate's file, in order.
pub type Ranges = Vec<(u32, u32)>;

/// The files a change touches and, for each, the candidate lines it
/// changed. A file whose lines cannot be told apart (not text, too large to
/// align) is whole: `(1, u32::MAX)`.
pub type Changed = BTreeMap<String, Ranges>;

const WHOLE: (u32, u32) = (1, u32::MAX);
const FILE_LIMIT: usize = 1024 * 1024;
/// The most cells of the alignment table; larger middles count as changed.
const TABLE_LIMIT: usize = 4_000_000;

pub fn between(repository: &dyn RepositoryView, base: &str, candidate: &str) -> Result<Changed> {
    let objects = |tree: &str| -> Result<BTreeMap<String, String>> {
        Ok(repository
            .entries(tree)?
            .into_iter()
            .filter(|entry| entry.is_regular())
            .map(|entry| (entry.path, entry.object))
            .collect())
    };
    let before = objects(base)?;
    let after = objects(candidate)?;
    let mut changed = Changed::new();
    for (path, object) in &after {
        if before.get(path) == Some(object) {
            continue;
        }
        let text = |object: &str| {
            repository
                .blob(object, FILE_LIMIT)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
        };
        let ranges = match (before.get(path).map(|old| text(old)), text(object)) {
            (_, None) | (Some(None), _) => vec![WHOLE],
            (None, Some(new)) => vec![(
                1,
                u32::try_from(new.lines().count())
                    .unwrap_or(u32::MAX)
                    .max(1),
            )],
            (Some(Some(old)), Some(new)) => ranges(&old, &new),
        };
        changed.insert(path.clone(), ranges);
    }
    Ok(changed)
}

/// The lines `candidate` adds net of those it removes against `base`,
/// summed over the text files that differ. A file that is not text counts
/// nothing: it has no lines to weigh.
pub fn net(repository: &dyn RepositoryView, base: &str, candidate: &str) -> Result<i64> {
    let objects = |tree: &str| -> Result<BTreeMap<String, String>> {
        Ok(repository
            .entries(tree)?
            .into_iter()
            .filter(|entry| entry.is_regular())
            .map(|entry| (entry.path, entry.object))
            .collect())
    };
    let count = |object: &str| -> i64 {
        repository
            .blob(object, FILE_LIMIT)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .map_or(0, |text| i64::try_from(text.lines().count()).unwrap_or(0))
    };
    let (before, after) = (objects(base)?, objects(candidate)?);
    let mut net = 0;
    for path in before
        .keys()
        .chain(after.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let (old, new) = (before.get(path), after.get(path));
        if old != new {
            net += new.map_or(0, |object| count(object)) - old.map_or(0, |object| count(object));
        }
    }
    Ok(net)
}

/// How many lines the change from `old` to `new` rewrites: for each stretch
/// of changed lines, the larger of the lines it removes and the lines it
/// adds, so editing one line is one line, not two.
pub fn churn(old: &str, new: &str) -> u32 {
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let prefix = old
        .iter()
        .zip(&new)
        .take_while(|(left, right)| left == right)
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let (old_mid, new_mid) = (
        &old[prefix..old.len() - suffix],
        &new[prefix..new.len() - suffix],
    );
    let count = |lines: usize| u32::try_from(lines).unwrap_or(u32::MAX);
    if (old_mid.len() + 1).saturating_mul(new_mid.len() + 1) > TABLE_LIMIT {
        return count(old_mid.len().max(new_mid.len()));
    }
    let width = new_mid.len() + 1;
    let mut table = vec![0u32; (old_mid.len() + 1) * width];
    for i in (0..old_mid.len()).rev() {
        for j in (0..new_mid.len()).rev() {
            table[i * width + j] = if old_mid[i] == new_mid[j] {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let (mut added, mut removed, mut total) = (0usize, 0usize, 0usize);
    while i < old_mid.len() || j < new_mid.len() {
        if i < old_mid.len() && j < new_mid.len() && old_mid[i] == new_mid[j] {
            total += added.max(removed);
            (added, removed) = (0, 0);
            i += 1;
            j += 1;
        } else if j < new_mid.len()
            && (i == old_mid.len() || table[i * width + j + 1] >= table[(i + 1) * width + j])
        {
            added += 1;
            j += 1;
        } else {
            removed += 1;
            i += 1;
        }
    }
    count(total + added.max(removed))
}

/// Whether `[start, end]` meets any of `ranges`.
pub fn intersects(ranges: &[(u32, u32)], start: u32, end: u32) -> bool {
    ranges
        .iter()
        .any(|&(from, to)| from <= end.max(start) && start <= to)
}

pub fn ranges(old: &str, new: &str) -> Ranges {
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let prefix = old
        .iter()
        .zip(&new)
        .take_while(|(left, right)| left == right)
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let (old_mid, new_mid) = (
        &old[prefix..old.len() - suffix],
        &new[prefix..new.len() - suffix],
    );
    let mut touched = vec![false; new.len() + 2];
    let mark = |touched: &mut Vec<bool>, line: usize| {
        if let Some(slot) = touched.get_mut(line) {
            *slot = true;
        }
    };
    if (old_mid.len() + 1).saturating_mul(new_mid.len() + 1) > TABLE_LIMIT {
        for line in 0..new_mid.len() {
            mark(&mut touched, prefix + line + 1);
        }
    } else {
        // Longest common subsequence of the middles, then each gap.
        let width = new_mid.len() + 1;
        let mut table = vec![0u32; (old_mid.len() + 1) * width];
        for i in (0..old_mid.len()).rev() {
            for j in (0..new_mid.len()).rev() {
                table[i * width + j] = if old_mid[i] == new_mid[j] {
                    table[(i + 1) * width + j + 1] + 1
                } else {
                    table[(i + 1) * width + j].max(table[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        // Where the current gap deleted old lines without adding any.
        let mut deleted_at: Option<usize> = None;
        let mut added = false;
        let close = |touched: &mut Vec<bool>, deleted_at: &mut Option<usize>, added: &mut bool| {
            if let (Some(at), false) = (deleted_at.take(), *added) {
                mark(touched, prefix + at);
                mark(touched, prefix + at + 1);
            }
            *added = false;
        };
        while i < old_mid.len() || j < new_mid.len() {
            if i < old_mid.len() && j < new_mid.len() && old_mid[i] == new_mid[j] {
                close(&mut touched, &mut deleted_at, &mut added);
                i += 1;
                j += 1;
            } else if j < new_mid.len()
                && (i == old_mid.len() || table[i * width + j + 1] >= table[(i + 1) * width + j])
            {
                mark(&mut touched, prefix + j + 1);
                added = true;
                j += 1;
            } else {
                deleted_at.get_or_insert(j);
                i += 1;
            }
        }
        close(&mut touched, &mut deleted_at, &mut added);
    }
    if new.is_empty() {
        return vec![(1, 1)];
    }
    let mut ranges: Ranges = Vec::new();
    for (line, _) in touched
        .iter()
        .enumerate()
        .take(new.len() + 1)
        .skip(1)
        .filter(|(_, touched)| **touched)
    {
        {
            let line = u32::try_from(line).unwrap_or(u32::MAX);
            match ranges.last_mut() {
                Some(last) if last.1 + 1 == line => last.1 = line,
                _ => ranges.push((line, line)),
            }
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(count: usize) -> String {
        (1..=count).map(|n| format!("line {n}\n")).collect()
    }

    #[test]
    fn an_edited_line_is_the_only_touched_one() {
        let old = lines(10);
        let new = old.replace("line 4\n", "changed\n");
        assert_eq!(ranges(&old, &new), vec![(4, 4)]);
    }

    #[test]
    fn inserted_lines_are_touched_and_the_rest_shift() {
        let old = lines(6);
        let new = old.replace("line 3\n", "line 3\nnew a\nnew b\n");
        assert_eq!(ranges(&old, &new), vec![(4, 5)]);
    }

    #[test]
    fn a_deletion_touches_the_lines_beside_it() {
        let old = lines(6);
        let new = old.replace("line 3\n", "");
        assert_eq!(ranges(&old, &new), vec![(2, 3)]);
    }

    #[test]
    fn identical_text_touches_nothing_and_a_new_file_is_whole() {
        assert!(ranges(&lines(3), &lines(3)).is_empty());
        assert_eq!(ranges("", &lines(3)), vec![(1, 3)]);
    }

    #[test]
    fn churn_counts_a_rewritten_line_once_and_separate_stretches_apart() {
        let old = lines(12);
        assert_eq!(churn(&old, &old), 0);
        assert_eq!(churn(&old, &old.replace("line 4\n", "changed\n")), 1);
        assert_eq!(churn(&old, &old.replace("line 4\n", "a\nb\nc\n")), 3);
        assert_eq!(churn(&old, &old.replace("line 3\n", "")), 1);
        // One line removed here and another added there: two stretches.
        let moved = old
            .replace("line 3\n", "")
            .replace("line 9\n", "line 9\nextra\n");
        assert_eq!(churn(&old, &moved), 2);
        assert_eq!(churn("", &lines(3)), 3);
    }

    #[test]
    fn a_range_meets_a_span_that_overlaps_it() {
        assert!(intersects(&[(5, 7)], 7, 9));
        assert!(intersects(&[(5, 7)], 1, 5));
        assert!(!intersects(&[(5, 7)], 8, 9));
    }
}
