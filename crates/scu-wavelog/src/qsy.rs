//! Local QSY callback listener.
//!
//! Wavelog's browser page tunes the selected radio by fetching the radio's
//! configured `cat_url` directly from the browser:
//!
//! ```text
//! GET http://127.0.0.1:54321/7010600/cw
//! ```
//!
//! Because the Wavelog page is usually HTTPS while this listener is plain HTTP
//! on loopback, the browser first sends a CORS (and possibly Private Network
//! Access) preflight `OPTIONS`. This server answers both and closes the
//! connection after each response.
//!
//! It deliberately binds loopback only. Wavelog's callback has no
//! authentication; exposing it on the LAN would let anyone who can reach the
//! port tune the radio.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use thiserror::Error;

/// Default Wavelog QSY callback port (same as Wavelog Gate).
pub const DEFAULT_QSY_PORT: u16 = 54321;

/// Highest frequency accepted from a callback (the same ceiling the app's
/// frequency editor enforces).
const MAX_FREQUENCY_HZ: u64 = 999_999_990;
const MAX_REQUEST_BYTES: usize = 16 * 1024;

/// A parsed QSY request from Wavelog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QsyRequest {
    pub frequency_hz: u64,
    /// Raw mode token from the URL, if the callback included one.
    pub mode: Option<String>,
}

/// What the listener should do with a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QsyAction {
    /// CORS / Private Network Access preflight; no tuning action.
    Preflight,
    /// Tune the radio to the given request.
    Tune(QsyRequest),
    /// Malformed request.
    BadRequest(String),
    /// Path did not name a frequency.
    NotFound,
    /// HTTP method was not GET, POST or OPTIONS.
    MethodNotAllowed,
    /// The radio is not connected (or a session is not open).
    Unavailable,
}

/// Parsed HTTP result plus the action for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QsyOutcome {
    pub status: u16,
    pub reason: &'static str,
    pub body: String,
    pub action: QsyAction,
}

impl QsyOutcome {
    fn new(status: u16, reason: &'static str, body: impl Into<String>, action: QsyAction) -> Self {
        Self {
            status,
            reason,
            body: body.into(),
            action,
        }
    }
}

/// Evaluate one request line target (path + optional query) and method.
pub fn handle_request(method: &str, target: &str, connected: bool) -> QsyOutcome {
    let method = method.trim().to_ascii_uppercase();
    if method == "OPTIONS" {
        return QsyOutcome::new(204, "No Content", "", QsyAction::Preflight);
    }
    if method != "GET" && method != "POST" {
        return QsyOutcome::new(
            405,
            "Method Not Allowed",
            "Method not allowed",
            QsyAction::MethodNotAllowed,
        );
    }

    let path = target.split(['?', '#']).next().unwrap_or("");
    let path = path.trim_start_matches('/');
    if path.is_empty() {
        return QsyOutcome::new(404, "Not Found", "Not found", QsyAction::NotFound);
    }
    let mut parts = path.split('/');
    let first = parts.next().unwrap_or("");
    let hz = match first.parse::<u64>() {
        Ok(hz) if hz > 0 && hz <= MAX_FREQUENCY_HZ => hz,
        _ => {
            return QsyOutcome::new(
                400,
                "Bad Request",
                "Invalid frequency",
                QsyAction::BadRequest("Invalid frequency".into()),
            );
        }
    };
    let mode = parts
        .next()
        .map(str::trim)
        .filter(|mode| !mode.is_empty())
        .map(str::to_string);
    let request = QsyRequest {
        frequency_hz: hz,
        mode,
    };
    if !connected {
        return QsyOutcome::new(
            503,
            "Service Unavailable",
            "Radio not connected",
            QsyAction::Unavailable,
        );
    }
    QsyOutcome::new(200, "OK", "OK", QsyAction::Tune(request))
}

fn response_bytes(outcome: &QsyOutcome) -> Vec<u8> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", outcome.status, outcome.reason);
    head.push_str("Access-Control-Allow-Origin: *\r\n");
    head.push_str("Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n");
    head.push_str(
        "Access-Control-Allow-Headers: Content-Type, Authorization, X-Requested-With\r\n",
    );
    head.push_str("Access-Control-Allow-Private-Network: true\r\n");
    head.push_str("Access-Control-Max-Age: 86400\r\n");
    head.push_str("Cache-Control: no-store\r\n");
    head.push_str("Content-Type: text/plain; charset=utf-8\r\n");
    head.push_str(&format!("Content-Length: {}\r\n", outcome.body.len()));
    head.push_str("Connection: close\r\n\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(outcome.body.as_bytes());
    bytes
}

#[derive(Debug, Error)]
pub enum QsyListenerError {
    #[error("failed to bind QSY listener on 127.0.0.1:{port}: {source}")]
    Bind {
        port: u16,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to start QSY listener thread: {0}")]
    Thread(#[source] std::io::Error),
}

/// Running loopback HTTP listener. Stops and releases its port on drop.
pub struct QsyListener {
    port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl QsyListener {
    /// Bind `127.0.0.1:port` and start accepting callbacks.
    ///
    /// `on_request` runs on the listener thread; it should hand the request to
    /// the UI thread promptly (and must not block for long).
    pub fn start<F>(
        port: u16,
        connected: Arc<AtomicBool>,
        on_request: F,
    ) -> Result<Self, QsyListenerError>
    where
        F: Fn(QsyRequest) + Send + 'static,
    {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .map_err(|source| QsyListenerError::Bind { port, source })?;
        let bound_port = listener
            .local_addr()
            .map_err(|source| QsyListenerError::Bind { port, source })?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|source| QsyListenerError::Bind { port, source })?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("scu-wavelog-qsy".into())
            .spawn(move || {
                while !thread_stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            // Accepted sockets may inherit the listener's
                            // non-blocking flag on some platforms; clear it so
                            // the bounded read timeout can do its job.
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
                            let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
                            handle_connection(&mut stream, &connected, &on_request);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => thread::sleep(Duration::from_millis(50)),
                    }
                }
            })
            .map_err(QsyListenerError::Thread)?;
        Ok(Self {
            port: bound_port,
            stop,
            handle: Some(handle),
        })
    }

    /// Actual bound port (useful when testing with port 0).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Stop accepting callbacks and wait for the listener thread to exit.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for QsyListener {
    fn drop(&mut self) {
        self.stop();
    }
}

fn handle_connection<F>(stream: &mut TcpStream, connected: &AtomicBool, on_request: &F)
where
    F: Fn(QsyRequest),
{
    let Some(request) = read_request(stream) else {
        return;
    };
    let request_line = request.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let outcome = handle_request(method, target, connected.load(Ordering::Relaxed));
    if let QsyAction::Tune(request) = &outcome.action {
        on_request(request.clone());
    }
    let _ = stream.write_all(&response_bytes(&outcome));
    let _ = stream.flush();
}

fn read_request(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= MAX_REQUEST_BYTES {
                    break;
                }
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                break;
            }
            Err(_) => return None,
        }
    }
    if buf.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn parses_get_with_and_without_mode() {
        let out = handle_request("GET", "/7010600/cw", true);
        assert_eq!(out.status, 200);
        assert_eq!(
            out.action,
            QsyAction::Tune(QsyRequest {
                frequency_hz: 7_010_600,
                mode: Some("cw".into()),
            })
        );
        let out = handle_request("GET", "/14074000", true);
        assert_eq!(out.status, 200);
        assert_eq!(
            out.action,
            QsyAction::Tune(QsyRequest {
                frequency_hz: 14_074_000,
                mode: None,
            })
        );
    }

    #[test]
    fn accepts_post_and_query_strings() {
        let out = handle_request("POST", "/7010600/usb?x=1", true);
        assert_eq!(out.status, 200);
        assert_eq!(
            out.action,
            QsyAction::Tune(QsyRequest {
                frequency_hz: 7_010_600,
                mode: Some("usb".into()),
            })
        );
    }

    #[test]
    fn preflight_is_no_content() {
        let out = handle_request("OPTIONS", "/7010600/cw", true);
        assert_eq!(out.status, 204);
        assert_eq!(out.action, QsyAction::Preflight);
        let bytes = response_bytes(&out);
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("Access-Control-Allow-Origin: *"));
        assert!(text.contains("Access-Control-Allow-Private-Network: true"));
        assert!(text.contains("Content-Length: 0"));
    }

    #[test]
    fn rejects_bad_requests() {
        assert_eq!(handle_request("GET", "/", true).status, 404);
        assert_eq!(handle_request("GET", "/abc/cw", true).status, 400);
        assert_eq!(handle_request("GET", "/0/cw", true).status, 400);
        assert_eq!(handle_request("DELETE", "/7010600/cw", true).status, 405);
    }

    #[test]
    fn disconnected_radio_returns_503() {
        let out = handle_request("GET", "/7010600/cw", false);
        assert_eq!(out.status, 503);
        assert_eq!(out.action, QsyAction::Unavailable);
    }

    #[test]
    fn listener_round_trip() {
        let connected = Arc::new(AtomicBool::new(true));
        let (tx, rx) = mpsc::channel();
        let mut listener = QsyListener::start(0, Arc::clone(&connected), move |request| {
            let _ = tx.send(request);
        })
        .unwrap();
        let port = listener.port();
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .write_all(b"GET /14074000/ft8 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(response.contains("Access-Control-Allow-Origin: *"));
        let request = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(request.frequency_hz, 14_074_000);
        assert_eq!(request.mode.as_deref(), Some("ft8"));
        listener.stop();
        // Dropping the listener released the port.
        assert!(TcpListener::bind(("127.0.0.1", port)).is_ok());
    }
}
