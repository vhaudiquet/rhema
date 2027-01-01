//! Jobs and vision state for local and mounted sessions.
//!
//! Mounted sandboxes keep their state under the shared session tree.
//! Local frontends can request a separate pair of private directories
//! per session, which keeps concurrent conversations from sharing a tag
//! file or an image staging directory. Every wiring must outlive the
//! setup call that builds the kit list.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use rhema_sandbox::kit::SharedRoot;

/// The two wirings, each held for the process's life by [`wire`]'s
/// registry: dropping one deletes its state directory, so the map is
/// the owner the agent's shells cannot see.
#[derive(Clone, Default)]
pub struct Wirings {
    /// The jobs state and shell environment, when provisioning succeeded.
    pub jobs: Option<Arc<rhema_bash::jobs::Wiring>>,
    /// The vision staging state and shell environment, when provisioning succeeded.
    pub vision: Option<Arc<rhema_bash::vision::Wiring>>,
}

static WIRED: OnceLock<Mutex<BTreeMap<String, Wirings>>> = OnceLock::new();

fn registry() -> &'static Mutex<BTreeMap<String, Wirings>> {
    WIRED.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// The session's runtime key: the profile name, filtered to the
/// characters a directory can take, plus the process id so two live
/// sessions never share a tree.
pub use rhema_host_calls::runtime_session_key;

/// Provisions independent local jobs and vision state for one session.
/// The caller keeps the returned wirings alive for the session's life.
pub fn wire_local(session: &str) -> Wirings {
    wire_local_with(session, |message| eprintln!("warning: {message}"))
}

/// Provisions local state with frontend-specific failure reporting.
pub fn wire_local_with(session: &str, notice: impl Fn(String)) -> Wirings {
    let jobs = if rhema_bash::jobs::available() {
        rhema_bash::init::temp_dir("rhema-jobs")
            .ok()
            .and_then(
                |dir| match rhema_bash::jobs::provision_shared(dir, session) {
                    Ok(wiring) => Some(Arc::new(wiring)),
                    Err(err) => {
                        notice(format!("the local jobs state did not provision: {err}"));
                        None
                    }
                },
            )
    } else {
        None
    };
    let vision = rhema_bash::init::temp_dir("rhema-vision")
        .ok()
        .and_then(|dir| match rhema_bash::vision::provision_shared(dir) {
            Ok(wiring) => Some(Arc::new(wiring)),
            Err(err) => {
                notice(format!("the local vision state did not provision: {err}"));
                None
            }
        });
    Wirings { jobs, vision }
}

/// The session's wirings, built once per key. `key` is the runtime
/// session key [`runtime_session_key`] returns, the
/// same name [`rhema_sandbox::kit::place_shared`] places the init under.
pub fn wire(root: &SharedRoot, key: &str, jobs_tag: &str) -> Wirings {
    wire_with(root, key, jobs_tag, |message| {
        eprintln!("warning: {message}")
    })
}

/// The session's wirings, with frontend-specific failure reporting.
pub fn wire_with(root: &SharedRoot, key: &str, jobs_tag: &str, notice: impl Fn(String)) -> Wirings {
    let mut registry = registry().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(wired) = registry.get(key).cloned() {
        drop(registry);
        // The runtime key belongs to the profile and process, while the
        // jobs tag belongs to the conversation. A resume or clear keeps
        // the key and changes the tag, so the cached shell wiring must
        // move with it rather than leaving the old conversation's file.
        if let Some(jobs) = wired.jobs.as_ref()
            && let Err(err) = jobs.retag(jobs_tag)
        {
            notice(format!("the sandbox job tag was not updated: {err}"));
        }
        return wired;
    }
    let jobs = root.session_dir(key).join("jobs");
    let jobs = match rhema_bash::jobs::provision_shared(jobs, jobs_tag) {
        Ok(wiring) => Some(Arc::new(wiring)),
        Err(err) => {
            notice(format!("the sandbox jobs state did not provision: {err}"));
            None
        }
    };
    let vision = root.session_dir(key).join("vision");
    let vision = match rhema_bash::vision::provision_shared(vision) {
        Ok(wiring) => Some(Arc::new(wiring)),
        Err(err) => {
            notice(format!("the sandbox vision state did not provision: {err}"));
            None
        }
    };
    let wired = Wirings { jobs, vision };
    registry.insert(key.to_owned(), wired.clone());
    wired
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_session_provisions_jobs_and_vision_under_its_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = SharedRoot::new(dir.path());
        let wired = wire(&root, "k1", "tag");
        assert!(wired.jobs.is_some(), "jobs wires without a host rjob");
        assert!(wired.vision.is_some());
        assert!(root.session_dir("k1").join("jobs/session").is_file());
        assert!(root.session_dir("k1").join("vision/staging").is_dir());
        let again = wire(&root, "k1", "tag");
        assert_eq!(
            again.jobs.as_ref().map(Arc::as_ptr),
            wired.jobs.as_ref().map(Arc::as_ptr)
        );
        assert_eq!(
            again.vision.as_ref().map(Arc::as_ptr),
            wired.vision.as_ref().map(Arc::as_ptr)
        );
    }

    #[test]
    fn a_cached_shared_session_follows_its_conversation_tag() {
        let dir = tempfile::tempdir().unwrap();
        let root = SharedRoot::new(dir.path());
        let first = wire_with(&root, "retag-key", "old-tag", |_| {});
        let second = wire_with(&root, "retag-key", "new-tag", |_| {});
        assert_eq!(
            first.jobs.as_ref().map(Arc::as_ptr),
            second.jobs.as_ref().map(Arc::as_ptr)
        );
        assert_eq!(
            std::fs::read_to_string(root.session_dir("retag-key").join("jobs/session")).unwrap(),
            "new-tag"
        );
    }

    #[test]
    fn local_sessions_do_not_share_tags_or_image_staging() {
        let first = wire_local_with("local-first", |_| {});
        let second = wire_local_with("local-second", |_| {});
        let first_vision = first.vision.as_ref().expect("vision state");
        let second_vision = second.vision.as_ref().expect("vision state");
        assert_ne!(
            first_vision.shell_env[rhema_bash::vision::VAR_STAGING],
            second_vision.shell_env[rhema_bash::vision::VAR_STAGING]
        );
        if let (Some(first_jobs), Some(second_jobs)) = (first.jobs.as_ref(), second.jobs.as_ref()) {
            assert_ne!(
                first_jobs.shell_env[rhema_bash::jobs::VAR_SESSION_FILE],
                second_jobs.shell_env[rhema_bash::jobs::VAR_SESSION_FILE]
            );
            assert_eq!(
                std::fs::read_to_string(&first_jobs.shell_env[rhema_bash::jobs::VAR_SESSION_FILE])
                    .unwrap(),
                "local-first"
            );
            assert_eq!(
                std::fs::read_to_string(&second_jobs.shell_env[rhema_bash::jobs::VAR_SESSION_FILE])
                    .unwrap(),
                "local-second"
            );
        }
    }
}
