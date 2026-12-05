use std::io::{self, BufRead, IsTerminal, Write};

use haydn_core::{
    Result,
    coordinator::ports::{Choice, Operator},
};

pub struct TerminalOperator;

impl Operator for TerminalOperator {
    fn require_available(&self) -> Result<()> {
        if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            return Err("this needs the user's confirmation and this host cannot carry it: the command has no interactive terminal, and no host here reports the user's answers (one that does says so at session start). Tell the user that this action cannot be approved from here; retrying will not change it".into());
        }
        Ok(())
    }

    fn confirm(&self, presentation: &str, word: &str) -> Result<bool> {
        self.require_available()?;
        let mut error = io::stderr().lock();
        writeln!(error, "{presentation}")?;
        write!(error, "Type {word} to proceed: ")?;
        error.flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        Ok(line.trim() == word)
    }

    fn choose(&self, heading: &str, items: &[Choice]) -> Result<Vec<Option<bool>>> {
        self.require_available()?;
        let mut error = io::stderr().lock();
        writeln!(error, "{heading}")?;
        for (index, item) in items.iter().enumerate() {
            writeln!(error, "\n[{}] {}\n{}", index + 1, item.label, item.text)?;
        }
        write!(
            error,
            "Type approve for all {count}, approve 1,3 to approve those and reject the rest, reject for none, or anything else to decide nothing: ",
            count = items.len()
        )?;
        error.flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        Ok(verdicts(line.trim(), items.len()))
    }
}

/// A verdict for each of `count` items from one typed answer: `approve` for
/// every item, `approve 1,3` for the numbered ones with the rest rejected,
/// `reject` for every item, and no verdict on any for anything else.
fn verdicts(answer: &str, count: usize) -> Vec<Option<bool>> {
    let undecided = vec![None; count];
    if answer == "reject" {
        return vec![Some(false); count];
    }
    let Some(rest) = answer.strip_prefix("approve") else {
        return undecided;
    };
    let rest = rest.trim();
    if rest.is_empty() {
        return vec![Some(true); count];
    }
    let mut verdicts = vec![Some(false); count];
    for part in rest.split(',') {
        match part.trim().parse::<usize>() {
            Ok(number) if (1..=count).contains(&number) => verdicts[number - 1] = Some(true),
            // An answer that names something else decides nothing.
            _ => return undecided,
        }
    }
    verdicts
}

#[cfg(test)]
mod tests {
    use super::verdicts;

    const YES: Option<bool> = Some(true);
    const NO: Option<bool> = Some(false);

    #[test]
    fn an_answer_approves_rejects_or_decides_nothing_for_each_item() {
        assert_eq!(verdicts("approve", 3), [YES, YES, YES]);
        assert_eq!(verdicts("approve 1,3", 3), [YES, NO, YES]);
        assert_eq!(verdicts("approve 2", 3), [NO, YES, NO]);
        assert_eq!(verdicts("reject", 2), [NO, NO]);
        for undecided in ["approve 4", "approve 1,x", "yes", "no", ""] {
            assert_eq!(verdicts(undecided, 3), [None, None, None], "{undecided}");
        }
    }
}
