//! Unix-socket implementation of the host-call transport.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rand::Rng as _;

use super::{Call, Handler, Reply};
use crate::runtime::{VAR_CAP_SOCKET, VAR_CAP_TOKEN};

const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
const ACCEPT_TICK: Duration = Duration::from_millis(50);

/// One session's authenticated host-call listener.
pub struct Endpoint {
    socket: String,
    token: String,
    inner: Arc<Inner>,
    host_socket: PathBuf,
}

struct Inner {
    stop: AtomicBool,
    handlers: Mutex<BTreeMap<String, Handler>>,
}

impl Endpoint {
    /// Binds `host_socket` and tells shells to reach it at `socket`.
    /// The paths differ when a backend forwards a remote socket.
    pub fn bind(
        host_socket: impl Into<PathBuf>,
        socket: impl Into<String>,
    ) -> std::io::Result<Self> {
        let host_socket = host_socket.into();
        let socket = socket.into();
        let _ = std::fs::remove_file(&host_socket);
        let listener = UnixListener::bind(&host_socket)?;
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&host_socket, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let token = token();
        let inner = Arc::new(Inner {
            stop: AtomicBool::new(false),
            handlers: Mutex::new(BTreeMap::new()),
        });
        let thread_inner = inner.clone();
        let thread_token = token.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("rhema-cap".into())
            .spawn(move || accept_loop(listener, thread_inner, thread_token))
        {
            let _ = std::fs::remove_file(&host_socket);
            return Err(err);
        }
        Ok(Self {
            socket,
            token,
            inner,
            host_socket,
        })
    }

    /// The environment entries a shell needs to reach this endpoint.
    pub fn env(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            (VAR_CAP_SOCKET.to_owned(), self.socket.clone()),
            (VAR_CAP_TOKEN.to_owned(), self.token.clone()),
        ])
    }

    /// Replaces the handler at `path`.
    pub fn handle(&self, path: impl Into<String>, handler: Handler) {
        self.inner
            .handlers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(path.into(), handler);
    }

    /// The socket path shells use.
    pub fn socket(&self) -> &str {
        &self.socket
    }

    /// The bearer token shells present.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The socket path the host bound.
    pub fn host_socket(&self) -> &Path {
        &self.host_socket
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        let _ = UnixStream::connect(&self.host_socket);
        let _ = std::fs::remove_file(&self.host_socket);
    }
}

fn accept_loop(listener: UnixListener, inner: Arc<Inner>, token: String) {
    while !inner.stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let inner = inner.clone();
                let token = token.clone();
                let _ = std::thread::Builder::new()
                    .name("rhema-cap-call".into())
                    .spawn(move || serve(stream, &inner, &token));
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(ACCEPT_TICK);
            }
            Err(_) => break,
        }
    }
}

fn serve(mut stream: UnixStream, inner: &Inner, token: &str) {
    let request = match read_request(&mut stream) {
        Ok(request) => request,
        Err(err) => {
            let _ = write_response(
                &mut stream,
                400,
                &Reply {
                    code: 2,
                    stdout: String::new(),
                    stderr: format!("cap: {err}\n"),
                },
            );
            return;
        }
    };
    if request.token.as_deref() != Some(token) {
        let _ = write_response(
            &mut stream,
            401,
            &Reply {
                code: 4,
                stdout: String::new(),
                stderr: "cap: unauthorized\n".to_owned(),
            },
        );
        return;
    }
    let call = match serde_json::from_slice::<Call>(&request.body) {
        Ok(call) => call,
        Err(err) => {
            let _ = write_response(
                &mut stream,
                400,
                &Reply {
                    code: 2,
                    stdout: String::new(),
                    stderr: format!("cap: {err}\n"),
                },
            );
            return;
        }
    };
    let reply = answer(inner, &request.path, &call);
    let _ = write_response(&mut stream, 200, &reply);
}

fn answer(inner: &Inner, path: &str, call: &Call) -> Reply {
    let handler = inner
        .handlers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(path)
        .cloned();
    match handler {
        Some(handler) => handler(call),
        None => Reply {
            code: 2,
            stdout: String::new(),
            stderr: "cap: unknown path\n".to_owned(),
        },
    }
}

struct Request {
    path: String,
    token: Option<String>,
    body: Vec<u8>,
}

fn read_request(stream: &mut UnixStream) -> Result<Request, String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|err| err.to_string())?;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        if let Some(end) = find_header_end(&buffer) {
            break end;
        }
        if buffer.len() > 64 * 1024 {
            return Err("request headers are too large".into());
        }
        let read = stream.read(&mut chunk).map_err(|err| err.to_string())?;
        if read == 0 {
            return Err("the request ended before its headers".into());
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let header = String::from_utf8_lossy(&buffer[..header_end]);
    let mut lines = header.split("\r\n");
    let request_line = lines.next().ok_or("no request line")?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or("no method")?;
    let path = parts.next().ok_or("no path")?.to_owned();
    if method != "POST" {
        return Err("only POST is accepted".into());
    }
    let mut token = None;
    let mut length = 0usize;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("authorization") {
            token = value
                .strip_prefix("Bearer ")
                .or_else(|| value.strip_prefix("bearer "))
                .map(str::to_owned);
        } else if name.eq_ignore_ascii_case("content-length") {
            length = value.parse().map_err(|_| "bad content-length")?;
        }
    }
    if length > MAX_REQUEST_BYTES {
        return Err("the request body is too large".into());
    }
    let body_start = header_end + 4;
    while buffer.len() < body_start + length {
        let read = stream.read(&mut chunk).map_err(|err| err.to_string())?;
        if read == 0 {
            return Err("the request body ended early".into());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > MAX_REQUEST_BYTES + 64 * 1024 {
            return Err("the request body is too large".into());
        }
    }
    Ok(Request {
        path,
        token,
        body: buffer[body_start..body_start + length].to_vec(),
    })
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn write_response(stream: &mut UnixStream, status: u16, body: &Reply) -> std::io::Result<()> {
    let body = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()
}

fn token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
