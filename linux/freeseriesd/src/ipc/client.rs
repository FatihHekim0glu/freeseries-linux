//! A blocking client of the daemon's socket, for `freeseriesd ctl <cmd> [json]` and
//! `freeseriesd action <id>` (and the sandbox tests). One request at a time; events that arrive while
//! waiting for the reply are skipped.
//!
//! `ctl` exits 0 with the reply on stdout, 1 when the daemon answered `err` (on stderr), 2 for a usage
//! error (main.rs), and 3 when the daemon is not running or the connection failed, so scripts can tell
//! "not running" apart (the ipc-protocol pre-work's codes).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

/// How long `ctl` waits for a reply.
pub const PATIENCE: Duration = Duration::from_secs(30);
/// `ctl`'s exit code when the daemon answered `err`.
pub const EXIT_DAEMON_ERROR: i32 = 1;
/// `ctl`'s exit code when the daemon is not running, or the connection failed or timed out.
pub const EXIT_NOT_RUNNING: i32 = 3;

/// Why a call has no `ok` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Not running, the connection broke, or no reply within `PATIENCE`.
    Io(String),
    /// The daemon answered `{"err": ...}`.
    Daemon(String),
}

impl Error {
    /// The `ctl` exit code for this error.
    pub fn exit_code(&self) -> i32 {
        match self {
            Error::Io(_) => EXIT_NOT_RUNNING,
            Error::Daemon(_) => EXIT_DAEMON_ERROR,
        }
    }

    /// The text: the daemon's error, or what went wrong with the connection.
    pub fn text(&self) -> &str {
        match self {
            Error::Io(e) | Error::Daemon(e) => e,
        }
    }

    pub fn contains(&self, part: &str) -> bool {
        self.text().contains(part)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.text())
    }
}

pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next: u64,
}

impl Client {
    /// Connects and says `hello` as `ctl`. Returns the hello reply too.
    pub fn connect(socket: &Path) -> Result<(Client, Value), Error> {
        let io = |e: std::io::Error| Error::Io(e.to_string());
        let stream = UnixStream::connect(socket).map_err(|e| {
            Error::Io(format!(
                "freeseriesd is not running ({}: {e})",
                socket.display()
            ))
        })?;
        stream.set_read_timeout(Some(PATIENCE)).map_err(io)?;
        let writer = stream.try_clone().map_err(io)?;
        let mut client = Client {
            reader: BufReader::new(stream),
            writer,
            next: 1,
        };
        let hello = client.call(
            "hello",
            json!({ "client": "ctl", "pid": std::process::id() }),
        )?;
        Ok((client, hello))
    }

    /// Sends one command and waits for its reply: `Ok` is the `ok` value.
    pub fn call(&mut self, cmd: &str, args: Value) -> Result<Value, Error> {
        let id = self.next;
        self.next += 1;
        let mut line = serde_json::to_vec(&json!({ "id": id, "cmd": cmd, "args": args }))
            .map_err(|e| Error::Io(e.to_string()))?;
        line.push(b'\n');
        self.writer
            .write_all(&line)
            .map_err(|e| Error::Io(format!("freeseriesd went away: {e}")))?;
        let mut buf = String::new();
        loop {
            buf.clear();
            match self.reader.read_line(&mut buf) {
                Ok(0) => return Err(Error::Io("freeseriesd closed the connection".into())),
                Ok(_) => {}
                Err(e) => return Err(Error::Io(format!("no reply from freeseriesd: {e}"))),
            }
            let Ok(msg) = serde_json::from_str::<Value>(&buf) else {
                continue;
            };
            if msg.get("id").and_then(Value::as_u64) != Some(id) {
                continue; // an event, or a stale reply
            }
            if let Some(err) = msg.get("err") {
                return Err(Error::Daemon(
                    err.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| err.to_string()),
                ));
            }
            return Ok(msg.get("ok").cloned().unwrap_or(Value::Null));
        }
    }
}

/// `ctl`'s optional JSON argument: an object, or nothing (`{}`).
pub fn parse_args(args: Option<&str>) -> Result<Value, String> {
    match args.map(serde_json::from_str::<Value>) {
        None => Ok(json!({})),
        Some(Ok(v @ Value::Object(_))) => Ok(v),
        Some(Ok(_)) => Err("the arguments must be a JSON object".into()),
        Some(Err(e)) => Err(format!("the arguments are not JSON: {e}")),
    }
}

/// `freeseriesd ctl <cmd> [json]`: prints the reply as JSON on stdout (exit 0), or the error on stderr
/// (exit 1 for the daemon's `err`, 3 when it is not running or the connection failed).
pub fn ctl(socket: &Path, cmd: &str, args: Value) -> i32 {
    match Client::connect(socket).and_then(|(mut c, _)| c.call(cmd, args)) {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            0
        }
        Err(e) => {
            eprintln!("freeseriesd ctl {cmd}: {e}");
            e.exit_code()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctl_arguments_are_one_json_object() {
        assert_eq!(parse_args(None), Ok(json!({})));
        assert_eq!(
            parse_args(Some(r#"{"afterEq":true}"#)),
            Ok(json!({ "afterEq": true }))
        );
        assert!(parse_args(Some("[1]")).is_err());
        assert!(parse_args(Some("{")).is_err());
    }

    #[test]
    fn not_running_exits_3_and_a_daemon_error_1() {
        let missing =
            std::env::temp_dir().join(format!("fsd-no-daemon-{}/daemon.sock", std::process::id()));
        let e = Client::connect(&missing).err().unwrap();
        assert_eq!(e.exit_code(), EXIT_NOT_RUNNING, "{e}");
        assert!(e.contains("not running"), "{e}");
        assert_eq!(ctl(&missing, "list_outputs", json!({})), 3);
        assert_eq!(Error::Daemon("unknown command: x".into()).exit_code(), 1);
    }
}
