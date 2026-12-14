//! The directory-backed blob store: an image's bytes beside the session
//! file that names them.
//!
//! A session file keeps a [`BlobRef`](rhema_core::BlobRef) per stored
//! image; the bytes live in `<stem>.blobs/`, one file per image, named
//! by the blake3 digest of its contents. Content addressing makes a
//! write idempotent (the same screenshot staged twice is one file) and
//! makes the name itself the integrity check: a file that does not hash
//! to its name is corruption.
//!
//! The bytes are raw, not base64: the file is the screenshot, a quarter
//! smaller on disk than its JSON form, and readable by anything that
//! opens images.

use std::fs;
#[cfg(unix)]
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rhema_core::ImageMediaType;
use rhema_core::blob::{BlobError, BlobId, BlobStore};

/// Names the temp files of one process; two threads storing the same
/// image never collide on a name.
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Where a session's blobs live: `<stem>.blobs` beside `<stem>.json`,
/// so `--save /tmp/x.json` keeps its pixels in `/tmp/x.blobs/`.
pub fn blob_dir_for(session_path: &Path) -> PathBuf {
    session_path.with_extension("blobs")
}

/// A [`BlobStore`] over one directory of raw image bytes.
#[derive(Debug, Clone)]
pub struct DirBlobs {
    dir: PathBuf,
}

impl DirBlobs {
    /// The store at `dir`; the directory is created on the first write,
    /// so a session without images leaves no empty sibling behind.
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The store a session file's images live in.
    pub fn for_session(session_path: &Path) -> Self {
        Self::at(blob_dir_for(session_path))
    }

    /// The directory this store writes.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file an id is stored in.
    pub fn path_for(&self, id: &BlobId) -> PathBuf {
        self.dir.join(id.as_str())
    }

    /// Makes the directory durable, so the names written into it survive
    /// a crash. Called before the session file's rename: the commit point
    /// must not name a blob the filesystem forgot. Platforms that refuse
    /// a directory handle take the no-op: Windows cannot open a directory
    /// as a file at all (it answers access denied), and there the rename
    /// is all the durability there is.
    pub fn sync_dir(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            match File::open(&self.dir) {
                Ok(dir) => dir.sync_all(),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = &self.dir;
            Ok(())
        }
    }

    fn ensure_dir(&self) -> Result<(), BlobError> {
        rhema_config::privacy::private_dir(&self.dir)
            .map_err(|err| BlobError::Unreadable(format!("{}: {err}", self.dir.display())))
    }
}

impl BlobStore for DirBlobs {
    fn read(&self, id: &BlobId, len: u64) -> Result<Arc<[u8]>, BlobError> {
        let path = self.path_for(id);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(BlobError::Missing(id.as_str().to_owned()));
            }
            Err(err) => {
                return Err(BlobError::Unreadable(format!("{}: {err}", path.display())));
            }
        };
        if bytes.len() as u64 != len {
            return Err(BlobError::Unreadable(format!(
                "{}: {} bytes on disk, {} in the message",
                path.display(),
                bytes.len(),
                len
            )));
        }
        Ok(Arc::from(bytes.into_boxed_slice()))
    }

    fn contains(&self, id: &BlobId, len: u64) -> bool {
        fs::metadata(self.path_for(id))
            .map(|meta| meta.is_file() && meta.len() == len)
            .unwrap_or(false)
    }

    fn put(&self, bytes: &[u8], _media_type: ImageMediaType) -> Result<(BlobId, u64), BlobError> {
        let id = BlobId::new(blake3::hash(bytes).to_hex().to_string())
            .map_err(|err| BlobError::Unreadable(err.to_string()))?;
        let path = self.path_for(&id);
        if path.exists() {
            return Ok((id, bytes.len() as u64));
        }
        self.ensure_dir()?;
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp = self
            .dir
            .join(format!(".{}.{}.{seq}.tmp", id.as_str(), std::process::id()));
        let io_error =
            |source: io::Error| BlobError::Unreadable(format!("{}: {source}", temp.display()));
        let mut file = rhema_config::privacy::private_create(&temp).map_err(io_error)?;
        if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
            let _ = fs::remove_file(&temp);
            return Err(io_error(err));
        }
        drop(file);
        if let Err(err) = fs::rename(&temp, &path) {
            let _ = fs::remove_file(&temp);
            return Err(BlobError::Unreadable(format!("{}: {err}", path.display())));
        }
        Ok((id, bytes.len() as u64))
    }
}

/// Forwards to a store and counts the images that left a message, so a
/// caller can tell a file that still carries its base64 from one that
/// is already compacted.
pub(crate) struct Counting {
    inner: Arc<dyn BlobStore>,
    puts: AtomicU64,
}

impl Counting {
    pub(crate) fn new(inner: Arc<dyn BlobStore>) -> Self {
        Self {
            inner,
            puts: AtomicU64::new(0),
        }
    }

    /// Whether anything was written: the parse moved images out.
    pub(crate) fn wrote(&self) -> bool {
        self.puts.load(Ordering::Relaxed) > 0
    }
}

impl BlobStore for Counting {
    fn read(&self, id: &BlobId, len: u64) -> Result<Arc<[u8]>, BlobError> {
        self.inner.read(id, len)
    }

    fn contains(&self, id: &BlobId, len: u64) -> bool {
        self.inner.contains(id, len)
    }

    fn put(&self, bytes: &[u8], media: ImageMediaType) -> Result<(BlobId, u64), BlobError> {
        self.puts.fetch_add(1, Ordering::Relaxed);
        self.inner.put(bytes, media)
    }
}

/// The blob store of a session file, for installing around a parse or a
/// write.
pub(crate) fn store_for(session_path: &Path) -> Arc<dyn BlobStore> {
    Arc::new(DirBlobs::for_session(session_path))
}
