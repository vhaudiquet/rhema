//! The `BASH_ENV` init-file provisioner the macros share.
//!
//! A provisioned function reaches a command through non-interactive
//! bash's `BASH_ENV`: the executor layers the wiring's env map onto
//! every command, a `bash -c` child sources the file named there, and
//! the function is visible in pipelines, substitutions, `set -eu`
//! bodies, and nested `bash -c` children. The kit placement writes that
//! file; the wirings own their function bodies and env vars.
//!
//! This module owns the parts whose shape is a reviewed failure mode,
//! once: the `BASH_ENV` name and the mode-0700 directory each wiring
//! keeps its state in.

use std::path::PathBuf;

/// The env var non-interactive bash reads its init file from, the one
/// name every provision shares.
pub const VAR_BASH_ENV: &str = "BASH_ENV";

/// Creates a per-process directory under the system temp dir, named
/// `{name}-{pid}-{nanos}` and mode `0700`. The callers own the delete:
/// each wiring removes its directory when its guard drops.
///
/// # Errors
///
/// The directory cannot be created or its mode cannot be set.
pub fn temp_dir(name: &str) -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!(
        "{name}-{}-{}",
        std::process::id(),
        // Nanos of the call: production provisions once per process,
        // but tests provision repeatedly in one process and each dir
        // is owned exclusively by one wiring.
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}
