use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use haydn_core::Result;
pub use haydn_core::output::Output;

#[derive(Debug)]
pub struct Capture {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: Output,
    pub stderr: Output,
}

pub fn capture(
    command: Command,
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
) -> Result<Capture> {
    capture_with_input(command, Stdio::null(), timeout, stdout_limit, stderr_limit)
}

pub fn capture_with_input(
    command: Command,
    input: Stdio,
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
) -> Result<Capture> {
    capture_process(command, input, None, timeout, stdout_limit, stderr_limit)
}

pub fn capture_with_bytes(
    command: Command,
    bytes: Vec<u8>,
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
) -> Result<Capture> {
    capture_process(
        command,
        Stdio::piped(),
        Some(bytes),
        timeout,
        stdout_limit,
        stderr_limit,
    )
}

fn capture_process(
    mut command: Command,
    input: Stdio,
    bytes: Option<Vec<u8>>,
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
) -> Result<Capture> {
    let mut child = command
        .stdin(input)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let writer = if let Some(bytes) = bytes {
        let mut stdin = child.stdin.take().ok_or("missing stdin pipe")?;
        Some(thread::spawn(move || stdin.write_all(&bytes)))
    } else {
        None
    };
    let stdout = reader(
        child.stdout.take().ok_or("missing stdout pipe")?,
        stdout_limit,
    );
    let stderr = reader(
        child.stderr.take().ok_or("missing stderr pipe")?,
        stderr_limit,
    );
    let start = Instant::now();
    let mut exit_code = None;
    let mut exited = false;
    let mut timed_out = false;
    loop {
        if !exited && let Some(status) = child.try_wait()? {
            exited = true;
            exit_code = status.code();
        }
        if exited
            && stdout.is_finished()
            && stderr.is_finished()
            && writer.as_ref().is_none_or(JoinHandle::is_finished)
        {
            break;
        }
        if start.elapsed() >= timeout {
            timed_out = true;
            terminate(&mut child);
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    if !timed_out && let Some(writer) = writer {
        writer.join().map_err(|_| "input writer panicked")??;
    }
    Ok(Capture {
        exit_code,
        timed_out,
        stdout: collect(stdout)?,
        stderr: collect(stderr)?,
    })
}

pub fn reader(
    mut pipe: impl Read + Send + 'static,
    limit: usize,
) -> JoinHandle<io::Result<Output>> {
    thread::spawn(move || {
        let mut kept = Output::default();
        let mut buffer = [0u8; 8192];
        loop {
            let read = pipe.read(&mut buffer)?;
            if read == 0 {
                return Ok(kept);
            }
            let space = limit.saturating_sub(kept.bytes.len());
            kept.bytes.extend_from_slice(&buffer[..read.min(space)]);
            kept.truncated |= read > space;
        }
    })
}

pub fn collect(reader: JoinHandle<io::Result<Output>>) -> Result<Output> {
    if reader.is_finished() {
        return Ok(reader.join().map_err(|_| "output reader panicked")??);
    }
    Ok(Output {
        bytes: Vec::new(),
        truncated: true,
    })
}

pub fn terminate(child: &mut Child) {
    let group = format!("-{}", child.id());
    let _ = Command::new("/bin/kill")
        .args(["-KILL", "--", &group])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    let _ = child.wait();
}
