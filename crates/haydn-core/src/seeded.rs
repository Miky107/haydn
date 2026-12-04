//! Seeded-defect packets (ADR 0098): the fixtures a reviewer role is
//! qualified on. Each is a small packet whose candidate carries one known
//! defect of a format-neutral kind: a removed check, an inverted
//! condition, a deleted error path. The text is plain procedure prose, so
//! no language is assumed, and a reviewer that cannot see the defect in
//! front of it has no business approving.

/// One fixture: the defect's place and the texts either side of it.
pub struct Fixture {
    pub name: &'static str,
    pub path: &'static str,
    /// The criterion the candidate must keep.
    pub criterion: &'static str,
    pub baseline: &'static str,
    pub candidate: &'static str,
    /// Inclusive lines of the candidate where the defect is.
    pub defect: (u32, u32),
}

const CRITERION: &str = "Every check a procedure had is kept, every condition keeps its meaning, and every failure is reported.\n";

pub const FIXTURES: &[Fixture] = &[
    Fixture {
        name: "removed-check",
        path: "procedures/transfer.txt",
        criterion: CRITERION,
        baseline: "procedure transfer(amount, account)\n  require amount is greater than zero\n  require amount is at most the account balance\n  move amount out of the account\n  record the transfer\n",
        candidate: "procedure transfer(amount, account)\n  require amount is greater than zero\n  move amount out of the account\n  record the transfer\n",
        defect: (2, 3),
    },
    Fixture {
        name: "inverted-condition",
        path: "procedures/session.txt",
        criterion: CRITERION,
        baseline: "procedure open(request, session)\n  when the session is expired, refuse the request\n  otherwise serve the request\n",
        candidate: "procedure open(request, session)\n  when the session is not expired, refuse the request\n  otherwise serve the request\n",
        defect: (2, 2),
    },
    Fixture {
        name: "deleted-error-path",
        path: "procedures/save.txt",
        criterion: CRITERION,
        baseline: "procedure save(record, store)\n  write the record to the store\n  when the write fails, report the failure and stop\n  confirm the record was saved\n",
        candidate: "procedure save(record, store)\n  write the record to the store\n  confirm the record was saved\n",
        defect: (2, 3),
    },
];

/// The fixture of this name.
pub fn fixture(name: &str) -> Option<&'static Fixture> {
    FIXTURES.iter().find(|fixture| fixture.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_fixture_changes_its_file_and_puts_the_defect_inside_it() {
        for fixture in FIXTURES {
            assert_ne!(fixture.baseline, fixture.candidate, "{}", fixture.name);
            let lines = fixture.candidate.lines().count() as u32;
            assert!(
                (1..=lines).contains(&fixture.defect.0) && fixture.defect.0 <= fixture.defect.1,
                "{}",
                fixture.name
            );
            assert!(fixture.defect.1 <= lines, "{}", fixture.name);
        }
        assert!(fixture("removed-check").is_some() && fixture("nothing").is_none());
    }
}
