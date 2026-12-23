//! Lightweight synchronous HTTP/1.1 Streamable HTTP transport for MCP.
//!
//! Zero external HTTP dependencies: uses `std::net::TcpListener` on a
//! background thread and supports `POST /mcp`, optional `Authorization: Bearer`
//! verification, `Content-Length` and chunked transfer decoding, CORS headers,
//! and clean shutdown.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::protocol::{DispatchOutcome, McpBackend, dispatch_raw};

/// Maximum accepted HTTP request body size (8 MiB).
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// A running Streamable HTTP MCP server.
pub struct HttpServer {
    addr: SocketAddr,
    token: Option<String>,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for HttpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpServer")
            .field("addr", &self.addr)
            .field("has_token", &self.token.is_some())
            .finish()
    }
}

impl HttpServer {
    /// Starts the HTTP MCP server bound to `bind_addr` (e.g. `127.0.0.1:0`
    /// for an ephemeral localhost port).
    pub fn start(
        bind_addr: &str,
        token: Option<String>,
        backend: Arc<dyn McpBackend>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(bind_addr)?;
        let addr = listener.local_addr()?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let session_id = generate_token();
        let stop = Arc::clone(&shutdown);
        let auth = token.clone();

        let handle = thread::Builder::new()
            .name("fasttick-mcp-http".to_owned())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        continue;
                    };
                    let backend = Arc::clone(&backend);
                    let auth = auth.clone();
                    let sid = session_id.clone();
                    // Handle each HTTP connection in its own short-lived thread
                    // so concurrent MCP tool calls or keep-alive clients never stall.
                    let _ = thread::Builder::new()
                        .name("fasttick-mcp-conn".to_owned())
                        .spawn(move || {
                            let _ = handle_connection(stream, &*backend, auth.as_deref(), &sid);
                        });
                }
            })?;

        Ok(HttpServer {
            addr,
            token,
            shutdown,
            handle: Some(handle),
        })
    }

    /// The bound socket address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The full MCP endpoint URL (`http://<addr>/mcp`).
    pub fn url(&self) -> String {
        format!("http://{}/mcp", self.addr)
    }

    /// The configured Bearer token, if any.
    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    /// Stops the server and joins its accept thread.
    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Wake up the blocking `accept()` call.
        let wake_addr = if self.addr.ip().is_unspecified() {
            SocketAddr::from(([127, 0, 0, 1], self.addr.port()))
        } else {
            self.addr
        };
        let _ = TcpStream::connect_timeout(&wake_addr, Duration::from_millis(200));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Generates a random hex token for session / Bearer auth without extra crates.
pub fn generate_token() -> String {
    let mut bytes = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom")
        && f.read_exact(&mut bytes).is_ok()
    {
        return hex_encode(&bytes);
    }
    // Fallback for non-Unix systems: mix timestamp, pid, and address entropy.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = u128::from(std::process::id());
    let stack = (&bytes as *const [u8; 16] as usize) as u128;
    let mixed = nanos ^ (pid << 64) ^ (stack.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    hex_encode(&mixed.to_le_bytes())
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn handle_connection(
    stream: TcpStream,
    backend: &dyn McpBackend,
    auth_token: Option<&str>,
    session_id: &str,
) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    loop {
        let mut request_line = String::new();
        let n = reader.read_line(&mut request_line)?;
        if n == 0 {
            return Ok(());
        }
        let line = request_line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let target = parts.next().unwrap_or("");
        let path = target.split('?').next().unwrap_or(target);

        let mut content_length: Option<usize> = None;
        let mut chunked = false;
        let mut auth_header: Option<String> = None;
        let mut close_conn = false;

        loop {
            let mut hdr = String::new();
            let hn = reader.read_line(&mut hdr)?;
            if hn == 0 {
                return Ok(());
            }
            let trimmed = hdr.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((name, value)) = trimmed.split_once(':') {
                let name = name.trim();
                let value = value.trim();
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.parse().ok();
                } else if name.eq_ignore_ascii_case("transfer-encoding")
                    && value.to_ascii_lowercase().contains("chunked")
                {
                    chunked = true;
                } else if name.eq_ignore_ascii_case("authorization") {
                    auth_header = Some(value.to_owned());
                } else if name.eq_ignore_ascii_case("connection")
                    && value.eq_ignore_ascii_case("close")
                {
                    close_conn = true;
                }
            }
        }

        // Read body if present.
        let body = if chunked {
            match read_chunked_body(&mut reader) {
                Ok(b) => b,
                Err(_) => {
                    write_response(&mut writer, 400, "Bad Request", session_id, None, true)?;
                    return Ok(());
                }
            }
        } else if let Some(len) = content_length {
            if len > MAX_BODY_BYTES {
                write_response(
                    &mut writer,
                    413,
                    "Payload Too Large",
                    session_id,
                    None,
                    true,
                )?;
                return Ok(());
            }
            let mut buf = vec![0u8; len];
            reader.read_exact(&mut buf)?;
            buf
        } else {
            Vec::new()
        };

        // CORS preflight.
        if method == "OPTIONS" {
            write_response(&mut writer, 204, "No Content", session_id, None, close_conn)?;
            if close_conn {
                return Ok(());
            }
            continue;
        }

        // Bearer authentication check.
        if let Some(expected) = auth_token {
            let ok = auth_header
                .as_deref()
                .and_then(|h| h.strip_prefix("Bearer "))
                .is_some_and(|got| constant_time_eq(got.as_bytes(), expected.as_bytes()));
            if !ok {
                write_response(
                    &mut writer,
                    401,
                    "Unauthorized",
                    session_id,
                    Some(b"{\"error\":\"unauthorized\"}"),
                    close_conn,
                )?;
                if close_conn {
                    return Ok(());
                }
                continue;
            }
        }

        if path == "/health" && method == "GET" {
            write_response(
                &mut writer,
                200,
                "OK",
                session_id,
                Some(b"{\"status\":\"ok\"}"),
                close_conn,
            )?;
        } else if path != "/mcp" && path != "/" {
            write_response(&mut writer, 404, "Not Found", session_id, None, close_conn)?;
        } else {
            match method {
                "POST" => {
                    let text = String::from_utf8_lossy(&body);
                    match dispatch_raw(backend, &text) {
                        DispatchOutcome::Notification => {
                            write_response(
                                &mut writer,
                                202,
                                "Accepted",
                                session_id,
                                None,
                                close_conn,
                            )?;
                        }
                        DispatchOutcome::Response(val) => {
                            let bytes = serde_json::to_vec(&val).unwrap_or_default();
                            write_response(
                                &mut writer,
                                200,
                                "OK",
                                session_id,
                                Some(&bytes),
                                close_conn,
                            )?;
                        }
                    }
                }
                "DELETE" => {
                    write_response(&mut writer, 204, "No Content", session_id, None, close_conn)?;
                }
                "GET" => {
                    write_response(
                        &mut writer,
                        405,
                        "Method Not Allowed",
                        session_id,
                        None,
                        close_conn,
                    )?;
                }
                _ => {
                    write_response(
                        &mut writer,
                        405,
                        "Method Not Allowed",
                        session_id,
                        None,
                        close_conn,
                    )?;
                }
            }
        }

        if close_conn {
            return Ok(());
        }
    }
}

fn read_chunked_body<R: BufRead>(reader: &mut R) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        reader.read_line(&mut size_line)?;
        let hex = size_line.trim().split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))?;
        if size == 0 {
            // Drain trailing CRLF / trailer headers until empty line.
            loop {
                let mut tail = String::new();
                if reader.read_line(&mut tail)? == 0 || tail.trim().is_empty() {
                    break;
                }
            }
            return Ok(out);
        }
        if out.len().saturating_add(size) > MAX_BODY_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "body too large"));
        }
        let start = out.len();
        out.resize(start + size, 0);
        reader.read_exact(&mut out[start..])?;
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf)?;
    }
}

fn write_response(
    writer: &mut TcpStream,
    status: u16,
    reason: &str,
    session_id: &str,
    body: Option<&[u8]>,
    close: bool,
) -> io::Result<()> {
    let len = body.map_or(0, <[u8]>::len);
    let conn = if close { "close" } else { "keep-alive" };
    write!(
        writer,
        "HTTP/1.1 {status} {reason}\r\n\
         Mcp-Session-Id: {session_id}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Headers: Content-Type, Authorization, Mcp-Session-Id\r\n\
         Access-Control-Allow-Methods: POST, GET, DELETE, OPTIONS\r\n\
         Connection: {conn}\r\n\
         Content-Length: {len}\r\n"
    )?;
    if body.is_some() {
        write!(writer, "Content-Type: application/json\r\n")?;
    }
    write!(writer, "\r\n")?;
    if let Some(bytes) = body {
        writer.write_all(bytes)?;
    }
    writer.flush()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}
