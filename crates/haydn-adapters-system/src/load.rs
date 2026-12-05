//! The machine's load: the one-minute load average and the core count, read
//! from the host without a native call. A measurement records both at its
//! start and end, so a set taken on a busy machine can be labelled.

use crate::pathfs;
use std::process::Command;
use std::time::Duration;

use haydn_core::Result;
use haydn_core::performance::Load;

use crate::process::capture;

/// The load now. `HAYDN_TEST_LOAD` and `HAYDN_TEST_CORES` pin it for
/// tests, the way `HAYDN_TEST_CLOCK` pins the clock.
pub fn sample() -> Result<Load> {
    let load_milli = match std::env::var("HAYDN_TEST_LOAD") {
        Ok(text) => milli(&text)?,
        Err(_) => host_load()?,
    };
    let cores = match std::env::var("HAYDN_TEST_CORES") {
        Ok(text) => text.trim().parse::<u32>()?,
        Err(_) => u32::try_from(std::thread::available_parallelism()?.get())?,
    };
    Ok(Load {
        load_milli,
        cores: cores.max(1),
    })
}

fn host_load() -> Result<u64> {
    if let Ok(text) = pathfs::read_to_string("/proc/loadavg") {
        return milli(text.split_whitespace().next().unwrap_or_default());
    }
    let mut command = Command::new("sysctl");
    command.args(["-n", "vm.loadavg"]);
    let output = capture(command, Duration::from_secs(10), 4096, 4096)
        .map_err(|error| format!("cannot read the machine load: {error}"))?;
    // "{ 1.55 1.70 1.80 }"
    let text = String::from_utf8_lossy(&output.stdout.bytes).into_owned();
    let first = text
        .split_whitespace()
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))
        .ok_or("cannot read the machine load: no load average on this host")?;
    milli(first)
}

/// A decimal such as `1.55` in thousandths, without a float.
fn milli(text: &str) -> Result<u64> {
    let text = text.trim();
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(format!("{text:?} is not a load average").into());
    }
    let digits: String = fraction.chars().chain("000".chars()).take(3).collect();
    Ok(whole.parse::<u64>()? * 1000 + digits.parse::<u64>()?)
}

#[cfg(test)]
mod tests {
    use super::milli;

    #[test]
    fn a_decimal_reads_in_thousandths() {
        assert_eq!(milli("1.55").unwrap(), 1550);
        assert_eq!(milli("0.07").unwrap(), 70);
        assert_eq!(milli("12").unwrap(), 12_000);
        assert_eq!(milli("3.0004").unwrap(), 3000);
        assert!(milli("-1").is_err());
        assert!(milli("x").is_err());
    }
}
