//! `aoraki @shop terminal` (bash) and `aoraki @shop shell` / `db cli` (WP-CLI
//! in a PTY): the console's terminal socket with a CLI key (WP-CLI spec
//! §6.3), this terminal in raw mode on the other end.
#![cfg_attr(not(unix), allow(unused_imports, dead_code))]

use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde_json::{json, Value};

use super::exec::LOST;
use super::socket::{frame, Read, Socket, DEAD_AFTER, PING_EVERY};

/// Columns and rows of this terminal.
pub fn size() -> Option<(u16, u16)> {
    #[cfg(unix)]
    {
        // SAFETY: TIOCGWINSZ fills a winsize on a terminal fd; a zeroed one
        // is a valid value to start from.
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        for fd in [libc::STDOUT_FILENO, libc::STDIN_FILENO] {
            if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 {
                return Some((ws.ws_col, ws.ws_row));
            }
        }
        None
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Raw mode on stdin for as long as it lives (keys go to the remote PTY
/// unchanged: Ctrl-C included).
#[cfg(unix)]
struct Raw(libc::termios);

#[cfg(unix)]
impl Raw {
    fn on() -> Result<Self> {
        // SAFETY: tcgetattr/tcsetattr on stdin with a termios it filled.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut t) != 0 {
                bail!("can't read this terminal's settings");
            }
            let saved = t;
            libc::cfmakeraw(&mut t);
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &t) != 0 {
                bail!("can't put this terminal in raw mode");
            }
            Ok(Raw(saved))
        }
    }
}

#[cfg(unix)]
impl Drop for Raw {
    fn drop(&mut self) {
        // SAFETY: restores the settings read in `on`.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.0);
        }
    }
}

/// Open the terminal; the exit code of the shell (or command).
pub fn run(url: &str, token: &str, wp: Option<&[String]>) -> Result<i32> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("this needs an interactive terminal (stdin and stdout); for scripts, run the command without a PTY");
    }
    #[cfg(not(unix))]
    {
        let _ = (url, token, wp);
        bail!(
            "the terminal from the CLI is macOS/Linux for now; the console has one in the browser"
        );
    }
    #[cfg(unix)]
    {
        let mut sock = Socket::connect(url)?;
        let mut auth = json!({ "token": token });
        if let Some(argv) = wp {
            auth["wp"] = json!(argv);
        }
        if !sock.send(&frame("Authenticate", auth)) {
            bail!("the connection closed before the terminal opened");
        }
        // Ready, or the reason it isn't.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match sock.read() {
                Read::Frame(f) if f["type"] == "Ready" => break,
                Read::Frame(f) if f["type"] == "Error" => {
                    bail!("{}", f["payload"]["message"].as_str().unwrap_or("refused"))
                }
                Read::Frame(_) | Read::Idle if Instant::now() < deadline => {}
                Read::Frame(_) | Read::Idle => bail!("the terminal didn't open in 30 s"),
                Read::Closed(Some((_, reason))) if !reason.is_empty() => bail!("{reason}"),
                Read::Closed(_) => bail!("the terminal closed before it opened"),
            }
        }
        let raw = Raw::on()?;
        let code = pump(&mut sock);
        drop(raw);
        if code == LOST {
            eprintln!("\r\nconnection lost; the terminal session ended");
        }
        Ok(code)
    }
}

#[cfg(unix)]
fn pump(sock: &mut Socket) -> i32 {
    use std::io::Read as _;
    use std::sync::mpsc::TryRecvError;
    let (tx, keys) = std::sync::mpsc::sync_channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut input = std::io::stdin().lock();
        while let Ok(n) = input.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                return;
            }
        }
    });
    let resize = |sock: &mut Socket, s: (u16, u16)| {
        sock.send(&frame("Resize", json!({ "cols": s.0, "rows": s.1 })))
    };
    let mut shown = size();
    if let Some(s) = shown {
        resize(sock, s);
    }
    let mut last_send = Instant::now();
    let mut last_size_check = Instant::now();
    let mut stdout = std::io::stdout();
    loop {
        loop {
            match keys.try_recv() {
                Ok(bytes) => {
                    if !sock.send(&frame("Input", json!({ "data": B64.encode(bytes) }))) {
                        return LOST;
                    }
                    last_send = Instant::now();
                }
                Err(TryRecvError::Empty) => break,
                // stdin closed: nothing more to type; the shell decides.
                Err(TryRecvError::Disconnected) => break,
            }
        }
        if last_size_check.elapsed() >= Duration::from_millis(500) {
            last_size_check = Instant::now();
            let now = size();
            if now != shown {
                shown = now;
                if let Some(s) = now {
                    resize(sock, s);
                }
            }
        }
        if !sock.flush() || sock.silent_for() >= DEAD_AFTER {
            return LOST;
        }
        if last_send.elapsed() >= PING_EVERY {
            last_send = Instant::now();
            if !sock.send(&frame("Ping", Value::Null)) {
                return LOST;
            }
        }
        match sock.read() {
            Read::Idle => {}
            // The console closed it without an Exit (the agent went).
            Read::Closed(Some((_, reason))) => {
                let why = if reason.is_empty() {
                    "closed"
                } else {
                    reason.as_str()
                };
                eprint!("\r\nthe terminal closed ({})\r\n", why.replace('_', " "));
                return 1;
            }
            Read::Closed(None) => return LOST,
            Read::Frame(f) => match f["type"].as_str().unwrap_or("") {
                "Output" => {
                    let bytes = f["payload"]["data"]
                        .as_str()
                        .and_then(|d| B64.decode(d).ok())
                        .unwrap_or_default();
                    let _ = stdout.write_all(&bytes).and_then(|_| stdout.flush());
                }
                "Exit" => {
                    sock.close();
                    let reason = f["payload"]["reason"].as_str().unwrap_or("");
                    // The shell's own code when it exited; any other end
                    // (timeout, revoked, killed) is a failure, said why.
                    if let Some(c) = f["payload"]["code"].as_i64() {
                        return c as i32;
                    }
                    if reason != "client_closed" && reason != "exited" {
                        eprint!("\r\nthe terminal closed ({})\r\n", reason.replace('_', " "));
                    }
                    return 1;
                }
                "Error" => {
                    let msg = f["payload"]["message"].as_str().unwrap_or("error");
                    eprint!("\r\nerror: {msg}\r\n");
                }
                _ => {}
            },
        }
    }
}
