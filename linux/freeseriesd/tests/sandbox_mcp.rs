//! WP16 acceptance: the MCP door (`freeseriesd::mcp`) and its daemon wiring.
//!
//! Part 1 (plain `cargo test`, no PipeWire): the endpoint against the ORIGINAL `agent.rs` (the daemon's
//! `shared::agent`, compiled from app/src-tauri by `#[path]`) over real loopback sockets, byte for byte;
//! deadlines from the timerfd alone; Stage 1 forwarding and the 503 rules; the connection cap.
//!
//! Part 2 (`#[ignore]`, inside `tools/pw-sandbox/run.sh`, one daemon per test): `set_agent`, curl's
//! 401/403 (Stage 2: the daemon answers itself, no 503), no socket/fd/thread while off, their own agent-port pair (FREESERIES_AGENT_PORT), the
//! `log` stream, `about`, `open_log_folder`:
//!
//! ```sh
//! tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_mcp -- --ignored --test-threads=1
//! ```
#![cfg(target_os = "linux")]

use freeseriesd::mcp::{self, Endpoint, Handler, Reply, Step, Ticket, now_ms};
use freeseriesd::shared::agent;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// What both servers' handlers do with a message that passed the door.
fn echo(message: &str) -> Option<Option<String>> {
    if message == "nobody home" {
        None // Unavailable
    } else if message.contains("\"id\"") {
        Some(Some(message.to_string()))
    } else {
        Some(None) // a notification
    }
}

struct Theirs;
impl agent::Handler for Theirs {
    fn handle(&self, message: String) -> agent::Reply {
        match echo(&message) {
            None => agent::Reply::Unavailable,
            Some(Some(json)) => agent::Reply::Json(json),
            Some(None) => agent::Reply::Accepted,
        }
    }
}

struct Ours {
    warnings: Vec<String>,
}
impl Handler for Ours {
    fn handle(&mut self, _: Ticket, message: String, _: u64) -> Step {
        Step::Done(match echo(&message) {
            None => Reply::Unavailable,
            Some(Some(json)) => Reply::Json(json),
            Some(None) => Reply::Accepted,
        })
    }
    fn warn(&mut self, message: &str) {
        self.warnings.push(message.to_string());
    }
}

/// Our endpoint on its own thread, driven the way the daemon's loop would: poll its fd, dispatch.
struct Running {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn run_ours() -> Running {
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    let stopping = stop.clone();
    let thread = std::thread::spawn(move || {
        let mut ep = Endpoint::start(0, TOKEN.into()).unwrap();
        tx.send(ep.port()).unwrap();
        let mut handler = Ours {
            warnings: Vec::new(),
        };
        while !stopping.load(Ordering::Acquire) {
            let mut pfd = libc::pollfd {
                fd: ep.fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            unsafe { libc::poll(&mut pfd, 1, 20) };
            ep.dispatch(&mut handler, now_ms());
        }
    });
    Running {
        port: rx.recv().unwrap(),
        stop,
        thread: Some(thread),
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.thread.take().unwrap().join();
    }
}

struct Case {
    name: &'static str,
    parts: Vec<Vec<u8>>,
    pause_ms: u64,
    shutdown_write: bool,
}

fn case(name: &'static str, text: String) -> Case {
    Case {
        name,
        parts: vec![text.into_bytes()],
        pause_ms: 0,
        shutdown_write: false,
    }
}

fn post(port: u16, headers: &str, body: &str) -> String {
    format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\n{headers}\r\n{body}",
        body.len()
    )
}

fn corpus(port: u16) -> Vec<Case> {
    let auth = format!("Authorization: Bearer {TOKEN}\r\n");
    let rpc = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let big = format!(r#"{{"id":1,"pad":"{}"}}"#, "x".repeat(1024 * 1024 - 20));
    let mut cases = vec![
        case("ok", post(port, &auth, rpc)),
        case(
            "notification 202",
            post(
                port,
                &auth,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            ),
        ),
        case("empty body", post(port, &auth, "")),
        case("503", post(port, &auth, "nobody home")),
        case("no token", post(port, "", rpc)),
        case(
            "wrong token",
            post(
                port,
                "Authorization: Bearer 0123456789abcdef0123456789abcdee\r\n",
                rpc,
            ),
        ),
        case(
            "short token",
            post(port, "Authorization: Bearer 0123\r\n", rpc),
        ),
        case(
            "bearer lowercase",
            post(port, &format!("Authorization: bearer {TOKEN}\r\n"), rpc),
        ),
        case(
            "header name case",
            format!(
                "POST /mcp HTTP/1.1\r\nHOST: 127.0.0.1:{port}\r\nCONTENT-LENGTH: {}\r\nAUTHORIZATION:   Bearer {TOKEN}  \r\n\r\n{rpc}",
                rpc.len()
            ),
        ),
        case(
            "foreign origin",
            post(
                port,
                &format!("{auth}Origin: https://evil.example\r\n"),
                rpc,
            ),
        ),
        case(
            "our origin localhost",
            post(
                port,
                &format!("{auth}Origin: http://localhost:{port}\r\n"),
                rpc,
            ),
        ),
        case(
            "our origin ip",
            post(
                port,
                &format!("{auth}Origin: http://127.0.0.1:{port}\r\n"),
                rpc,
            ),
        ),
        case(
            "origin https us",
            post(
                port,
                &format!("{auth}Origin: https://127.0.0.1:{port}\r\n"),
                rpc,
            ),
        ),
        case(
            "origin null",
            post(port, &format!("{auth}Origin: null\r\n"), rpc),
        ),
        case(
            "protocol version ok",
            post(
                port,
                &format!("{auth}MCP-Protocol-Version: 2025-06-18\r\n"),
                rpc,
            ),
        ),
        case(
            "protocol version bad",
            post(
                port,
                &format!("{auth}MCP-Protocol-Version: 1999-01-01\r\n"),
                rpc,
            ),
        ),
        case(
            "dns rebinding",
            format!(
                "POST /mcp HTTP/1.1\r\nHost: evil.example:{port}\r\n{auth}Content-Length: 0\r\n\r\n"
            ),
        ),
        case(
            "host localhost",
            format!(
                "POST /mcp HTTP/1.1\r\nHost: localhost:{port}\r\n{auth}Content-Length: {}\r\n\r\n{rpc}",
                rpc.len()
            ),
        ),
        case(
            "host without port",
            format!("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Length: 0\r\n\r\n"),
        ),
        case(
            "no host",
            format!("POST /mcp HTTP/1.1\r\n{auth}Content-Length: 0\r\n\r\n"),
        ),
        case(
            "duplicate host, first wins",
            format!(
                "POST /mcp HTTP/1.1\r\nHost: evil.example\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Length: 0\r\n\r\n"
            ),
        ),
        case(
            "get 405",
            format!("GET /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}\r\n"),
        ),
        case(
            "delete 405",
            format!("DELETE /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}\r\n"),
        ),
        case(
            "other path 404",
            format!("POST /other HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}\r\n"),
        ),
        case(
            "path with query 404",
            format!("POST /mcp?x=1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}\r\n"),
        ),
        case(
            "chunked 400",
            format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Transfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n"
            ),
        ),
        case(
            "bad content-length",
            format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Length: twelve\r\n\r\n"
            ),
        ),
        case(
            "negative content-length",
            format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Length: -1\r\n\r\n"
            ),
        ),
        case(
            "body too long",
            format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Length: 1048577\r\n\r\n"
            ),
        ),
        case("largest body", post(port, &auth, &big)),
        // Exactly one byte past the 16 KiB limit and no end of headers: both servers have read every byte when
        // they refuse, so they close cleanly (FIN). A longer request leaves unread bytes in the server's
        // socket, the close then sends RST, and whether the 400 reaches the peer before it is a race on a
        // loaded host (the old 20 KiB case flaked on that).
        case("headers too long", {
            let head = format!("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Pad: ");
            let pad = 16 * 1024 + 1 - head.len();
            format!("{head}{}", "p".repeat(pad))
        }),
        case(
            "headers just fit",
            format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}X-Pad: {}\r\nContent-Length: 0\r\n\r\n",
                "p".repeat(15 * 1024)
            ),
        ),
        case(
            "extra bytes after body",
            format!("{}GARBAGE", post(port, &auth, rpc)),
        ),
        case(
            "no space in request line",
            format!("POST/mcp\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        ),
        case(
            "unicode in body",
            post(port, &auth, r#"{"id":"ünï😀","method":"ping"}"#),
        ),
        case(
            "bare LF headers",
            format!("POST /mcp HTTP/1.1\nHost: 127.0.0.1:{port}\n\n"),
        ),
    ];
    let mut invalid = post(port, &auth, "{\"id\":1,\"x\":\"..\"}").into_bytes();
    let at = invalid.len() - 4;
    invalid[at] = 0xFF;
    cases.push(Case {
        name: "body not UTF-8",
        parts: vec![invalid],
        pause_ms: 0,
        shutdown_write: false,
    });
    cases.push(Case {
        name: "eof before headers end",
        parts: vec![format!("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n").into_bytes()],
        pause_ms: 0,
        shutdown_write: true,
    });
    cases.push(Case {
        name: "eof before body ends",
        parts: vec![format!("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Length: 50\r\n\r\n{{\"id\":1").into_bytes()],
        pause_ms: 0,
        shutdown_write: true,
    });
    cases.push(Case {
        name: "eof at once",
        parts: vec![],
        pause_ms: 0,
        shutdown_write: true,
    });
    let whole = post(port, &auth, rpc).into_bytes();
    cases.push(Case {
        name: "trickled, byte pieces",
        parts: whole.chunks(7).map(<[u8]>::to_vec).collect(),
        pause_ms: 3,
        shutdown_write: false,
    });
    cases.push(Case {
        name: "headers and body apart",
        parts: vec![
            whole[..whole.len() - rpc.len()].to_vec(),
            whole[whole.len() - rpc.len()..].to_vec(),
        ],
        pause_ms: 50,
        shutdown_write: false,
    });
    cases
}

/// The whole response (until the server closes), or how reading it failed.
fn exchange(port: u16, c: &Case) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    for (i, part) in c.parts.iter().enumerate() {
        if i > 0 && c.pause_ms > 0 {
            std::thread::sleep(Duration::from_millis(c.pause_ms));
        }
        if s.write_all(part).is_err() {
            break; // the server already answered and closed
        }
    }
    if c.shutdown_write {
        let _ = s.shutdown(Shutdown::Write);
    }
    let mut out = Vec::new();
    match s.read_to_end(&mut out) {
        Ok(_) => String::from_utf8_lossy(&out).into_owned(),
        Err(e) => format!(
            "{}<read error: {:?}>",
            String::from_utf8_lossy(&out),
            e.kind()
        ),
    }
}

/// A raw response without the `<read error: ..>` marker `exchange` appends when the peer reset the connection.
fn head(s: &str) -> &str {
    s.split("<read error:").next().unwrap_or(s)
}

#[test]
fn every_response_is_byte_identical_to_agent_rs() {
    let theirs = agent::Server::start(0, TOKEN.into(), Arc::new(Theirs)).unwrap();
    let ours = run_ours();
    let (tp, op) = (theirs.port, ours.port);
    let (tc, oc) = (corpus(tp), corpus(op));
    let mut differ = 0;
    let mut names = Vec::new();
    for (t, o) in tc.iter().zip(&oc) {
        let (a, b) = (exchange(tp, t), exchange(op, o));
        let first = |s: &str| s.lines().next().unwrap_or("").to_string();
        // A peer that resets the connection while the other closes it cleanly (a request the server refuses
        // before reading its body) leaves a different tail on the wire: then the status line and the headers
        // are what must match, and the case that differs is printed in full below.
        let reset = |s: &str| s.contains("<read error:");
        let same = if reset(&a) || reset(&b) {
            // Same status line, and the shorter of the two byte streams (marker stripped) is a prefix of the other:
            // a reset cuts the headers off at an arbitrary point.
            let (x, y) = (head(&a), head(&b));
            first(x) == first(y) && (x.starts_with(y) || y.starts_with(x))
        } else {
            a == b
        };
        if same {
            eprintln!("same  {:<28} {} ({} bytes)", t.name, first(&a), a.len());
        } else {
            differ += 1;
            eprintln!(
                "DIFF  {:<28}\n  agent.rs: {:?}\n  ours:     {:?}",
                t.name,
                a.chars().take(300).collect::<String>(),
                b.chars().take(300).collect::<String>()
            );
            names.push(t.name);
        }
    }
    eprintln!("{} cases, {differ} differ", tc.len());
    assert!(differ == 0, "responses differ in: {names:?}");
}

#[test]
fn silent_client_is_dropped_after_5_s_without_an_answer_like_agent_rs() {
    let theirs = agent::Server::start(0, TOKEN.into(), Arc::new(Theirs)).unwrap();
    let ours = run_ours();
    let silent = |port: u16| {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(b"POST /mcp HTTP/1.1\r\n").unwrap();
        s.set_read_timeout(Some(Duration::from_secs(9))).unwrap();
        let t = Instant::now();
        let mut out = Vec::new();
        let r = s.read_to_end(&mut out);
        (
            r.is_ok(),
            out.len(),
            (t.elapsed().as_millis() as u64 + 250) / 500 * 500,
        )
    };
    let (a, b) = std::thread::scope(|sc| {
        let a = sc.spawn(|| silent(theirs.port));
        let b = sc.spawn(|| silent(ours.port));
        (a.join().unwrap(), b.join().unwrap())
    });
    eprintln!(
        "agent.rs: closed={} bytes={} after≈{} ms; ours: closed={} bytes={} after≈{} ms",
        a.0, a.1, a.2, b.0, b.1, b.2
    );
    assert_eq!((a.0, a.1), (true, 0));
    assert_eq!((b.0, b.1), (true, 0));
    assert!((4500..=5500).contains(&a.2) && (4500..=5500).contains(&b.2));
}

#[test]
fn disabled_is_no_socket_and_dropping_frees_the_port() {
    // (Per-process fd and socket counts are checked on the demo binary by tools/measure.sh:
    // other tests in this process open sockets concurrently.)
    let ep = Endpoint::start(0, TOKEN.into()).unwrap();
    let port = ep.port();
    let t = Instant::now();
    drop(ep);
    assert!(
        t.elapsed() < Duration::from_millis(5),
        "drop is a few close() calls"
    );
    assert!(
        TcpStream::connect(("127.0.0.1", port)).is_err(),
        "nothing listens once dropped"
    );
    let again = Endpoint::start(port, TOKEN.into());
    assert!(again.is_ok(), "the port is free at once");
}

// ---------------------------------------------------------------------------------------------
// Part 1b: waiting requests, deadlines, Stage 1 forwarding, the connection cap.
// ---------------------------------------------------------------------------------------------

fn send(port: u16, body: &str) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(s, "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    s.set_nonblocking(true).unwrap();
    s
}

/// The response once the server has sent all of it and closed; None while it hasn't.
fn finished(s: &mut TcpStream, got: &mut Vec<u8>) -> Option<String> {
    let mut chunk = [0u8; 8192];
    loop {
        match s.read(&mut chunk) {
            Ok(0) => return Some(String::from_utf8_lossy(got).into_owned()),
            Ok(n) => got.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock => return None,
            Err(e) => panic!("{e}"),
        }
    }
}

fn pump(ep: &mut Endpoint, h: &mut dyn Handler, ms: u64) {
    let until = now_ms() + ms;
    while now_ms() < until {
        let mut pfd = libc::pollfd {
            fd: ep.fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe { libc::poll(&mut pfd, 1, 2) };
        ep.dispatch(h, now_ms());
    }
}

/// Blocks until the endpoint's fd is readable (or `limit_ms` passes); true: it was.
fn readable(ep: &Endpoint, limit_ms: i32) -> bool {
    let mut pfd = libc::pollfd {
        fd: ep.fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe { libc::poll(&mut pfd, 1, limit_ms) == 1 }
}

/// Stage 1's bridge with the UI stubbed: records what it was asked, answers 503 at once with no UI.
#[derive(Default)]
struct FakeUi {
    connected: bool,
    asked: Vec<(Ticket, String)>,
    cancelled: Vec<Ticket>,
}

impl Handler for FakeUi {
    fn handle(&mut self, ticket: Ticket, message: String, _: u64) -> Step {
        if self.connected {
            self.asked.push((ticket, message));
            Step::Wait(None)
        } else {
            Step::Done(Reply::Unavailable)
        }
    }
    fn cancel(&mut self, ticket: Ticket) {
        self.cancelled.push(ticket);
    }
    fn ui_left(&mut self) -> bool {
        true
    }
}

const PING: &str = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;

#[test]
fn stage1_forwards_to_the_ui_and_keeps_the_windows_503_rules() {
    let mut b = FakeUi::default();
    let mut ep = Endpoint::start(0, TOKEN.into()).unwrap();
    ep.set_patience(300);
    let port = ep.port();

    // No UI: 503 at once.
    let mut s = send(port, PING);
    let mut got = Vec::new();
    pump(&mut ep, &mut b, 30);
    let answer = finished(&mut s, &mut got).expect("answered");
    assert!(
        answer.starts_with("HTTP/1.1 503") && answer.ends_with("freeseries did not answer in time"),
        "{answer}"
    );

    // A UI: the message reaches it untouched; its reply is what the agent gets.
    b.connected = true;
    let mut s = send(port, PING);
    let mut got = Vec::new();
    pump(&mut ep, &mut b, 30);
    assert!(finished(&mut s, &mut got).is_none());
    let (ticket, message) = b.asked.pop().unwrap();
    assert_eq!(message, PING);
    ep.complete(
        ticket,
        Reply::Json(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#.into()),
        &mut b,
        now_ms(),
    );
    pump(&mut ep, &mut b, 20);
    let answer = finished(&mut s, &mut got).unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 200")
            && answer.ends_with(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#),
        "{answer}"
    );

    // A notification: the UI's null reply is 202.
    let mut s = send(
        port,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    );
    let mut got = Vec::new();
    pump(&mut ep, &mut b, 30);
    let (ticket, _) = b.asked.pop().unwrap();
    ep.complete(ticket, Reply::Accepted, &mut b, now_ms());
    pump(&mut ep, &mut b, 20);
    assert!(
        finished(&mut s, &mut got)
            .unwrap()
            .starts_with("HTTP/1.1 202")
    );

    // A UI that never answers: 503 after the patience; its late reply is ignored.
    let t = now_ms();
    let mut s = send(port, PING);
    let mut got = Vec::new();
    let mut answer = None;
    while answer.is_none() && now_ms() < t + 2000 {
        pump(&mut ep, &mut b, 5);
        answer = finished(&mut s, &mut got);
    }
    let waited = now_ms() - t;
    assert!(answer.unwrap().starts_with("HTTP/1.1 503"));
    assert!((300..450).contains(&waited), "{waited} ms");
    let (late, _) = b.asked.pop().unwrap();
    assert_eq!(
        b.cancelled,
        vec![late],
        "the handler is told to drop what it kept"
    );
    ep.complete(late, Reply::Json("{}".into()), &mut b, now_ms());
    assert_eq!(ep.connections(), 0);
}

#[test]
fn a_window_that_leaves_fails_the_waiting_requests_at_once() {
    let mut b = FakeUi {
        connected: true,
        ..FakeUi::default()
    };
    let mut ep = Endpoint::start(0, TOKEN.into()).unwrap();
    let mut a = send(ep.port(), PING);
    let mut c = send(ep.port(), PING);
    pump(&mut ep, &mut b, 50);
    assert_eq!(b.asked.len(), 2);
    assert!(b.ui_left());
    let t = now_ms();
    ep.fail_waiting(&mut b, now_ms());
    pump(&mut ep, &mut b, 10);
    for s in [&mut a, &mut c] {
        let mut got = Vec::new();
        assert!(finished(s, &mut got).unwrap().starts_with("HTTP/1.1 503"));
    }
    assert!(now_ms() - t < 500);
    assert_eq!(ep.connections(), 0);
    assert_eq!(b.cancelled.len(), 2);
}

#[test]
fn a_full_house_leaves_the_next_client_in_the_backlog_until_a_slot_frees() {
    let mut b = FakeUi {
        connected: true,
        ..FakeUi::default()
    };
    let mut ep = Endpoint::start(0, TOKEN.into()).unwrap();
    let port = ep.port();
    let mut waiting: Vec<TcpStream> = (0..mcp::MAX_CONNECTIONS)
        .map(|_| send(port, PING))
        .collect();
    pump(&mut ep, &mut b, 50);
    assert_eq!(ep.connections(), mcp::MAX_CONNECTIONS);
    let mut extra = send(port, PING);
    pump(&mut ep, &mut b, 100);
    assert_eq!(ep.connections(), mcp::MAX_CONNECTIONS, "not accepted yet");
    assert_eq!(b.asked.len(), mcp::MAX_CONNECTIONS);
    let (ticket, _) = b.asked.remove(0);
    ep.complete(ticket, Reply::Json("{}".into()), &mut b, now_ms());
    pump(&mut ep, &mut b, 50);
    assert_eq!(
        b.asked.len(),
        mcp::MAX_CONNECTIONS,
        "the ninth got in and reached the UI"
    );
    for (ticket, _) in std::mem::take(&mut b.asked) {
        ep.complete(ticket, Reply::Json("{}".into()), &mut b, now_ms());
    }
    pump(&mut ep, &mut b, 50);
    let mut got = Vec::new();
    assert!(
        finished(&mut extra, &mut got)
            .unwrap()
            .starts_with("HTTP/1.1 200")
    );
    for s in &mut waiting {
        let mut got = Vec::new();
        assert!(finished(s, &mut got).unwrap().starts_with("HTTP/1.1 200"));
    }
    assert_eq!(ep.connections(), 0);
}

/// A slow handler: waits until a wake time, as `listen` will.
struct Ticking {
    wake: u64,
    resumed: u32,
}

impl Handler for Ticking {
    fn handle(&mut self, _: Ticket, _: String, now: u64) -> Step {
        self.wake = now + 300;
        Step::Wait(Some(self.wake))
    }
    fn resume(&mut self, _: Ticket, now: u64) -> Step {
        self.resumed += 1;
        if now >= self.wake {
            Step::Done(Reply::Json("{\"done\":true}".into()))
        } else {
            Step::Wait(Some(self.wake))
        }
    }
}

fn run_until_answer(
    ep: &mut Endpoint,
    h: &mut dyn Handler,
    s: &mut TcpStream,
    limit_ms: u64,
) -> (Option<String>, u64, u32) {
    let t = now_ms();
    let mut got = Vec::new();
    let mut dispatches = 0;
    while now_ms() < t + limit_ms {
        if readable(ep, 200) {
            ep.dispatch(h, now_ms());
            dispatches += 1;
        }
        if let Some(a) = finished(s, &mut got) {
            return (Some(a), now_ms() - t, dispatches);
        }
    }
    (None, now_ms() - t, dispatches)
}

#[test]
fn deadlines_come_from_the_timerfd_alone() {
    // The loop sleeps in poll() with no timeout of its own and dispatches only when the fd is readable.
    let mut ep = Endpoint::start(0, TOKEN.into()).unwrap();
    let mut slow = Ticking {
        wake: 0,
        resumed: 0,
    };
    let mut s = send(ep.port(), PING);
    let (answer, ms, n) = run_until_answer(&mut ep, &mut slow, &mut s, 2000);
    assert!(answer.unwrap().starts_with("HTTP/1.1 200"));
    assert!((300..400).contains(&ms), "{ms} ms");
    assert!(n <= 4, "woken only by the accept/read and the timer: {n}");

    let mut b = FakeUi {
        connected: true,
        ..FakeUi::default()
    };
    ep.set_patience(300);
    let mut s = send(ep.port(), PING);
    let (answer, ms, n) = run_until_answer(&mut ep, &mut b, &mut s, 2000);
    assert!(answer.unwrap().starts_with("HTTP/1.1 503"));
    assert!((300..400).contains(&ms), "{ms} ms");
    assert!(n <= 4, "{n}");

    // A silent client is dropped after 5 s without progress.
    let mut s = TcpStream::connect(("127.0.0.1", ep.port())).unwrap();
    s.write_all(b"POST /mcp HTTP/1.1\r\n").unwrap();
    s.set_nonblocking(true).unwrap();
    let (answer, ms, _) = run_until_answer(&mut ep, &mut b, &mut s, 7000);
    assert_eq!(answer.as_deref(), Some(""));
    assert!((5000..5200).contains(&ms), "{ms} ms");
}

/// The daemon's loop may hand dispatch a time taken a little before the timer went off. The deadline
/// must still be served at the next wake-up, not never (the pre-work's timer fix).
#[test]
fn a_stale_now_does_not_lose_the_deadline() {
    let mut b = FakeUi {
        connected: true,
        ..FakeUi::default()
    };
    let mut ep = Endpoint::start(0, TOKEN.into()).unwrap();
    ep.set_patience(300);
    let mut s = send(ep.port(), PING);
    let t = now_ms();
    while now_ms() < t + 100 {
        if readable(&ep, 10) {
            ep.dispatch(&mut b, now_ms());
        }
    }
    assert!(readable(&ep, 1000), "the patience timer fires");
    ep.dispatch(&mut b, now_ms() - 20);
    let (answer, _, _) = run_until_answer(&mut ep, &mut b, &mut s, 1500);
    assert!(
        answer.unwrap_or_default().starts_with("HTTP/1.1 503"),
        "the 503 still goes out"
    );
}

/// A handler that waits on a deadline again after every resume (the `listen` pattern).
struct Ticker {
    left: u32,
    resumed: u32,
}

impl Handler for Ticker {
    fn handle(&mut self, _: Ticket, _: String, now: u64) -> Step {
        Step::Wait(Some(now + 20))
    }
    fn resume(&mut self, _: Ticket, now: u64) -> Step {
        self.resumed += 1;
        self.left -= 1;
        if self.left == 0 {
            Step::Done(Reply::Json("{\"done\":true}".into()))
        } else {
            Step::Wait(Some(now + 20))
        }
    }
}

#[test]
fn a_handler_that_waits_on_a_deadline_again_is_woken_each_time() {
    let mut ep = Endpoint::start(0, TOKEN.into()).unwrap();
    let mut h = Ticker {
        left: 10,
        resumed: 0,
    };
    let mut s = send(ep.port(), PING);
    let (answer, ms, n) = run_until_answer(&mut ep, &mut h, &mut s, 3000);
    assert!(answer.unwrap().starts_with("HTTP/1.1 200"));
    assert_eq!(
        h.resumed, 10,
        "one resume per deadline, the timer set again each time"
    );
    assert!((200..450).contains(&ms), "{ms} ms");
    assert!(
        n <= 14,
        "woken by the accept/read and the 10 deadlines only: {n}"
    );
}

/// Waits without a deadline until `ready` (an AutoEq download finishing): only `poke` resumes it.
struct Gate {
    ready: bool,
    resumed: u32,
}

impl Handler for Gate {
    fn handle(&mut self, _: Ticket, _: String, _: u64) -> Step {
        Step::Wait(None)
    }
    fn resume(&mut self, _: Ticket, _: u64) -> Step {
        self.resumed += 1;
        if self.ready {
            Step::Done(Reply::Json("{\"ready\":true}".into()))
        } else {
            Step::Wait(None)
        }
    }
}

#[test]
fn a_request_that_waits_without_a_deadline_is_answered_after_poke() {
    let mut ep = Endpoint::start(0, TOKEN.into()).unwrap();
    let mut h = Gate {
        ready: false,
        resumed: 0,
    };
    let mut s = send(ep.port(), PING);
    pump(&mut ep, &mut h, 150);
    let mut got = Vec::new();
    assert!(finished(&mut s, &mut got).is_none(), "still waiting");
    assert_eq!(h.resumed, 0, "nothing wakes it by itself");
    ep.poke(&mut h, now_ms()); // the download is not done: it keeps waiting
    assert_eq!(h.resumed, 1);
    assert!(finished(&mut s, &mut got).is_none());
    h.ready = true;
    ep.poke(&mut h, now_ms());
    let t = now_ms();
    let answer = loop {
        if let Some(a) = finished(&mut s, &mut got) {
            break a;
        }
        assert!(now_ms() < t + 2000, "no answer after poke");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(
        answer.starts_with("HTTP/1.1 200") && answer.ends_with("{\"ready\":true}"),
        "{answer}"
    );
    assert_eq!(h.resumed, 2);
}

#[test]
fn tickets_carried_to_the_next_endpoint_never_repeat() {
    let mut a = Endpoint::start(0, TOKEN.into()).unwrap();
    let mut h = FakeUi {
        connected: true,
        ..FakeUi::default()
    };
    let _s1 = send(a.port(), PING);
    let _s2 = send(a.port(), PING);
    pump(&mut a, &mut h, 100);
    let first: Vec<Ticket> = h.asked.iter().map(|(t, _)| *t).collect();
    assert_eq!(first.len(), 2);
    let mut b = Endpoint::start(0, TOKEN.into()).unwrap();
    b.set_next_ticket(a.next_ticket());
    let mut h2 = FakeUi {
        connected: true,
        ..FakeUi::default()
    };
    let _s3 = send(b.port(), PING);
    pump(&mut b, &mut h2, 100);
    let second = h2.asked[0].0;
    assert!(first.iter().all(|t| *t < second), "{first:?} then {second}");
    b.set_next_ticket(1);
    assert!(b.next_ticket() > second, "the counter never goes back");
}

// ---------------------------------------------------------------------------------------------
// Part 2: the daemon in the PipeWire sandbox.
// ---------------------------------------------------------------------------------------------

mod sandbox {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpStream;
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use freeseriesd::ipc::client::Client;
    use serde_json::{Value, json};

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    /// The agent-port pair of this test process: two adjacent free ports picked once, handed to every daemon as
    /// FREESERIES_AGENT_PORT (installed = base, dev = base + 1), so a run never touches 47630/47631 of the host.
    fn agent_base() -> u16 {
        static BASE: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
        *BASE.get_or_init(|| {
            loop {
                let a = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
                let p = a.local_addr().unwrap().port();
                if (1024..65535).contains(&p)
                    && std::net::TcpListener::bind(("127.0.0.1", p + 1)).is_ok()
                {
                    return p;
                }
            }
        })
    }
    fn rel_port() -> u16 {
        agent_base()
    }
    fn dev_port() -> u16 {
        agent_base() + 1
    }

    fn sandbox() -> PathBuf {
        let dir = std::env::var_os("SANDBOX_DIR").expect("run inside tools/pw-sandbox/run.sh");
        let run = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
        assert!(
            !run.starts_with("/run/user"),
            "refusing to run against the live session"
        );
        PathBuf::from(dir)
    }

    fn socket(dev: bool) -> PathBuf {
        let name = if dev { "freeseries-dev" } else { "freeseries" };
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap())
            .join(name)
            .join("daemon.sock")
    }

    struct Daemon {
        child: Child,
        dev: bool,
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            if self.child.try_wait().ok().flatten().is_none() {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }

    impl Daemon {
        fn pid(&self) -> u32 {
            self.child.id()
        }
        fn ctl(&self) -> Client {
            Client::connect(&socket(self.dev)).unwrap().0
        }
        /// A raw socket client that is the window (`hello` as `ui`).
        fn window(&self) -> Raw {
            let mut w = Raw::new(self.dev);
            w.send(json!({"id": 0, "cmd": "hello", "args": {"client": "ui"}}));
            assert_eq!(w.next()["ok"]["protocol"], 1);
            w
        }
        fn fds(&self) -> usize {
            std::fs::read_dir(format!("/proc/{}/fd", self.pid()))
                .unwrap()
                .count()
        }
        fn threads(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(format!("/proc/{}/task", self.pid()))
                .unwrap()
                .map(|t| {
                    std::fs::read_to_string(t.unwrap().path().join("comm"))
                        .unwrap_or_default()
                        .trim()
                        .to_string()
                })
                .collect();
            names.sort();
            names
        }
        /// Voluntary + involuntary context switches of every thread: a wakeup count.
        fn switches(&self) -> u64 {
            let mut total = 0;
            for t in std::fs::read_dir(format!("/proc/{}/task", self.pid())).unwrap() {
                let status =
                    std::fs::read_to_string(t.unwrap().path().join("status")).unwrap_or_default();
                for line in status.lines() {
                    if let Some(n) = line.strip_prefix("voluntary_ctxt_switches:") {
                        total += n.trim().parse::<u64>().unwrap_or(0);
                    }
                }
            }
            total
        }
    }

    fn spawn(dev: bool, log: &str, extra_path: Option<&std::path::Path>) -> Daemon {
        let log = std::fs::File::create(sandbox().join(log)).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_freeseriesd"));
        cmd.arg("run")
            .env("FREESERIES_AGENT_PORT", agent_base().to_string())
            .env_remove("JOURNAL_STREAM")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log);
        if dev {
            cmd.env("FREESERIES_INSTANCE", "dev");
        } else {
            cmd.env_remove("FREESERIES_INSTANCE");
        }
        if let Some(dir) = extra_path {
            cmd.env(
                "PATH",
                format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()),
            );
        }
        let d = Daemon {
            child: cmd.spawn().unwrap(),
            dev,
        };
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            if Client::connect(&socket(dev)).is_ok() {
                return d;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the daemon did not answer within 10 s");
    }

    struct Raw(BufReader<UnixStream>, UnixStream);

    impl Raw {
        fn new(dev: bool) -> Raw {
            let s = UnixStream::connect(socket(dev)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            Raw(BufReader::new(s.try_clone().unwrap()), s)
        }
        fn send(&mut self, v: Value) {
            self.1.write_all(format!("{v}\n").as_bytes()).unwrap();
        }
        fn next(&mut self) -> Value {
            let mut line = String::new();
            self.0.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
        }
        /// The next message that satisfies `want`, skipping the rest.
        fn until(&mut self, want: impl Fn(&Value) -> bool) -> Value {
            loop {
                let m = self.next();
                if want(&m) {
                    return m;
                }
            }
        }
        fn call(&mut self, cmd: &str, args: Value) -> Value {
            self.send(json!({"id": 99, "cmd": cmd, "args": args}));
            self.until(|m| m["id"] == 99)
        }
    }

    /// curl's status code and body.
    fn curl(port: u16, headers: &[&str], body: &str) -> (u16, String) {
        let mut cmd = Command::new("curl");
        cmd.args([
            "-s",
            "-m",
            "10",
            "-o",
            "-",
            "-w",
            "\n%{http_code}",
            "-X",
            "POST",
            "--data-binary",
            body,
        ]);
        for h in headers {
            cmd.args(["-H", h]);
        }
        cmd.arg(format!("http://127.0.0.1:{port}/mcp"));
        let out = cmd.output().expect("curl");
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let (body, code) = text.rsplit_once('\n').unwrap();
        (code.parse().unwrap(), body.to_string())
    }

    fn connect_refused(port: u16) -> bool {
        TcpStream::connect(("127.0.0.1", port)).is_err()
    }

    const PING: &str = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    fn auth() -> String {
        format!("Authorization: Bearer {TOKEN}")
    }

    #[test]
    #[ignore]
    fn the_daemon_answers_at_the_door_and_costs_nothing_while_off() {
        let d = spawn(false, "mcp.log", None);
        let mut ctl = d.ctl();

        // Off: no listener, and nothing for it in the process.
        assert!(connect_refused(rel_port()));
        let (fds_off, threads_off) = (d.fds(), d.threads());
        assert!(
            threads_off.iter().all(|t| t != "agent-http"),
            "{threads_off:?}"
        );
        let idle_off = {
            let a = d.switches();
            std::thread::sleep(Duration::from_secs(3));
            d.switches() - a
        };

        // set_agent: a token under 16 characters is refused; a good one opens the door.
        let e = ctl
            .call("set_agent", json!({"enabled": true, "token": "short"}))
            .unwrap_err();
        assert!(e.contains("needs a token"), "{e}");
        assert!(connect_refused(rel_port()));
        assert_eq!(
            ctl.call("set_agent", json!({"enabled": false, "token": ""}))
                .unwrap(),
            Value::Null
        );
        let url = ctl
            .call("set_agent", json!({"enabled": true, "token": TOKEN}))
            .unwrap();
        assert_eq!(url, format!("http://127.0.0.1:{}/mcp", rel_port()));

        // On: no thread was added, 3 fds were (listener, epoll, timerfd), and idle costs no wakeups.
        assert_eq!(d.threads(), threads_off, "no listener thread");
        assert_eq!(d.fds(), fds_off + 3);
        let idle_on = {
            let a = d.switches();
            std::thread::sleep(Duration::from_secs(3));
            d.switches() - a
        };
        eprintln!("idle wakeups over 3 s: off {idle_off}, on {idle_on}");
        assert!(
            idle_on <= idle_off + 1,
            "agent access on wakes the daemon: off {idle_off}, on {idle_on}"
        );

        // curl: 401 without a token, 403 for a foreign Origin. Stage 2: the daemon answers itself, with no
        // window at all.
        assert_eq!(curl(rel_port(), &[], PING).0, 401);
        assert_eq!(
            curl(rel_port(), &[&auth(), "Origin: https://evil.example"], PING).0,
            403
        );
        let reply = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        assert_eq!(
            curl(rel_port(), &[&auth()], PING),
            (200, reply.to_string()),
            "the daemon answers a ping without a window"
        );
        // A notification is 202.
        assert_eq!(
            curl(
                rel_port(),
                &[&auth()],
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            )
            .0,
            202
        );

        // A window that is there is not asked: nothing is forwarded to it.
        let mut ui = d.window();
        assert_eq!(curl(rel_port(), &[&auth()], PING), (200, reply.to_string()));
        ui.1.set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let mut line = String::new();
        loop {
            line.clear();
            match ui.0.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => assert!(
                    !line.contains("agent-request"),
                    "Stage 2 forwards nothing to the window: {line}"
                ),
                Err(_) => break, // timed out: no event
            }
        }
        // The window leaving changes nothing for the door.
        drop(ui);
        assert_eq!(curl(rel_port(), &[&auth()], PING), (200, reply.to_string()));

        // Off again: the port is closed, and the fds are back.
        assert_eq!(
            ctl.call("set_agent", json!({"enabled": false, "token": ""}))
                .unwrap(),
            Value::Null
        );
        assert!(connect_refused(rel_port()));
        assert_eq!(d.fds(), fds_off);
        assert_eq!(d.threads(), threads_off);
        // On again after off: the port is free at once.
        assert_eq!(
            ctl.call("set_agent", json!({"enabled": true, "token": TOKEN}))
                .unwrap(),
            format!("http://127.0.0.1:{}/mcp", rel_port())
        );
        assert_eq!(
            ctl.call("set_agent", json!({"enabled": true, "token": TOKEN}))
                .unwrap(),
            format!("http://127.0.0.1:{}/mcp", rel_port()),
            "re-enable reopens"
        );
        assert_eq!(d.fds(), fds_off + 3);
    }

    #[test]
    #[ignore]
    fn each_instance_has_its_own_port() {
        let release = spawn(false, "mcp-release.log", None);
        let dev = spawn(true, "mcp-dev.log", None);
        let (mut r, mut v) = (release.ctl(), dev.ctl());
        assert_eq!(
            r.call("set_agent", json!({"enabled": true, "token": TOKEN}))
                .unwrap(),
            format!("http://127.0.0.1:{}/mcp", rel_port())
        );
        assert_eq!(
            v.call("set_agent", json!({"enabled": true, "token": TOKEN}))
                .unwrap(),
            format!("http://127.0.0.1:{}/mcp", dev_port())
        );
        // Each door answers on its own port (Stage 2: the daemon itself, no window), and the token works on both.
        assert_eq!(curl(rel_port(), &[&auth()], PING).0, 200);
        assert_eq!(curl(dev_port(), &[&auth()], PING).0, 200);
        // A port that is taken is a clear error, and leaves the instance with the door closed.
        assert!(
            v.call("set_agent", json!({"enabled": false, "token": ""}))
                .unwrap()
                .is_null()
        );
        let hold = std::net::TcpListener::bind(("127.0.0.1", dev_port())).unwrap();
        let e = v
            .call("set_agent", json!({"enabled": true, "token": TOKEN}))
            .unwrap_err();
        assert!(
            e.contains(&format!("Couldn't open port {} for agents", dev_port())),
            "{e}"
        );
        drop(hold);
    }

    #[test]
    #[ignore]
    fn about_and_the_log_stream() {
        let bin = sandbox().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let marker = sandbox().join("xdg-open.arg");
        let script = bin.join("xdg-open");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s' \"$1\" > {}\nsleep 3\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let d = spawn(true, "mcp-info.log", Some(&bin));
        let mut ctl = d.ctl();

        let about = ctl.call("about", json!({})).unwrap();
        assert_eq!(about["version"], env!("CARGO_PKG_VERSION"));
        assert!(about["commit"].is_string());
        assert_eq!(about["dev"], true);

        // The logs folder is opened with xdg-open, and exists.
        let threads_before = d.threads();
        assert!(ctl.call("open_log_folder", json!({})).unwrap().is_null());
        let until = Instant::now() + Duration::from_secs(5);
        while !marker.exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        // The opener runs on (3 s here) with no thread of ours waiting for it.
        assert!(
            d.threads().iter().all(|t| t != "xdg-open"),
            "{:?}",
            d.threads()
        );
        // Same threads as before the call (the daemon runs main, data-loop.0 and the engine here, not one).
        assert_eq!(d.threads(), threads_before, "the opener took a thread");
        let state =
            PathBuf::from(std::env::var_os("XDG_STATE_HOME").unwrap()).join("freeseries-dev/logs");
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            state.to_string_lossy()
        );
        assert!(state.is_dir());

        // log_subscribe: the ring first (start-up lines, in order, before the ack), then new lines.
        let mut win = d.window();
        win.send(json!({"id": 99, "cmd": "log_subscribe", "args": {}}));
        let mut replay = Vec::new();
        let ack = loop {
            let m = win.next();
            if m["id"] == 99 {
                break m;
            }
            assert_eq!(m["event"], "log", "{m}");
            replay.push(m["data"]["message"].as_str().unwrap().to_string());
        };
        assert!(ack["ok"].is_null(), "{ack}");
        assert!(
            replay.len() >= 2,
            "the ring's lines arrive before the ack: {replay:?}"
        );
        let stderr = std::fs::read_to_string(sandbox().join("mcp-info.log")).unwrap();
        let mut from = 0;
        for message in &replay {
            let at = stderr[from..]
                .find(message.as_str())
                .unwrap_or_else(|| panic!("{message:?} out of order or unknown"));
            from += at + message.len();
        }
        let mut keep = Raw::new(d.dev);
        keep.send(json!({"id": 0, "cmd": "hello", "args": {"client": "ctl", "pid": 1}}));
        assert_eq!(keep.next()["ok"]["protocol"], 1);
        assert!(keep.call("log_subscribe", json!({}))["ok"].is_null());
        // A new line reaches both subscribers.
        let mut other = d.ctl();
        other
            .call("set_agent", json!({"enabled": true, "token": TOKEN}))
            .unwrap();
        let is_on = |m: &Value| {
            m["event"] == "log"
                && m["data"]["message"]
                    .as_str()
                    .is_some_and(|s| s.contains("agent access on"))
        };
        let line = win.until(is_on);
        assert_eq!(line["data"]["level"], "info");
        assert!(
            !line["data"]["message"].as_str().unwrap().starts_with('['),
            "the time and target prefix is dropped"
        );
        keep.until(is_on);
        // A second subscribe from the same client changes nothing (no doubled lines).
        assert!(win.call("log_subscribe", json!({}))["ok"].is_null());
        // A client that left stops getting them: the other one gets the next line exactly once.
        drop(win);
        other
            .call("set_agent", json!({"enabled": false, "token": ""}))
            .unwrap();
        other
            .call(
                "set_agent",
                json!({"enabled": true, "token": "0123456789abcdef-other"}),
            )
            .unwrap();
        let line = keep.until(is_on);
        assert!(
            line["data"]["message"]
                .as_str()
                .unwrap()
                .contains("agent access on")
        );
        let mut extra = 0;
        keep.1
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let mut buf = String::new();
        while keep.0.read_line(&mut buf).is_ok_and(|n| n > 0) {
            if buf.contains("agent access on") {
                extra += 1;
            }
            buf.clear();
        }
        assert_eq!(extra, 0, "no doubled line");
        // The last one leaving: the daemon carries on and answers.
        drop(keep);
        other
            .call("set_agent", json!({"enabled": false, "token": ""}))
            .unwrap();
        assert!(other.call("about", json!({})).is_ok());
        other
            .call("set_agent", json!({"enabled": true, "token": "short"}))
            .unwrap_err();
    }

    /// Stage 2: `set_agent` with the same port and token tears nothing down; a new token replaces the old
    /// one at once; and no request ever reaches a window.
    #[test]
    #[ignore]
    fn set_agent_keeps_the_door_for_an_unchanged_token_and_swaps_a_new_one() {
        let d = spawn(false, "mcp-tickets.log", None);
        let mut ctl = d.ctl();
        ctl.call("set_agent", json!({"enabled": true, "token": TOKEN}))
            .unwrap();
        let reply = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        assert_eq!(curl(rel_port(), &[&auth()], PING), (200, reply.to_string()));

        // Same port and token: nothing is torn down, the door answers.
        let fds = d.fds();
        assert_eq!(
            ctl.call("set_agent", json!({"enabled": true, "token": TOKEN}))
                .unwrap(),
            format!("http://127.0.0.1:{}/mcp", rel_port())
        );
        assert_eq!(d.fds(), fds, "an unchanged set_agent reopens nothing");
        assert_eq!(curl(rel_port(), &[&auth()], PING), (200, reply.to_string()));

        // A new token: the old one is refused (401), the new one is answered by the daemon.
        let token2 = "fedcba9876543210fedcba9876543210";
        ctl.call("set_agent", json!({"enabled": true, "token": token2}))
            .unwrap();
        assert_eq!(curl(rel_port(), &[&auth()], PING).0, 401);
        assert_eq!(
            curl(
                rel_port(),
                &[&format!("Authorization: Bearer {token2}")],
                PING
            ),
            (200, reply.to_string())
        );
        assert_eq!(d.fds(), fds, "swapping the token leaks no descriptor");
    }
}
