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
}
