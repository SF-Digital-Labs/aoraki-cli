//! A blocking websocket to the console with short read polls, so one loop
//! can watch the socket, stdin, Ctrl-C and the ping clock. Frames are JSON
//! `{type, payload}` text (tree docs/conventions/websockets.md).

use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde_json::Value;
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

/// How long one read waits before the loop looks at its other inputs.
const POLL: Duration = Duration::from_millis(100);
/// Ping at least this often (both hops close idle sockets otherwise;
/// Cloudflare at ~100 s). Same as the server's `PING_SECS`.
pub const PING_EVERY: Duration = Duration::from_secs(30);
/// Nothing heard (no frame, no pong) this long after pinging: the other
/// end is gone, even if the kernel still takes our writes.
pub const DEAD_AFTER: Duration = Duration::from_secs(75);

pub struct Socket {
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
    /// A frame sits in the write buffer (the console isn't taking bytes
    /// as fast as we send): send no more stdin until it's out, and keep
    /// reading meanwhile, so neither side waits on the other.
    pending: bool,
    last_heard: Instant,
}

pub enum Read {
    Frame(Value),
    /// Nothing yet.
    Idle,
    /// The socket ended; the close code and reason, when one was sent.
    Closed(Option<(u16, String)>),
}

fn tcp(stream: &MaybeTlsStream<TcpStream>) -> Option<&TcpStream> {
    match stream {
        MaybeTlsStream::Plain(s) => Some(s),
        MaybeTlsStream::Rustls(s) => Some(s.get_ref()),
        _ => None,
    }
}

impl Socket {
    pub fn connect(url: &str) -> Result<Self> {
        let mut req = url.into_client_request().context("bad console URL")?;
        req.headers_mut()
            .insert("User-Agent", crate::util::USER_AGENT.parse()?);
        let uri = req.uri().clone();
        let host = uri.host().context("console URL has no host")?;
        let port = uri
            .port_u16()
            .unwrap_or(if uri.scheme_str() == Some("wss") {
                443
            } else {
                80
            });
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let mut last = None;
        let mut stream = None;
        for addr in (host, port)
            .to_socket_addrs()
            .with_context(|| format!("could not resolve {host}"))?
        {
            match TcpStream::connect_timeout(&addr, Duration::from_secs(10)) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(e) => last = Some(e),
            }
        }
        let Some(stream) = stream else {
            bail!(
                "could not reach {host}: {}",
                last.map(|e| e.to_string()).unwrap_or_default()
            );
        };
        stream.set_nodelay(true).ok();
        stream.set_read_timeout(Some(Duration::from_secs(20)))?;
        // A console that stops reading for a minute is gone.
        stream.set_write_timeout(Some(Duration::from_secs(60)))?;
        let ws = match tungstenite::client_tls_with_config(req, stream, None, None) {
            Ok((ws, _)) => ws,
            Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r))) => {
                let body = r
                    .body()
                    .as_deref()
                    .and_then(|b| serde_json::from_slice::<Value>(b).ok());
                match body.as_ref().and_then(|b| b["error"]["message"].as_str()) {
                    Some(m) => bail!("{m}"),
                    None => bail!("the console refused the connection (HTTP {})", r.status()),
                }
            }
            Err(e) => bail!("could not open the connection: {e}"),
        };
        if let Some(s) = tcp(ws.get_ref()) {
            s.set_read_timeout(Some(POLL))?;
            s.set_write_timeout(Some(POLL))?;
        }
        Ok(Self {
            ws,
            pending: false,
            last_heard: Instant::now(),
        })
    }

    /// Queue a frame and push what the socket takes now. False when the
    /// connection is gone.
    pub fn send(&mut self, frame: &Value) -> bool {
        match self.ws.send(Message::Text(frame.to_string())) {
            Ok(()) => true,
            // Buffered; the rest goes out on later flushes.
            Err(tungstenite::Error::Io(e)) if stalled(&e) => {
                self.pending = true;
                true
            }
            Err(_) => false,
        }
    }

    /// Push buffered bytes. False when the connection is gone.
    pub fn flush(&mut self) -> bool {
        if !self.pending {
            return true;
        }
        match self.ws.flush() {
            Ok(()) => {
                self.pending = false;
                true
            }
            Err(tungstenite::Error::Io(e)) if stalled(&e) => true,
            Err(_) => false,
        }
    }

    pub fn pending(&self) -> bool {
        self.pending
    }

    /// Since anything last came from the console.
    pub fn silent_for(&self) -> Duration {
        self.last_heard.elapsed()
    }

    pub fn read(&mut self) -> Read {
        let r = self.ws.read();
        if r.is_ok() {
            self.last_heard = Instant::now();
        }
        match r {
            Ok(Message::Text(t)) => match serde_json::from_str(&t) {
                Ok(v) => Read::Frame(v),
                Err(_) => Read::Idle,
            },
            Ok(Message::Close(f)) => {
                Read::Closed(f.map(|f| (u16::from(f.code), f.reason.to_string())))
            }
            Ok(_) => Read::Idle,
            Err(tungstenite::Error::Io(e)) if stalled(&e) => Read::Idle,
            Err(_) => Read::Closed(None),
        }
    }

    pub fn close(&mut self) {
        let _ = self.ws.close(None);
        let _ = self.ws.flush();
    }
}

/// A timed-out read or write: nothing moved yet (macOS/Linux say
/// WouldBlock, Windows TimedOut).
fn stalled(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

pub fn frame(kind: &str, payload: Value) -> Value {
    if payload.is_null() {
        serde_json::json!({ "type": kind })
    } else {
        serde_json::json!({ "type": kind, "payload": payload })
    }
}
