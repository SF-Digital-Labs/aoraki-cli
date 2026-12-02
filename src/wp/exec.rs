//! One WP-CLI command over the console's exec socket (WP-CLI spec §4.3,
//! §6.2): stdout and stderr stay separate and byte-exact, stdin streams in
//! after the command starts, the exit code comes back, Ctrl-C cancels, and
//! a dropped connection exits 255 so a script never takes cut-off output
//! for good output.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Instant;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde_json::{json, Value};

use super::socket::{frame, Read, Socket, DEAD_AFTER, PING_EVERY};

/// Exit code when the connection drops before the command's end.
pub const LOST: i32 = 255;
/// Exit code after Ctrl-C.
pub const CANCELLED: i32 = 130;
/// Exit code when the run hit the 2 h cap.
pub const TIMED_OUT: i32 = 124;

pub const LOST_MESSAGE: &str = "connection lost; the command is still running on the site \
     (see Terminal activity); output is incomplete";

/// Where a run's output goes.
pub trait Out {
    /// False when stdout is gone (`| head` closed it): the run is cancelled,
    /// as `wp` itself would die of SIGPIPE.
    fn stdout(&mut self, bytes: &[u8]) -> bool;
    fn stderr(&mut self, bytes: &[u8]);
    /// aoraki's own notes (backup taken, cancelling, errors).
    fn note(&mut self, line: &str);
}

/// Straight to this process's stdout/stderr.
pub struct Live {
    pub quiet: bool,
}

impl Out for Live {
    fn stdout(&mut self, bytes: &[u8]) -> bool {
        let mut o = std::io::stdout().lock();
        o.write_all(bytes).and_then(|_| o.flush()).is_ok()
    }
    fn stderr(&mut self, bytes: &[u8]) {
        let mut e = std::io::stderr().lock();
        let _ = e.write_all(bytes).and_then(|_| e.flush());
    }
    fn note(&mut self, line: &str) {
        if !self.quiet || line.starts_with("error") || line.starts_with("connection lost") {
            eprintln!("{line}");
        }
    }
}

/// Kept for later (`@all` prints each site's output whole).
#[derive(Default)]
pub struct Captured {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Out for Captured {
    fn stdout(&mut self, bytes: &[u8]) -> bool {
        self.stdout.extend_from_slice(bytes);
        true
    }
    fn stderr(&mut self, bytes: &[u8]) {
        self.stderr.extend_from_slice(bytes);
    }
    fn note(&mut self, line: &str) {
        self.stderr.extend_from_slice(line.as_bytes());
        self.stderr.push(b'\n');
    }
}

/// stdin chunks; `None` is end of input.
pub type Stdin = Receiver<Option<Vec<u8>>>;

pub struct Request {
    /// `wss://…/orgs/:org/deployments/:id/exec`.
    pub url: String,
    pub token: String,
    /// The words after `wp`.
    pub argv: Vec<String>,
    pub no_backup: bool,
    pub columns: Option<u16>,
    /// `@shop`, for the undo hint after a backup.
    pub target: String,
}

fn data(f: &Value) -> Vec<u8> {
    f["payload"]["data"]
        .as_str()
        .and_then(|d| B64.decode(d).ok())
        .unwrap_or_default()
}

/// Run to the end; the process exit code.
pub fn run(req: &Request, stdin: Option<Stdin>, out: &mut dyn Out, cancel: &AtomicBool) -> i32 {
    let mut sock = match Socket::connect(&req.url) {
        Ok(s) => s,
        Err(e) => {
            out.note(&format!("error: {e:#}"));
            return 1;
        }
    };
    let start = json!({
        "argv": req.argv,
        "stdin": stdin.is_some(),
        "columns": req.columns,
        "no_backup": req.no_backup,
    });
    if !sock.send(&frame("Authenticate", json!({ "token": req.token })))
        || !sock.send(&frame("Start", start))
    {
        out.note("error: the connection closed before the command was sent; nothing ran");
        return 1;
    }
    drive(&mut sock, req, stdin, out, cancel)
}

fn drive(
    sock: &mut Socket,
    req: &Request,
    mut stdin: Option<Stdin>,
    out: &mut dyn Out,
    cancel: &AtomicBool,
) -> i32 {
    let mut started = false;
    let mut errored = false;
    let mut cancel_sent = false;
    let mut last_send = Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) && !cancel_sent {
            cancel_sent = true;
            out.note("cancelling…");
            if !sock.send(&frame("Cancel", Value::Null)) {
                out.note(LOST_MESSAGE);
                return LOST;
            }
            last_send = Instant::now();
        }
        if !sock.flush() || sock.silent_for() >= DEAD_AFTER {
            out.note(LOST_MESSAGE);
            return LOST;
        }
        // stdin only after Started (before it, aoraki may still be taking
        // a backup, and stdin then is refused), and only while the socket
        // keeps up: output is read in between, so neither side stalls.
        if started && !cancel_sent && !sock.pending() {
            if let Some(rx) = &stdin {
                let mut end = false;
                for _ in 0..16 {
                    if sock.pending() {
                        break;
                    }
                    let f = match rx.try_recv() {
                        Ok(Some(bytes)) => frame("Stdin", json!({ "data": B64.encode(bytes) })),
                        Ok(None) | Err(TryRecvError::Disconnected) => {
                            end = true;
                            frame("StdinEnd", Value::Null)
                        }
                        Err(TryRecvError::Empty) => break,
                    };
                    if !sock.send(&f) {
                        out.note(LOST_MESSAGE);
                        return LOST;
                    }
                    last_send = Instant::now();
                    if end {
                        break;
                    }
                }
                if end {
                    stdin = None;
                }
            }
        }
        if last_send.elapsed() >= PING_EVERY {
            last_send = Instant::now();
            if !sock.send(&frame("Ping", Value::Null)) {
                out.note(LOST_MESSAGE);
                return LOST;
            }
        }
        let f = match sock.read() {
            Read::Idle => continue,
            Read::Frame(f) => f,
            Read::Closed(close) => {
                if cancel_sent {
                    return CANCELLED;
                }
                // Refused before anything ran: the reason was printed (an
                // Error frame) or is in the close.
                if !started {
                    if errored {
                        return 1;
                    }
                    if let Some((code, reason)) = close.filter(|(c, _)| *c >= 4000) {
                        out.note(&format!("error: {reason} ({code})"));
                        return 1;
                    }
                }
                out.note(LOST_MESSAGE);
                return LOST;
            }
        };
        match f["type"].as_str().unwrap_or("") {
            "Backup" => {
                // A failed one is followed by an Error saying so.
                let id = f["payload"]["id"].as_str().unwrap_or("");
                if f["payload"]["status"] == "completed" {
                    out.note(&format!(
                        "backup {id} of {} taken (to undo, restore it from the site's Backups in the console)",
                        req.target
                    ));
                }
            }
            "Started" => started = true,
            "Stdout" => {
                if !out.stdout(&data(&f)) && !cancel_sent {
                    cancel.store(true, Ordering::SeqCst);
                }
            }
            "Stderr" => out.stderr(&data(&f)),
            "Error" => {
                errored = true;
                let msg = f["payload"]["message"].as_str().unwrap_or("failed");
                out.note(&format!("error: {msg}"));
            }
            "Exit" => {
                sock.close();
                let reason = f["payload"]["reason"].as_str().unwrap_or("");
                return match (f["payload"]["code"].as_i64(), reason) {
                    (_, "access_revoked") => {
                        out.note("error: your access to this site ended; the command was stopped");
                        1
                    }
                    (Some(c), _) => c as i32,
                    (None, "client_closed") => CANCELLED,
                    (None, "max_duration") => {
                        out.note("error: the command hit the 2-hour limit and was stopped");
                        TIMED_OUT
                    }
                    (None, _) => {
                        if !errored {
                            out.note("error: the command ended without an exit code");
                        }
                        1
                    }
                };
            }
            _ => {}
        }
    }
}

/// stdin for one run: a pipe or file streams in; a terminal is forwarded
/// line by line so WP-CLI's own prompts work (§4.3) — unless this is a
/// background job, where reading the terminal would stop the process.
pub fn stdin_for_run(no_stdin: bool) -> Option<Stdin> {
    use std::io::IsTerminal;
    if no_stdin || (std::io::stdin().is_terminal() && !foreground()) {
        return None;
    }
    Some(spawn_stdin())
}

#[cfg(unix)]
fn foreground() -> bool {
    // SAFETY: plain queries on stdin's terminal and this process.
    unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) == libc::getpgrp() }
}

#[cfg(not(unix))]
fn foreground() -> bool {
    true
}

/// Read this process's stdin on a thread, in chunks the protocol takes
/// (a terminal's line at a time). Bounded, so a large pipe waits for the
/// socket instead of filling memory.
pub fn spawn_stdin() -> Stdin {
    use std::io::Read as _;
    let (tx, rx) = std::sync::mpsc::sync_channel(8);
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        let mut input = std::io::stdin().lock();
        loop {
            match input.read(&mut buf) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(None);
                    return;
                }
                Ok(n) => {
                    if tx.send(Some(buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use tungstenite::Message;

    /// A console stand-in: accepts one socket, records what the client
    /// sends, and replies with `script` (one reply list per received frame
    /// type; "drop" ends the connection without a close).
    fn fake(
        script: impl Fn(&str, &Value) -> Vec<Value> + Send + 'static,
    ) -> (String, Arc<Mutex<Vec<Value>>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/x/exec", l.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut ws = tungstenite::accept(s).unwrap();
            loop {
                let Ok(Message::Text(t)) = ws.read() else {
                    return;
                };
                let v: Value = serde_json::from_str(&t).unwrap();
                seen2.lock().unwrap().push(v.clone());
                for r in script(v["type"].as_str().unwrap(), &v) {
                    if r == json!("drop") {
                        return; // the socket drops, no close frame
                    }
                    if ws.send(Message::Text(r.to_string())).is_err() {
                        return;
                    }
                }
            }
        });
        (url, seen)
    }

    fn req(url: String, argv: &str) -> Request {
        Request {
            url,
            token: "cli_x".into(),
            argv: argv.split_whitespace().map(String::from).collect(),
            no_backup: false,
            columns: Some(120),
            target: "@shop".into(),
        }
    }

    fn out(kind: &str, bytes: &[u8]) -> Value {
        json!({ "type": kind, "payload": { "data": B64.encode(bytes) } })
    }

    fn exit(code: Option<i32>, reason: &str) -> Value {
        json!({ "type": "Exit", "payload": { "code": code, "reason": reason } })
    }

    #[test]
    fn bytes_and_exit_code_come_back_exactly() {
        let (url, seen) = fake(|t, _| match t {
            "Start" => vec![
                json!({ "type": "Started", "payload": { "exec_id": "tms_1" } }),
                out("Stdout", b"a\r\n\0\xff"),
                out("Stderr", b"warn\n"),
                exit(Some(3), "exited"),
            ],
            _ => vec![],
        });
        let mut o = Captured::default();
        let code = run(
            &req(url, "db export -"),
            None,
            &mut o,
            &AtomicBool::new(false),
        );
        assert_eq!(code, 3);
        assert_eq!(o.stdout, b"a\r\n\0\xff");
        assert_eq!(o.stderr, b"warn\n");
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0]["payload"]["token"], "cli_x");
        assert_eq!(seen[1]["payload"]["argv"], json!(["db", "export", "-"]));
        assert_eq!(seen[1]["payload"]["stdin"], false);
        assert_eq!(seen[1]["payload"]["columns"], 120);
    }

    #[test]
    fn a_lost_connection_exits_255() {
        let (url, _) = fake(|t, _| match t {
            "Start" => vec![
                json!({ "type": "Started", "payload": { "exec_id": "tms_1" } }),
                out("Stdout", b"partial"),
                json!("drop"),
            ],
            _ => vec![],
        });
        let mut o = Captured::default();
        let code = run(
            &req(url, "db export -"),
            None,
            &mut o,
            &AtomicBool::new(false),
        );
        assert_eq!(code, LOST);
        assert!(String::from_utf8_lossy(&o.stderr).contains("connection lost"));
    }

    #[test]
    fn a_refusal_before_start_exits_1_with_the_reason() {
        let (url, _) = fake(|t, _| match t {
            "Start" => vec![
                json!({ "type": "Error", "payload": { "code": "refused", "message": "aoraki manages this site's WordPress" } }),
                json!("drop"),
            ],
            _ => vec![],
        });
        let mut o = Captured::default();
        let code = run(
            &req(url, "core download"),
            None,
            &mut o,
            &AtomicBool::new(false),
        );
        assert_eq!(code, 1);
        assert!(String::from_utf8_lossy(&o.stderr).contains("manages this site"));
    }

    /// stdin waits for Started (a backup may run first), then streams and
    /// ends; the backup's undo hint names the target.
    #[test]
    fn stdin_streams_after_started_and_backups_are_announced() {
        let got = Arc::new(Mutex::new(Vec::<u8>::new()));
        let got2 = got.clone();
        let (url, seen) = fake(move |t, v| match t {
            "Start" => vec![
                json!({ "type": "Backup", "payload": { "id": "bkp_1", "status": "running" } }),
                json!({ "type": "Backup", "payload": { "id": "bkp_1", "status": "completed" } }),
                json!({ "type": "Started", "payload": { "exec_id": "tms_1" } }),
            ],
            "Stdin" => {
                got2.lock()
                    .unwrap()
                    .extend(B64.decode(v["payload"]["data"].as_str().unwrap()).unwrap());
                vec![]
            }
            "StdinEnd" => vec![exit(Some(0), "exited")],
            _ => vec![],
        });
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        tx.send(Some(b"SELECT 1;\n".to_vec())).unwrap();
        tx.send(Some(b"SELECT 2;\n".to_vec())).unwrap();
        tx.send(None).unwrap();
        let mut o = Captured::default();
        let code = run(
            &req(url, "db import -"),
            Some(rx),
            &mut o,
            &AtomicBool::new(false),
        );
        assert_eq!(code, 0);
        assert_eq!(&*got.lock().unwrap(), b"SELECT 1;\nSELECT 2;\n");
        let types: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|v| v["type"].as_str().unwrap().to_string())
            .collect();
        let started_at = types.iter().position(|t| t == "Stdin").unwrap();
        assert_eq!(&types[..started_at], ["Authenticate", "Start"]);
        assert!(String::from_utf8_lossy(&o.stderr).contains("backup bkp_1 of @shop taken"));
    }

    #[test]
    fn ctrl_c_sends_cancel() {
        let (url, seen) = fake(|t, _| match t {
            "Start" => vec![json!({ "type": "Started", "payload": { "exec_id": "tms_1" } })],
            "Cancel" => vec![exit(None, "client_closed")],
            _ => vec![],
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            c2.store(true, Ordering::SeqCst);
        });
        let mut o = Captured::default();
        let code = run(&req(url, "cron event run --all"), None, &mut o, &cancel);
        assert_eq!(code, CANCELLED);
        assert!(seen.lock().unwrap().iter().any(|v| v["type"] == "Cancel"));
    }

    /// Ctrl-C while the backup first runs: nothing ran, and the exit is
    /// Ctrl-C's, not a failure's.
    #[test]
    fn ctrl_c_during_the_backup_exits_130() {
        let (url, _) = fake(|t, _| match t {
            "Start" => {
                vec![json!({ "type": "Backup", "payload": { "id": "bkp_1", "status": "running" } })]
            }
            "Cancel" => vec![
                json!({ "type": "Error", "payload": { "code": "refused", "message": "cancelled; nothing ran" } }),
                json!("drop"),
            ],
            _ => vec![],
        });
        let cancel = AtomicBool::new(true);
        let mut o = Captured::default();
        let code = run(&req(url, "db reset --yes"), None, &mut o, &cancel);
        assert_eq!(code, CANCELLED);
        assert!(String::from_utf8_lossy(&o.stderr).contains("nothing ran"));
    }

    #[test]
    fn an_auth_close_is_an_error_not_a_lost_connection() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/x/exec", l.local_addr().unwrap());
        std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut ws = tungstenite::accept(s).unwrap();
            let _ = ws.read();
            let _ = ws.close(Some(tungstenite::protocol::CloseFrame {
                code: 4403u16.into(),
                reason: "no access".into(),
            }));
            let _ = ws.flush();
            let _ = ws.read();
        });
        let mut o = Captured::default();
        let code = run(
            &req(url, "plugin list"),
            None,
            &mut o,
            &AtomicBool::new(false),
        );
        assert_eq!(code, 1);
        assert!(String::from_utf8_lossy(&o.stderr).contains("no access"));
    }
}
