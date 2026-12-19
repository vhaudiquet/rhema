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
//!
//! The directories live exactly as long as the process that made them.
//! `temp_dir` records every directory it hands out,
//! [`remove_temp_dirs`] deletes them at a clean exit, and the first
//! `temp_dir` call in a process sweeps the pid-stamped leftovers of
//! dead processes. A signal kill skips both paths, so the sweep is the
//! floor: the next rhema process on the machine heals the debris.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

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
    // Once per process, before the first provisioning: the leftovers
    // of dead processes are garbage this process can name precisely,
    // and no other moment is guaranteed to run.
    SWEPT.get_or_init(|| {
        let root = std::env::temp_dir();
        sweep_stale(&root);
    });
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
    OWNED
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .map(|mut owned| owned.push(dir.clone()))
        .unwrap_or_default();
    Ok(dir)
}

/// The directories `temp_dir` handed out in this process, removed by
/// [`remove_temp_dirs`]. A `Mutex` because provisioning races with
/// nothing: pushes happen at provisioning, the drain at exit.
static OWNED: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();

/// Guards the once-per-process sweep.
static SWEPT: OnceLock<()> = OnceLock::new();

/// How old a provisioning left-behind must be before a process with no
/// way to check liveness (no `/proc`) treats it as abandoned. A wiring
/// outliving its process for a week is not a shape this codebase has.
#[cfg(not(target_os = "linux"))]
const STALE_AGE: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

/// Deletes the directories this process provisioned through
/// [`temp_dir`]. A clean run calls it once on the way out; directories
/// already deleted by a wiring's `Drop` report errors that are ignored.
pub fn remove_temp_dirs() {
    let Some(owned) = OWNED.get() else {
        return;
    };
    let dirs = owned
        .lock()
        .map(|mut dirs| std::mem::take(&mut *dirs))
        .unwrap_or_default();
    for dir in dirs {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Removes the pid-stamped provisioning leftovers of dead processes
/// under `root`. The names are exact: `rhema-{any}-{pid}` or
/// `rhema-{any}-{pid}-{nanos}`, all digits where digits are required.
/// Scratch that only looks like the shape (`rhema-build-42`) is
/// indistinguishable from provisioning and goes with it; scratch with
/// a suffix (`rhema-build.log`) does not match and stays.
fn sweep_stale(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Some((pid, _)) = stale_parts(&entry.file_name()) else {
            continue;
        };
        // This process's own directories are in use by definition, and
        // on hosts without `/proc` they are the only liveness the sweep
        // can name.
        if pid == std::process::id() {
            continue;
        }
        if !is_stale(&entry, pid) {
            continue;
        }
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let _ = if is_dir {
            std::fs::remove_dir_all(entry.path())
        } else {
            std::fs::remove_file(entry.path())
        };
    }
}

/// Whether the entry's owning process is gone. Linux reads `/proc`,
/// which answers for any user and needs no permissions; elsewhere the
/// birth time stands in, old enough that no live wiring reaches it.
#[cfg(target_os = "linux")]
fn is_stale(_entry: &std::fs::DirEntry, pid: u32) -> bool {
    !Path::new("/proc").join(pid.to_string()).exists()
}

#[cfg(not(target_os = "linux"))]
fn is_stale(entry: &std::fs::DirEntry, _pid: u32) -> bool {
    entry
        .metadata()
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|born| std::time::SystemTime::now().duration_since(born).ok())
        .is_some_and(|age| age >= STALE_AGE)
}

/// Parses a leftover's name into its owning pid and, when the name
/// carries it, the provisioning nanos. `None` for every name that is
/// not the exact provisioning shape, which is what keeps scratch,
/// session records, and other crates' files out of the sweep.
fn stale_parts(name: &std::ffi::OsStr) -> Option<(u32, Option<u128>)> {
    let rest = name.to_str()?.strip_prefix("rhema-")?;
    // A dot or a slash means a suffix or a path, and neither is a
    // provisioning name.
    if !rest
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    let segments: Vec<&str> = rest.split('-').collect();
    // No empty segment: `rhema--1` and `rhema-1-` are not provisioning
    // names, and the body must keep at least one word.
    if segments.iter().any(|s| s.is_empty()) {
        return None;
    }
    // The body is a word the codebase chose (`vision`, `app-home`); a
    // leading digit means a coincidence of shape (`rhema-1-2`), not a
    // provisioning, and the sweep leaves it alone.
    if segments[0]
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit())
    {
        return None;
    }
    // `rhema-{body}-{pid}-{nanos}`, the shape `temp_dir` writes.
    if segments.len() >= 3
        && let (Ok(pid), Ok(nanos)) = (
            segments[segments.len() - 2].parse::<u32>(),
            segments[segments.len() - 1].parse::<u128>(),
        )
    {
        return Some((pid, Some(nanos)));
    }
    // `rhema-{body}-{pid}`, the shape the test homes used to write.
    if segments.len() >= 2
        && let Ok(pid) = segments[segments.len() - 1].parse::<u32>()
    {
        return Some((pid, None));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provisioning_names_parse_into_owner_and_birth() {
        let parse = |name| stale_parts(std::ffi::OsStr::new(name));
        assert_eq!(
            parse("rhema-vision-993410-1795634495674832994"),
            Some((993410, Some(1795634495674832994)))
        );
        assert_eq!(parse("rhema-app-home-1005461"), Some((1005461, None)));
        assert_eq!(
            parse("rhema-kit-104775-1797351278563050769"),
            Some((104775, Some(1797351278563050769)))
        );
        assert_eq!(
            parse("rhema-claw-vision-675425-1797358087249863296"),
            Some((675425, Some(1797358087249863296)))
        );
    }

    #[test]
    fn names_that_are_not_provisionings_do_not_parse() {
        let parse = |name| stale_parts(std::ffi::OsStr::new(name));
        // Session records, scratch with suffixes, other crates' files.
        assert_eq!(parse("rhema-jobs-0001797283139962-00-stopped"), None);
        assert_eq!(parse("rhema-zone.txt"), None);
        assert_eq!(parse("rhema-web-build.log"), None);
        assert_eq!(parse("rhema-catalog-993410-1726200000000.json"), None);
        assert_eq!(parse("rhema-mcp-rewire-key-4139d3c0"), None);
        assert_eq!(parse("rhema-t3-token-3LdbiH"), None);
        // Digits alone are not a body.
        assert_eq!(parse("rhema-123"), None);
        assert_eq!(parse("rhema-1-2"), None);
        assert_eq!(parse("rhema-123-456"), None);
        assert_eq!(parse("rhema--1"), None);
        // Not a provisioning prefix at all.
        assert_eq!(parse("subagent-check.NHwhz3"), None);
        assert_eq!(
            parse("rhema-vision-993410-1795634495674832994/see-1.img"),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_first_provisioning_sweeps_dead_processes_and_keeps_live_ones() {
        let root = std::env::temp_dir();
        // A pid far past every pid_max: nobody owns it.
        let dead = u32::MAX - 1;
        let abandoned_dir = root.join(format!("rhema-vision-{dead}-1000000000000000000"));
        std::fs::create_dir_all(&abandoned_dir).expect("the abandoned fixture creates");
        let live_dir = root.join(format!(
            "rhema-kit-{}-1000000000000000001",
            std::process::id()
        ));
        std::fs::create_dir_all(&live_dir).expect("the live fixture creates");
        let scratch = root.join("rhema-zone.txt");
        std::fs::write(&scratch, b"keep me").expect("the scratch fixture writes");

        sweep_stale(&root);

        assert!(!abandoned_dir.exists(), "the abandoned dir is swept");
        assert!(live_dir.exists(), "this process's dir survives");
        assert!(scratch.exists(), "scratch without the shape survives");
        std::fs::remove_dir_all(live_dir).ok();
        std::fs::remove_file(scratch).ok();
    }

    #[test]
    fn remove_temp_dirs_deletes_what_this_process_provisioned() {
        let dir = temp_dir("rhema-init-remove-test").expect("the temp dir provisions");
        assert!(dir.exists());
        remove_temp_dirs();
        assert!(!dir.exists());
    }
}
