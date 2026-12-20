//! Stub for platforms without Unix sockets.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::Handler;

/// A host-call endpoint. Binding always fails off Unix.
pub struct Endpoint;

impl Endpoint {
    /// Returns an unsupported-platform error.
    pub fn bind(
        _host_socket: impl Into<PathBuf>,
        _socket: impl Into<String>,
    ) -> std::io::Result<Self> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "host calls need Unix sockets on this platform",
        ))
    }

    /// Returns no environment off Unix.
    pub fn env(&self) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    /// Accepts no handler off Unix.
    pub fn handle(&self, _path: impl Into<String>, _handler: Handler) {}

    /// Returns an empty socket path.
    pub fn socket(&self) -> &str {
        ""
    }

    /// Returns an empty token.
    pub fn token(&self) -> &str {
        ""
    }

    /// Returns an empty host path.
    pub fn host_socket(&self) -> &Path {
        Path::new("")
    }
}
