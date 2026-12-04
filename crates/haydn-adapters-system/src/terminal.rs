use std::io::{self, BufRead, IsTerminal, Write};

use haydn_core::{Result, coordinator::ports::Operator};

pub struct TerminalOperator;

impl Operator for TerminalOperator {
    fn require_available(&self) -> Result<()> {
        if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            return Err("operator confirmation requires an interactive terminal".into());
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

    fn choose(&self, presentation: &str, count: usize) -> Result<Vec<usize>> {
        self.require_available()?;
        let mut error = io::stderr().lock();
        writeln!(error, "{presentation}")?;
        write!(
            error,
            "Type approve for all {count}, approve 1,3 for some, or anything else for none: "
        )?;
        error.flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        Ok(approved_positions(line.trim(), count))
    }
}

/// The zero-based positions an answer approves: `approve` for every item,
/// `approve 1,3` for the numbered ones, and nothing for anything else.
fn approved_positions(answer: &str, count: usize) -> Vec<usize> {
    let Some(rest) = answer.strip_prefix("approve") else {
        return Vec::new();
    };
    let rest = rest.trim();
    if rest.is_empty() {
        return (0..count).collect();
    }
    let mut chosen = Vec::new();
    for part in rest.split(',') {
        match part.trim().parse::<usize>() {
            Ok(number) if (1..=count).contains(&number) => {
                if !chosen.contains(&(number - 1)) {
                    chosen.push(number - 1);
                }
            }
            // An answer that names something else approves nothing.
            _ => return Vec::new(),
        }
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::approved_positions;

    #[test]
    fn an_answer_approves_all_some_or_none() {
        assert_eq!(approved_positions("approve", 3), [0, 1, 2]);
        assert_eq!(approved_positions("approve 1,3", 3), [0, 2]);
        assert_eq!(approved_positions("approve 2", 3), [1]);
        assert!(approved_positions("approve 4", 3).is_empty());
        assert!(approved_positions("approve 1,x", 3).is_empty());
        assert!(approved_positions("yes", 3).is_empty());
        assert!(approved_positions("", 3).is_empty());
    }
}
