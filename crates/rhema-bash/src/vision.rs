//! The `see` macro: how a command's output becomes an image the model
//! sees.
//!
//! There is no native tool for this, images are shell data like any
//! other, so the surface is a bash function the model pipes into:
//!
//! ```sh
//! curl -sL https://example.com/photo.png | see
//! see screenshots/capture.png
//! ```
//!
//! Two halves, joined by a staging directory:
//!
//! - [`SHELL_BODY`] is the whole `see` function, written into the
//!   session's init file: it stages through core shell tools, so no
//!   helper binary is needed on the host or in a sandbox. The env map
//!   carries the staging directory's name; [`wire`] builds it once per
//!   process and a frontend layers the map over
//!   `HostAgentConfig::shell_env`. [`provision_shared`] is the same
//!   state under a sandbox session tree.
//! - `attach` runs after every `bash` command that reaches an exit:
//!   [`ShellTools`](crate::ShellTools) drains the staging directory,
//!   turns each staged image into a [`ToolResult`] image block, and
//!   notes the rest in text. Bytes never ride stdout, so output caps
//!   and truncation cannot eat them.
//!
//! A staged image a command never got to see, the model staged it, it
//! belongs in the model's context, attaches even when the command
//! failed or timed out. A remote sandbox stages into its own cache; a
//! frontend that installs a [`VisionPull`] reads those files back over
//! the sandbox file route after the command, so `attach` never needs a
//! host path that does not exist.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;

use base64::Engine as _;
use rhema_core::{Image, ImageMediaType, ToolResult};

/// The bash function's name, and the model's whole interface. A rename
/// is this constant plus the prompt section and the spec text.
pub const NAME: &str = "see";

/// The env var holding the staging directory the function writes and
/// `attach` drains.
pub const VAR_STAGING: &str = "RHEMA_VISION_STAGING";

/// The `see` function's body. It stages through core shell tools, so
/// no helper binary is needed on the host or in a sandbox; the host's
/// `attach` still consumes the files.
pub const SHELL_BODY: &str = r#"local staging="${RHEMA_VISION_STAGING:-}"
if [ -z "$staging" ]; then
  printf 'see: not wired in this shell (no RHEMA_VISION_STAGING)\n' >&2
  return 4
fi
if ! mkdir -p "$staging" 2>/dev/null; then
  printf 'see: staging failed: cannot create %s\n' "$staging" >&2
  return 3
fi
local limit=5242880
local failed=0
local index=0
local stdin=0
local path tmp size magic
if [ "$#" -eq 0 ]; then
  stdin=1
  set -- ""
fi
for path in "$@"; do
  tmp="$staging/$$-$(date +%s)-$RANDOM-$index.img"
  if [ "$stdin" -eq 1 ]; then
    if ! head -c $((limit + 1)) > "$tmp"; then
      rm -f "$tmp"
      printf 'see: reading stdin failed\n' >&2
      return 3
    fi
  elif ! head -c $((limit + 1)) "$path" > "$tmp"; then
    rm -f "$tmp"
    printf 'see: %s: cannot read\n' "$path" >&2
    failed=$((failed + 1))
    index=$((index + 1))
    continue
  fi
  size=$(wc -c < "$tmp" | tr -d ' ')
  if [ "$size" -eq 0 ]; then
    rm -f "$tmp"
    if [ "$stdin" -eq 1 ]; then
      printf 'see: no bytes arrived on stdin\n' >&2
      return 1
    fi
    printf 'see: %s: no bytes arrived\n' "$path" >&2
    failed=$((failed + 1))
    index=$((index + 1))
    continue
  fi
  if [ "$size" -gt "$limit" ]; then
    rm -f "$tmp"
    if [ "$stdin" -eq 1 ]; then
      printf 'see: image too large: %s bytes, the limit is %s\n' "$size" "$limit" >&2
      return 2
    fi
    printf 'see: %s: image too large: %s bytes, the limit is %s\n' "$path" "$size" "$limit" >&2
    failed=$((failed + 1))
    index=$((index + 1))
    continue
  fi
  magic=$(od -An -tx1 -N12 "$tmp" | tr -d ' \n')
  case "$magic" in
    89504e470d0a1a0a*|ffd8ff*|474946383761*|474946383961*|52494646????????57454250*)
      if [ "$stdin" -eq 1 ]; then
        printf '[image staged for viewing: %s bytes]\n' "$size"
      else
        printf '[image staged for viewing: %s]\n' "$path"
      fi
      ;;
    *)
      rm -f "$tmp"
      if [ "$stdin" -eq 1 ]; then
        printf 'see: not a recognized image (png, jpeg, gif, webp)\n' >&2
        return 2
      fi
      printf 'see: %s: not a recognized image (png, jpeg, gif, webp)\n' "$path" >&2
      failed=$((failed + 1))
      ;;
  esac
  index=$((index + 1))
done
if [ "$failed" -gt 0 ]; then
  return 2
fi
return 0
"#;

/// The host-side half of a sandbox with no shared staging directory:
/// after a command, the executor's owner drains the staged files
/// through the sandbox's own read path. The bytes are already consumed
/// on the far side when this returns.
#[async_trait]
pub trait VisionPull: Send + Sync {
    /// Every staged file, in the order the sandbox listed it, already
    /// deleted from the sandbox.
    async fn take(&self) -> Vec<Vec<u8>>;
}

/// The largest image one staged file may carry: 5 MB, the API-side
/// per-image ceiling of the Anthropic Messages API, the strictest
/// target. Larger images are refused at both ends of the pipe, so the
/// model learns the limit from the error and not from a silent drop.
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// The most images one tool result may carry. A command can stage
/// dozens of screenshots; past this cap the extras stay dropped, with
/// the count in the result's text, because a result of unbounded image
/// blocks is a context-budget accident waiting for a `for` loop.
const MAX_IMAGES_PER_RESULT: usize = 8;

/// The system-prompt section a wired frontend renders: the macro's
/// whole documentation, as [`include_str!`] of the file beside this
/// module, the same crate-root data file the system template ships
/// as. No trailing newline: the template interpolates the bytes
/// verbatim.
pub const PROMPT_SECTION: &str = include_str!("../SYSTEM_SEE.md");

/// One process's wiring: the env map a frontend layers over
/// `HostAgentConfig::shell_env`, the prompt section to render, and
/// the provisioned directory held for the process's life, dropping it
/// deletes the staging directory under it, so the wiring must outlive
/// every session it feeds.
pub struct Wiring {
    /// The env map: `RHEMA_VISION_STAGING`.
    pub shell_env: BTreeMap<String, String>,
    /// The prompt's `vision` section text, verbatim.
    pub section: &'static str,
    dir: PathBuf,
}

impl Drop for Wiring {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

static WIRED: OnceLock<Option<Arc<Wiring>>> = OnceLock::new();

/// The process's wiring, built on first use and kept for the process's
/// life. `None` when provisioning failed (the answer is cached; a
/// failed temp dir does not retry).
pub fn wire() -> Option<&'static Arc<Wiring>> {
    WIRED
        .get_or_init(|| {
            let dir = crate::init::temp_dir("rhema-vision").ok()?;
            provision_in_dir(dir).map(Arc::new).ok()
        })
        .as_ref()
}

/// Provisions the state into `dir`, the shared-root placement: the
/// sandbox session tree owns the directory, and the returned wiring
/// keeps it alive for the process's life. No init file: the shared
/// kit init is the only one a sandbox reads.
///
/// # Errors
///
/// The staging directory cannot be created.
pub fn provision_shared(dir: PathBuf) -> std::io::Result<Wiring> {
    provision_in_dir(dir)
}

/// The state provision: the 0700 dir, the staging directory, the env
/// map.
fn provision_in_dir(dir: PathBuf) -> std::io::Result<Wiring> {
    let staging = dir.join("staging");
    std::fs::create_dir_all(&staging)?;
    let mut shell_env = BTreeMap::new();
    shell_env.insert(VAR_STAGING.to_owned(), staging.display().to_string());
    Ok(Wiring {
        shell_env,
        section: PROMPT_SECTION,
        dir,
    })
}

/// Drains the staging directory into `result`: every recognizable,
/// in-cap image joins [`ToolResult::images`], every staged file is
/// consumed, and what could not attach is said in the result's text.
/// Idempotent by construction, the directory empties, so a result
/// that runs twice attaches once.
pub(crate) fn attach(staging: &Path, result: &mut ToolResult) {
    let Ok(entries) = std::fs::read_dir(staging) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    let mut files = Vec::new();
    for path in paths {
        // Consume unconditionally: a file we cannot read is not left to
        // fail the next result too.
        let bytes = std::fs::read(&path).ok();
        let _ = std::fs::remove_file(&path);
        if let Some(bytes) = bytes {
            files.push(bytes);
        }
    }
    attach_bytes(files, result);
}

/// The same attach over bytes a sandbox pull already read, for a
/// backend with no shared staging directory.
pub(crate) fn attach_bytes(files: Vec<Vec<u8>>, result: &mut ToolResult) {
    let mut attached: Vec<Image> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    for bytes in files {
        if bytes.len() > MAX_IMAGE_BYTES {
            dropped.push(format!(
                "{} bytes over the {} byte limit",
                bytes.len(),
                MAX_IMAGE_BYTES
            ));
            continue;
        }
        let Some(media_type) = ImageMediaType::sniff(&bytes) else {
            dropped.push(format!("{} bytes, not a recognized image", bytes.len()));
            continue;
        };
        if attached.len() == MAX_IMAGES_PER_RESULT {
            dropped.push(format!(
                "1 more image ({}) dropped: at most {MAX_IMAGES_PER_RESULT} attach per result",
                media_type.as_str()
            ));
            continue;
        }
        attached.push(Image::new(
            media_type,
            base64::engine::general_purpose::STANDARD.encode(&bytes),
        ));
    }
    if attached.is_empty() && dropped.is_empty() {
        return;
    }
    let count = attached.len();
    result.images.extend(attached);
    result.content.push_str(&format!(
        "\n[{count} image(s) attached and visible to you{}]",
        if dropped.is_empty() {
            String::new()
        } else {
            format!("; dropped: {}", dropped.join("; "))
        }
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal valid PNG: the 8-byte magic plus an IHDR chunk's
    /// length and type, enough for the sniffer, nothing more.
    fn png_bytes() -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&[0, 0, 0, 13]);
        bytes.extend_from_slice(b"IHDR");
        bytes
    }

    #[test]
    fn a_shared_provision_uses_the_given_dir_and_cleans_it_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vision");
        let wiring = provision_shared(path.clone()).unwrap();
        assert!(path.join("staging").is_dir());
        assert_eq!(
            wiring.shell_env.get(VAR_STAGING).map(String::as_str),
            Some(path.join("staging").display().to_string().as_str())
        );
        drop(wiring);
        assert!(!path.exists(), "the wiring owns the shared directory");
    }

    #[test]
    fn attach_moves_staged_images_into_the_result_and_empties_the_dir() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.img"), png_bytes()).unwrap();
        std::fs::write(dir.path().join("b.img"), b"not an image").unwrap();

        let mut result = ToolResult::success("c1", "out");
        attach(dir.path(), &mut result);
        assert_eq!(result.images.len(), 1);
        assert_eq!(result.images[0].media_type, ImageMediaType::Png);
        assert!(
            result.content.contains("1 image(s) attached"),
            "{}",
            result.content
        );
        assert!(
            result.content.contains("not a recognized image"),
            "{}",
            result.content
        );
        assert!(
            std::fs::read_dir(dir.path()).unwrap().next().is_none(),
            "the staging dir empties"
        );

        // A second attach is a no-op: the note does not repeat.
        attach(dir.path(), &mut result);
        assert_eq!(result.images.len(), 1);
        assert_eq!(result.content.matches("attached").count(), 1);
    }

    #[test]
    fn attach_caps_the_images_per_result() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..=MAX_IMAGES_PER_RESULT {
            std::fs::write(dir.path().join(format!("{index}.img")), png_bytes()).unwrap();
        }
        let mut result = ToolResult::success("c1", "out");
        attach(dir.path(), &mut result);
        assert_eq!(result.images.len(), MAX_IMAGES_PER_RESULT);
        assert!(
            result
                .content
                .contains(&format!("at most {MAX_IMAGES_PER_RESULT} attach")),
            "{}",
            result.content
        );
    }

    #[test]
    fn an_unreadable_staged_file_drops_without_poisoning_the_result() {
        let dir = tempfile::tempdir().unwrap();
        // A directory masquerading as a staged file: read fails, remove
        // fails, and the attach must neither panic nor note it.
        std::fs::create_dir(dir.path().join("dir.img")).unwrap();
        let mut result = ToolResult::success("c1", "out");
        attach(dir.path(), &mut result);
        assert_eq!(result.images, Vec::new());
        assert_eq!(result.content, "out");
    }

    #[test]
    fn the_shell_macro_stages_a_file_and_refuses_bad_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let init = dir.path().join("init.bash");
        std::fs::write(&init, format!("{NAME}() {{\n{SHELL_BODY}\n}}\n")).unwrap();
        let staging_dir = dir.path().join("staging");
        std::fs::create_dir(&staging_dir).unwrap();
        let staging = staging_dir.to_str().unwrap();
        let image = dir.path().join("a.png");
        std::fs::write(&image, png_bytes()).unwrap();
        let run = |body: &str, image: Option<&Path>| {
            let mut command = std::process::Command::new("bash");
            command
                .arg("-c")
                .arg(body)
                .env("BASH_ENV", &init)
                .env(VAR_STAGING, staging);
            if let Some(image) = image {
                command.env("RHEMA_TEST_IMAGE", image);
            }
            command.output().unwrap()
        };
        let out = run("see \"$RHEMA_TEST_IMAGE\"", Some(&image));
        assert!(out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("image staged for viewing"),
            "{out:?}"
        );
        let staged: Vec<_> = std::fs::read_dir(&staging_dir).unwrap().flatten().collect();
        assert_eq!(staged.len(), 1, "{staged:?}");
        assert_eq!(std::fs::read(staged[0].path()).unwrap(), png_bytes());

        let text = dir.path().join("a.txt");
        std::fs::write(&text, b"not an image").unwrap();
        let out = run("see \"$RHEMA_TEST_IMAGE\"", Some(&text));
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("not a recognized image"),
            "{out:?}"
        );

        let out = run("see < \"$RHEMA_TEST_IMAGE\"", Some(&image));
        assert!(out.status.success(), "stdin: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("image staged for viewing"),
            "{out:?}"
        );
    }
}
