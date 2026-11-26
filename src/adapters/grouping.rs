//! Change groupers for out-of-scope review packets (ADR 0017). This release
//! ships no model grouper; changes are grouped by directory only.

use std::collections::BTreeMap;
use std::path::Path;

use haydn_core::Result;
use haydn_core::coordinator::{ChangeGroup, GroupingRequest, ports::ChangeGrouper};

/// Groups paths by their parent directory, in path order, and explains none.
pub struct ByDirectory;

impl ChangeGrouper for ByDirectory {
    fn basis(&self) -> String {
        "directory".to_owned()
    }

    fn group(&self, request: &GroupingRequest<'_>) -> Result<Vec<ChangeGroup>> {
        let mut groups: BTreeMap<&Path, Vec<String>> = BTreeMap::new();
        for path in request.paths {
            let parent = Path::new(path).parent().unwrap_or(Path::new(""));
            groups.entry(parent).or_default().push(path.clone());
        }
        Ok(groups
            .into_values()
            .map(|mut paths| {
                paths.sort();
                ChangeGroup {
                    paths,
                    explanation: None,
                }
            })
            .collect())
    }
}
