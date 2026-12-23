//! Model download support.
//!
//! Downloads the fine-tuned T5 model from the Rhema distribution channel
//! to the local cache directory. Requires the `download` feature.
//!
//! The channel follows the same pattern as the rhema binary installer:
//! a manifest at a well-known URL names the current model's tarball URL
//! and its SHA256. The client fetches the manifest, downloads the
//! tarball, verifies the checksum, then extracts. This lets the model
//! be updated independently of the binary — a new manifest points at a
//! new tarball without a release.

use std::path::PathBuf;

use crate::Error;

/// Base URL of the Rhema distribution channel.
///
/// Overridable via `RHEMA_DIST_BASE` for mirrors, tests, or airgapped
/// caches — the same convention the shell installer uses.
pub const DIST_BASE: &str = "https://get.rhema.rs";

/// Path to the model manifest on the distribution channel.
pub const MANIFEST_PATH: &str = "models/manifest.json";

/// Returns the model cache directory.
pub fn model_cache_dir() -> PathBuf {
    crate::generator::default_model_dir()
}

/// Returns the distribution base URL, honoring `RHEMA_DIST_BASE`.
fn dist_base() -> String {
    std::env::var("RHEMA_DIST_BASE").unwrap_or_else(|_| DIST_BASE.to_owned())
}

/// Downloads and extracts the model to the cache directory.
///
/// No-op if the model already exists. Returns the path to the model directory.
pub fn ensure_model() -> Result<PathBuf, Error> {
    let dir = model_cache_dir();

    // Already downloaded?
    if dir.join("model.safetensors").exists()
        && dir.join("tokenizer.json").exists()
        && dir.join("config.json").exists()
    {
        return Ok(dir);
    }

    download_model(&dir)?;
    Ok(dir)
}

#[cfg(feature = "download")]
fn download_model(dir: &std::path::Path) -> Result<(), Error> {
    use sha2::Digest;

    std::fs::create_dir_all(dir).map_err(|e| Error::Download(format!("create dir: {e}")))?;

    let base = dist_base();
    let manifest_url = format!("{base}/{MANIFEST_PATH}");

    eprintln!("rhema: fetching title model manifest from {manifest_url}");

    // Fetch the manifest: {"url": "...", "sha256": "..."}
    let manifest_body = reqwest::blocking::get(&manifest_url)
        .map_err(|e| Error::Download(format!("fetch manifest: {e}")))?
        .text()
        .map_err(|e| Error::Download(format!("read manifest: {e}")))?;

    let manifest: serde_json::Value = serde_json::from_str(&manifest_body)
        .map_err(|e| Error::Download(format!("parse manifest: {e}")))?;

    let url = manifest
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::Download("manifest carries no url".into()))?;

    let expected_sha = manifest
        .get("sha256")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::Download("manifest carries no sha256".into()))?;

    // The manifest's url may be channel-relative or absolute.
    let url = if url.starts_with("http://") || url.starts_with("https://") {
        url.to_owned()
    } else {
        format!("{base}/{url}")
    };

    eprintln!("rhema: downloading title model from {url}");

    let response =
        reqwest::blocking::get(&url).map_err(|e| Error::Download(format!("fetch: {e}")))?;

    if !response.status().is_success() {
        return Err(Error::Download(format!("HTTP {}", response.status())));
    }

    let bytes = response
        .bytes()
        .map_err(|e| Error::Download(format!("read body: {e}")))?;

    // Verify the checksum before extracting anything.
    let actual_sha = format!("{:x}", sha2::Sha256::digest(&bytes));
    if actual_sha != expected_sha {
        return Err(Error::Download(format!(
            "checksum mismatch: expected {expected_sha}, got {actual_sha}"
        )));
    }

    eprintln!(
        "rhema: downloaded {} bytes, checksum ok, extracting...",
        bytes.len()
    );

    // Extract tar.gz
    let tar = flate2::read::GzDecoder::new(&bytes[..]);
    let mut archive = tar::Archive::new(tar);

    archive
        .unpack(dir)
        .map_err(|e| Error::Download(format!("extract: {e}")))?;

    eprintln!("rhema: model installed to {}", dir.display());
    Ok(())
}

#[cfg(not(feature = "download"))]
fn download_model(_dir: &std::path::Path) -> Result<(), Error> {
    Err(Error::ModelNotFound(
        "download feature not enabled; rebuild with --features download".into(),
    ))
}
