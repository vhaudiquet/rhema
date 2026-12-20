//! The host-call transport shared by shell macros that run providers
//! in the host process.
//!
//! The transport owns one authenticated HTTP/1.1 exchange per Unix
//! socket connection. It knows nothing about search, decisions, or
//! provider configuration. A session router registers a [`Handler`]
//! for each path it exposes.

#![forbid(unsafe_code)]

use std::sync::Arc;

#[cfg(not(unix))]
mod other;
#[cfg(unix)]
mod unix;

#[cfg(not(unix))]
pub use other::Endpoint;
#[cfg(unix)]
pub use unix::Endpoint;

/// One request a shell macro sends to the host.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub struct Call {
    /// The shell function's arguments, without the function name.
    #[serde(default)]
    pub argv: Vec<String>,
    /// The shell function's standard input, when it reads any.
    #[serde(default)]
    pub stdin: String,
}

/// The host's answer to one [`Call`].
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Reply {
    /// The shell function's exit code.
    pub code: i32,
    /// Text the shell function writes to standard output.
    pub stdout: String,
    /// Text the shell function writes to standard error.
    pub stderr: String,
}

/// One operation the endpoint exposes at a path.
pub type Handler = Arc<dyn Fn(&Call) -> Reply + Send + Sync + 'static>;

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;

    fn endpoint(name: &str) -> (tempfile::TempDir, Endpoint) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("cap.sock");
        let endpoint = Endpoint::bind(&socket, socket.to_string_lossy()).unwrap();
        assert!(!name.is_empty());
        (dir, endpoint)
    }

    fn call(endpoint: &Endpoint, path: &str, body: &str, token: Option<&str>) -> String {
        let mut stream = UnixStream::connect(endpoint.socket()).unwrap();
        let authorization = token
            .map(|token| format!("Authorization: Bearer {token}\r\n"))
            .unwrap_or_default();
        let request = format!(
            "POST {path} HTTP/1.1\r\n{authorization}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).unwrap();
        String::from_utf8(reply).unwrap()
    }

    #[test]
    fn a_registered_handler_round_trips_argv_and_stdin() {
        let (_dir, endpoint) = endpoint("round-trip");
        endpoint.handle(
            "/v1/echo",
            Arc::new(|call: &Call| Reply {
                code: 0,
                stdout: format!("{}:{}", call.argv.join(" "), call.stdin),
                stderr: String::new(),
            }),
        );
        let reply = call(
            &endpoint,
            "/v1/echo",
            r#"{"argv":["one","two"],"stdin":"input"}"#,
            Some(endpoint.token()),
        );
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert!(reply.ends_with(r#"{"code":0,"stdout":"one two:input","stderr":""}"#));
    }

    #[test]
    fn a_missing_token_is_refused() {
        let (_dir, endpoint) = endpoint("token");
        let reply = call(&endpoint, "/v1/echo", "{}", None);
        assert!(reply.starts_with("HTTP/1.1 401"), "{reply}");
    }

    #[test]
    fn an_unregistered_path_is_an_in_band_error() {
        let (_dir, endpoint) = endpoint("unknown");
        let reply = call(&endpoint, "/v1/missing", "{}", Some(endpoint.token()));
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert!(reply.contains("cap: unknown path"), "{reply}");
    }

    #[test]
    fn the_socket_is_private_to_the_session_user() {
        let (_dir, endpoint) = endpoint("permissions");
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(PathBuf::from(endpoint.socket()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
