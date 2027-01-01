//! Shared shell-kit descriptions and sandbox environment assembly.

use std::collections::BTreeMap;

use rhema_bash::runtime::{Feature, Kit, Needs, Shell};
use rhema_sandbox::kit::SandboxKit;

/// The env for a sandbox with no shared root: the kits' vars, then the
/// installed helper as every stub's binary, then the static init and
/// the per-session state paths. The helper wins over a wiring's host
/// binary, the same order `place_shared` applies.
pub fn remote_kit_env(
    remote: &SandboxKit,
    key: &str,
    jobs: bool,
    vision: bool,
    kits: &[Kit],
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for kit in kits {
        env.extend(kit.vars.clone());
    }
    for kit in kits {
        for stub in &kit.stubs {
            env.insert(stub.bin_var.clone(), remote.helper.clone());
        }
    }
    env.insert(
        rhema_bash::init::VAR_BASH_ENV.to_owned(),
        remote.init.clone(),
    );
    if jobs {
        env.insert(
            rhema_bash::jobs::VAR_SESSION_FILE.to_owned(),
            remote.jobs_session(key),
        );
    }
    if vision {
        env.insert(
            rhema_bash::vision::VAR_STAGING.to_owned(),
            remote.vision_staging(key),
        );
    }
    env
}

/// The static kit set every sandbox init carries. The per-session env
/// decides which features are available; a kit with no env is absent,
/// not broken.
pub fn sandbox_stub_kits() -> Vec<Kit> {
    vec![
        Kit::new(Feature::Jobs, Vec::new(), Needs::MACRO).with_shell(rhema_bash::jobs::shell()),
        Kit::new(Feature::Vision, Vec::new(), Needs::SHELL_STATE).with_shell(
            Shell::new(rhema_bash::vision::NAME, rhema_bash::vision::SHELL_BODY)
                .expect("the built-in vision macro is valid shell"),
        ),
        Kit::new(Feature::Search, Vec::new(), Needs::HOST_CALL).with_shell(
            Shell::new(
                rhema_bash::websearch::NAME,
                rhema_bash::websearch::SHELL_BODY,
            )
            .expect("the built-in search macro is valid shell"),
        ),
        Kit::new(Feature::Decision, Vec::new(), Needs::HOST_CALL).with_shell(
            Shell::new(rhema_bash::decision::NAME, rhema_bash::decision::SHELL_BODY)
                .expect("the built-in decide macro is valid shell"),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_env_uses_the_helper_and_runtime_keyed_state() {
        let remote = SandboxKit {
            helper: "/home/u/.cache/rhema/kit/3/rhema".into(),
            helper_dir: "/home/u/.cache/rhema/kit/3".into(),
            init: "/home/u/.cache/rhema/runtime/init.sh".into(),
            root: "/home/u/.cache/rhema/runtime".into(),
            rjob: true,
        };
        let mut jobs = Kit::new(
            Feature::Jobs,
            vec![
                rhema_bash::runtime::Stub::new("job", "RHEMA_JOBS_BIN", vec!["__jobs".into()])
                    .unwrap(),
            ],
            Needs::MACRO,
        );
        jobs.vars
            .insert("RHEMA_JOBS_BIN".into(), "/host/bin/rhema".into());
        let env = remote_kit_env(&remote, "k1", true, true, &[jobs]);
        assert_eq!(env["BASH_ENV"], remote.init);
        assert_eq!(env["RHEMA_JOBS_BIN"], remote.helper);
        assert_eq!(
            env[rhema_bash::jobs::VAR_SESSION_FILE],
            "/home/u/.cache/rhema/runtime/sessions/k1/jobs/session"
        );
        assert_eq!(
            env[rhema_bash::vision::VAR_STAGING],
            "/home/u/.cache/rhema/runtime/sessions/k1/vision/staging"
        );
    }

    #[test]
    fn the_static_job_kit_uses_the_shell_macro() {
        let kits = sandbox_stub_kits();
        let jobs = kits
            .iter()
            .find(|kit| kit.feature == Feature::Jobs)
            .expect("the jobs kit");
        assert!(jobs.stubs.is_empty());
        assert_eq!(jobs.shells.len(), 1);
        assert_eq!(jobs.shells[0].name, "job");
        assert!(jobs.shells[0].body.contains("rjob list --json"));
    }
}
