//! The design record's seams (ADR 0100). A design that moves a boundary
//! says where the tests attach before any criterion is recorded, so the
//! criteria that follow are written against a place a test can reach. That
//! the seams are good is judgment, and the playbook shows them to the user.

use crate::kinds::WorkKind;

/// Journal tags of the design record. The newest entry of each wins.
pub const BOUNDARY_TAG: &str = "design:boundary";
pub const SEAMS_TAG: &str = "design:seams";

/// What the design record says, as the journal holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub moves_boundary: bool,
    pub seams: Option<String>,
}

/// The entry that says a design moves a boundary, or keeps them.
pub fn boundary_text(moves: bool) -> &'static str {
    if moves {
        "moves a boundary"
    } else {
        "keeps every boundary"
    }
}

/// The record from the texts of its tagged entries, oldest first.
pub fn record(boundary: &[String], seams: &[String]) -> Record {
    Record {
        moves_boundary: boundary
            .last()
            .is_some_and(|text| text == boundary_text(true)),
        seams: seams
            .last()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty()),
    }
}

/// Whether the first criterion must wait: the run is a feature or a
/// refactor, its design moves a boundary, and no seams are named.
pub fn seams_missing(kind: Option<WorkKind>, record: &Record) -> bool {
    matches!(kind, Some(WorkKind::Feature | WorkKind::Refactor))
        && record.moves_boundary
        && record.seams.is_none()
}

pub const SEAMS_REFUSAL: &str = "this design moves a boundary, so name its seams before any criterion: where the tests attach. Record them with `haydn design record --moves-boundary --seams \"WHERE\"`, and show them to the user";

#[cfg(test)]
mod tests {
    use super::*;

    fn moves(seams: Option<&str>) -> Record {
        record(
            &[boundary_text(true).to_owned()],
            &seams.map(str::to_owned).into_iter().collect::<Vec<_>>(),
        )
    }

    #[test]
    fn a_feature_or_refactor_that_moves_a_boundary_needs_seams() {
        for kind in [WorkKind::Feature, WorkKind::Refactor] {
            assert!(seams_missing(Some(kind), &moves(None)));
            assert!(seams_missing(Some(kind), &moves(Some("  "))));
            assert!(!seams_missing(
                Some(kind),
                &moves(Some("the importer port"))
            ));
        }
    }

    #[test]
    fn nothing_else_needs_them() {
        assert!(!seams_missing(Some(WorkKind::Bugfix), &moves(None)));
        assert!(!seams_missing(Some(WorkKind::Perf), &moves(None)));
        assert!(!seams_missing(None, &moves(None)));
        // No design record, or one that keeps the boundaries.
        assert!(!seams_missing(Some(WorkKind::Feature), &Record::default()));
        let kept = record(&[boundary_text(false).to_owned()], &[]);
        assert!(!seams_missing(Some(WorkKind::Feature), &kept));
    }

    #[test]
    fn the_newest_entry_wins() {
        let later = record(
            &[
                boundary_text(true).to_owned(),
                boundary_text(false).to_owned(),
            ],
            &[],
        );
        assert!(!later.moves_boundary);
        let named = record(&[], &["old".to_owned(), "new".to_owned()]);
        assert_eq!(named.seams.as_deref(), Some("new"));
    }
}
