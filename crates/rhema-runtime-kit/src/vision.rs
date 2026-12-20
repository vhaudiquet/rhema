//! Host-side transfer of images staged by the `see` shell macro.
//!
//! A sandbox with no shared staging directory exposes its files through
//! the sandbox file route. This pull lists those files, reads them, and
//! removes them so each image attaches to exactly one tool result.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rhema_sandbox::{OutputOnly, RunRequest, Sandbox};

/// The remote vision pull: asks the sandbox for its staged files, reads
/// them through `read_file`, and removes them. The host never guesses a
/// host path for a sandbox path.
pub struct SandboxVisionPull {
    /// The sandbox the command ran in.
    pub sandbox: Arc<dyn Sandbox>,
    /// The workspace the command runs from, the one directory every
    /// backend mount exposes.
    pub workspace: String,
    /// The staging directory, sandbox path.
    pub staging: String,
}

#[async_trait::async_trait]
impl rhema_bash::vision::VisionPull for SandboxVisionPull {
    async fn take(&self) -> Vec<Vec<u8>> {
        let command = format!(
            "find {} -maxdepth 1 -type f -print 2>/dev/null || true",
            shquote(&self.staging)
        );
        let mut progress = OutputOnly(|_| {});
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let Ok(outcome) = self
            .sandbox
            .run(
                RunRequest {
                    command,
                    cwd: PathBuf::from(&self.workspace),
                    timeout: Duration::from_secs(10),
                    env: std::collections::BTreeMap::new(),
                },
                &cancel,
                &mut progress,
            )
            .await
        else {
            return Vec::new();
        };
        let listing = String::from_utf8_lossy(&outcome.stdout);
        let paths: Vec<&str> = listing
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with('/'))
            .collect();
        if paths.is_empty() {
            return Vec::new();
        }
        let mut files = Vec::new();
        for path in &paths {
            if let Ok(bytes) = self.sandbox.read_file(path).await {
                files.push(bytes);
            }
        }
        // Consume unconditionally: a file the read failed on is not
        // left to fail the next result too.
        let rm = format!(
            "rm -f {}",
            paths
                .iter()
                .map(|path| shquote(path))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let _ = self
            .sandbox
            .run(
                RunRequest {
                    command: rm,
                    cwd: PathBuf::from(&self.workspace),
                    timeout: Duration::from_secs(10),
                    env: std::collections::BTreeMap::new(),
                },
                &cancel,
                &mut progress,
            )
            .await;
        files
    }
}

/// Single-quotes one word for a sandbox shell.
fn shquote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhema_sandbox::mock::ScriptedSandbox;

    #[tokio::test]
    async fn a_remote_pull_reads_and_consumes_the_staged_file() {
        let sandbox = Arc::new(ScriptedSandbox::new());
        let image = b"\x89PNG\r\n\x1a\nrest".to_vec();
        let path = "/home/u/.cache/rhema/runtime/sessions/k/vision/staging/1.img";
        sandbox.write_file(path, &image).await.unwrap();
        sandbox.push_run(Ok(rhema_sandbox::RunOutcome {
            stdout: format!("{path}\n").into_bytes(),
            stderr: Vec::new(),
            code: Some(0),
        }));
        let pull = SandboxVisionPull {
            sandbox: sandbox.clone(),
            workspace: "/workspace".to_owned(),
            staging: "/home/u/.cache/rhema/runtime/sessions/k/vision/staging".to_owned(),
        };
        let files = rhema_bash::vision::VisionPull::take(&pull).await;
        assert_eq!(files, vec![image]);
        let executed = sandbox.executed();
        assert!(executed[0].starts_with("find "), "{executed:?}");
        assert!(executed[1].starts_with("rm -f "), "{executed:?}");
    }
}
