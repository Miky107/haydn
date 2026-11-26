//! Trial runners for fact evaluations (ADR 0053 rule 5). This release ships
//! no model or grader; the composition root selects a scripted runner for
//! reproducible tests.

use haydn_core::Result;
use haydn_core::coordinator::{FactCase, TrialGrade, ports::TrialRunner};

/// No runner configured: every evaluation stays a coverage gap.
pub struct Unconfigured;

impl TrialRunner for Unconfigured {
    fn run(&self, _: &FactCase, _: u32) -> Result<Option<Vec<TrialGrade>>> {
        Ok(None)
    }
}

/// Grades read from a comma-separated script such as `wrong,wrong,correct`.
/// It returns every scripted grade, even past the budget, so the core's
/// budget check stays observable.
pub struct Scripted(pub Vec<TrialGrade>);

impl Scripted {
    pub fn parse(script: &str) -> Result<Self> {
        script
            .split(',')
            .map(|grade| match grade.trim() {
                "correct" => Ok(TrialGrade::Correct),
                "wrong" => Ok(TrialGrade::Wrong),
                "refused" => Ok(TrialGrade::Refused),
                other => Err(format!("unknown trial grade {other:?}").into()),
            })
            .collect::<Result<_>>()
            .map(Self)
    }
}

impl TrialRunner for Scripted {
    fn run(&self, _: &FactCase, _: u32) -> Result<Option<Vec<TrialGrade>>> {
        Ok(Some(self.0.clone()))
    }
}
