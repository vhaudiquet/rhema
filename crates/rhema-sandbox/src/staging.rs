//! The in-memory seed's stage file.
//!
//! [`WorkspaceSeed::Tarball`] carries base64; the transports read
//! files, not strings. [`stage_base64_seed`] decodes the payload into
//! a temp file as it goes — the engine streams the decode, so the
//! transport's memory stays flat in the seed's size — and hands back
//! the path with a guard that removes the file at the end of the
//! seed call.

use crate::{SandboxError, WorkspaceSeed};

/// A staged seed file that removes itself when the seed call ends.
///
/// Held beside the path it belongs to: the transports keep the guard
/// alive across the awaits that read the file, and the file is gone
/// when the call returns or fails.
#[derive(Debug)]
pub struct StageGuard(std::path::PathBuf);

impl std::ops::Deref for StageGuard {
    type Target = std::path::Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<std::path::Path> for StageGuard {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for StageGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The seed's tarball as a file: a [`WorkspaceSeed::TarballFile`]'s
/// path as it stands, a [`WorkspaceSeed::Tarball`]'s base64 decoded
/// into a fresh stage file. Either way the caller holds the guard
/// until the transport has read the last byte.
pub fn stage_seed_tarball(seed: &WorkspaceSeed) -> Result<(StageGuard, String), SandboxError> {
    match seed {
        WorkspaceSeed::TarballFile { name, tar_gz } => {
            Ok((StageGuard(tar_gz.clone()), name.clone()))
        }
        WorkspaceSeed::Tarball {
            name,
            tar_gz_base64,
        } => {
            use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
            // Middle pieces of a streamed decode carry no padding:
            // indifferent mode accepts the padded tail and the
            // unpadded rest alike.
            let engine = GeneralPurpose::new(
                &base64::alphabet::STANDARD,
                GeneralPurposeConfig::new()
                    .with_decode_padding_mode(DecodePaddingMode::Indifferent),
            );
            let dir = std::env::temp_dir();
            std::fs::create_dir_all(&dir).map_err(|err| {
                SandboxError::Failed(format!("cannot create the seed stage dir: {err}"))
            })?;
            let path = dir.join(format!(
                "rhema-seed-{}-{}.tar.gz",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.subsec_nanos())
                    .unwrap_or(0)
            ));
            let file = std::fs::File::create(&path).map_err(|err| {
                SandboxError::Failed(format!("cannot stage the seed tarball: {err}"))
            })?;
            let mut writer = std::io::BufWriter::new(file);
            let mut decoder = base64::read::DecoderReader::new(tar_gz_base64.as_bytes(), &engine);
            std::io::copy(&mut decoder, &mut writer).map_err(|err| {
                SandboxError::Failed(format!("cannot stage the seed tarball: {err}"))
            })?;
            let _ = name;
            Ok((StageGuard(path), name.clone()))
        }
        WorkspaceSeed::GitClone(_) => Err(SandboxError::Failed(
            "a git seed carries no tarball".to_owned(),
        )),
    }
}
