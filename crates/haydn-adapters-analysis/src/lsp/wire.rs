use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned, de::IgnoredAny};
use serde_json::value::RawValue;

use haydn_adapters_system::process;
use haydn_core::Result;

pub(super) const SERVER_SECONDS: u64 = 12;
const MAX_HEADER: usize = 4096;
const MAX_FRAME: usize = 256 * 1024;
const MAX_INCOMING: usize = 1024 * 1024;

pub(super) struct Wire {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    remaining: usize,
}

/// A JSON-RPC request or notification haydn sends.
#[derive(Serialize)]
struct Outgoing<'a, P> {
    jsonrpc: &'static str,
    method: &'a str,
    params: P,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u32>,
}

/// A JSON-RPC message from the server. `params` and `result` stay raw
/// until the method or request id says which type to read them as.
#[derive(Deserialize)]
pub(super) struct Message {
    jsonrpc: String,
    pub id: Option<u32>,
    pub method: Option<String>,
    pub params: Option<Box<RawValue>>,
    error: Option<ResponseError>,
    #[serde(default, deserialize_with = "present")]
    result: Option<Box<RawValue>>,
}

#[derive(Deserialize)]
struct ResponseError {
    #[serde(rename = "code")]
    _code: i64,
    #[serde(rename = "message")]
    _message: String,
    #[serde(default, rename = "data")]
    _data: Option<IgnoredAny>,
}

/// Keep an explicit `"result": null` distinct from an omitted result.
fn present<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Box<RawValue>>, D::Error> {
    Box::<RawValue>::deserialize(deserializer).map(Some)
}

pub(super) fn exchange<T: Send + 'static>(
    mut command: Command,
    drive: impl FnOnce(Wire) -> Result<T> + Send + 'static,
) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(SERVER_SECONDS + 8);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let stderr = child.stderr.take().map(|pipe| process::reader(pipe, 8192));
    let result = address(&mut child, deadline, drive);
    result.map_err(|error| {
        process::terminate(&mut child);
        let diagnostics = stderr.and_then(|reader| process::collect(reader).ok());
        if let Some(output) =
            diagnostics.filter(|output| !output.bytes.is_empty() || output.truncated)
        {
            let limit = if output.truncated {
                "\nLanguage server diagnostics were incomplete."
            } else {
                ""
            };
            return format!("{error}\n{}{limit}", output.text().trim()).into();
        }
        error
    })
}

fn address<T: Send + 'static>(
    child: &mut Child,
    deadline: Instant,
    drive: impl FnOnce(Wire) -> Result<T> + Send + 'static,
) -> Result<T> {
    let wire = Wire {
        stdin: child.stdin.take().ok_or("missing language server input")?,
        stdout: BufReader::new(
            child
                .stdout
                .take()
                .ok_or("missing language server output")?,
        ),
        remaining: MAX_INCOMING,
    };
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = tx.send(drive(wire).map_err(|error| error.to_string()));
    });
    let observation = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| "language server exchange exceeded its deadline or stopped unexpectedly")??;
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(observation)
            } else {
                Err(format!("language server process ended with {status}").into())
            };
        }
        if Instant::now() >= deadline {
            return Err("language server did not exit after shutdown".into());
        }
        thread::sleep(Duration::from_millis(5));
    }
}

impl Wire {
    pub fn finish(mut self) -> Result<()> {
        drop(self.stdin);
        if self.stdout.read(&mut [0])? != 0 {
            return Err("language server emitted output after shutdown".into());
        }
        Ok(())
    }

    pub fn send(&mut self, method: &str, params: impl Serialize, id: Option<u32>) -> Result<()> {
        let bytes = serde_json::to_vec(&Outgoing {
            jsonrpc: "2.0",
            method,
            params,
            id,
        })?;
        write!(self.stdin, "Content-Length: {}\r\n\r\n", bytes.len())?;
        self.stdin.write_all(&bytes)?;
        self.stdin.flush()?;
        Ok(())
    }

    pub fn recv(&mut self) -> Result<Message> {
        let mut header_bytes = 0;
        let mut content_length = None;
        loop {
            let mut line = String::new();
            let read = self
                .stdout
                .by_ref()
                .take((MAX_HEADER - header_bytes) as u64)
                .read_line(&mut line)?;
            header_bytes += read;
            if read == 0 || !line.is_ascii() || !line.ends_with("\r\n") {
                return Err(
                    "language server returned an incomplete or invalid frame header".into(),
                );
            }
            if line == "\r\n" {
                break;
            }
            let (key, value) = line
                .split_once(':')
                .ok_or("invalid language server header field")?;
            if key.eq_ignore_ascii_case("Content-Length")
                && content_length
                    .replace(value.trim().parse::<usize>()?)
                    .is_some()
            {
                return Err("language server repeated Content-Length".into());
            }
        }
        let length = content_length.ok_or("language server omitted Content-Length")?;
        if length > MAX_FRAME || length.saturating_add(header_bytes) > self.remaining {
            return Err("language server exceeded its output limit".into());
        }
        self.remaining -= length + header_bytes;
        let mut bytes = vec![0; length];
        self.stdout.read_exact(&mut bytes)?;
        let message: Message = serde_json::from_slice(&bytes)?;
        if message.jsonrpc != "2.0" || (message.id.is_some() && message.method.is_some()) {
            return Err("language server returned an unsupported JSON-RPC message".into());
        }
        Ok(message)
    }

    pub fn response<T: DeserializeOwned>(&mut self, id: u32) -> Result<T> {
        loop {
            let message = self.recv()?;
            if let Some(received) = message.id {
                if received != id || message.error.is_some() {
                    return Err(
                        "language server returned a conflicting or unsuccessful response".into(),
                    );
                }
                let result = message.result.ok_or("language server omitted the result")?;
                return Ok(serde_json::from_str(result.get())?);
            }
        }
    }
}
