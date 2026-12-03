//! The sidecar file: one entry per record id, keyed by the model that
//! produced the vectors, rebuilt from the records whenever it is lost.
//!
//! The format is little-endian and fixed width apart from ids and the
//! model key, so a truncated file fails to read instead of yielding
//! half a vector. Entries are written sorted by id, which makes two
//! runs over the same records produce the same bytes.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use rhema_embedding::ModelId;

const MAGIC: &[u8; 8] = b"RMEMIDX1";
const HASH_LEN: usize = 32;

/// One record's stored vector, and what it was made from.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    /// The record's `updated_at` when this vector was made.
    pub(crate) updated_at: u64,
    /// blake3 of [`crate::embed_text`] at that moment.
    pub(crate) hash: [u8; HASH_LEN],
    /// Unit-length vector, `ModelId::dim` long.
    pub(crate) vector: Vec<f32>,
}

/// The whole index: a path, the model it belongs to, and the entries.
#[derive(Debug)]
pub(crate) struct VectorIndex {
    path: PathBuf,
    key: String,
    dim: usize,
    entries: BTreeMap<String, Entry>,
}

impl VectorIndex {
    /// Opens the file for `id` under `dir`, or starts empty when it
    /// does not exist yet. A file whose header names another model is
    /// an error: it means a key collision or a hand-moved file, and
    /// reading it would mix vectors that cannot be compared.
    pub(crate) fn open(dir: &Path, id: &ModelId) -> Result<Self, io::Error> {
        fs::create_dir_all(dir)?;
        let key = id.key();
        let path = dir.join(format!("{key}.bin"));
        let entries = read(&path, &key, id.dim)?;
        Ok(Self {
            path,
            key,
            dim: id.dim,
            entries,
        })
    }

    pub(crate) fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.get(id)
    }

    pub(crate) fn contains(&self, id: &str) -> bool {
        self.entries.contains_key(id)
    }

    /// Records a vector against a record id.
    pub(crate) fn insert(&mut self, id: String, entry: Entry) {
        self.entries.insert(id, entry);
    }

    /// Refreshes the timestamp of an entry whose text did not change.
    pub(crate) fn touch(&mut self, id: &str, updated_at: u64) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.updated_at = updated_at;
        }
    }

    /// Drops entries whose record is gone. The raw set the store hands
    /// `observe` includes dead and expired records, so this only
    /// removes ids that no longer exist at all.
    pub(crate) fn retain(&mut self, seen: &HashSet<&str>) {
        self.entries.retain(|id, _| seen.contains(id.as_str()));
    }

    /// Writes the file through a temp sibling, `0600`, `sync_all`,
    /// rename. A failed write leaves the previous file intact.
    pub(crate) fn save(&self) -> io::Result<()> {
        let mut out =
            Vec::with_capacity(16 + self.key.len() + 16 + self.entries.len() * (16 + self.dim * 4));
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(self.dim as u32).to_le_bytes());
        write_str(&mut out, &self.key)?;
        out.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for (id, entry) in &self.entries {
            write_str(&mut out, id)?;
            out.extend_from_slice(&entry.updated_at.to_le_bytes());
            out.extend_from_slice(&entry.hash);
            for value in &entry.vector {
                out.extend_from_slice(&value.to_le_bytes());
            }
        }
        let tmp = self.path.with_extension("bin.tmp");
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        use std::io::Write;
        file.write_all(&out)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &self.path)?;
        if let Some(parent) = self.path.parent()
            && let Ok(dir) = fs::File::open(parent)
        {
            let _ = dir.sync_all();
        }
        Ok(())
    }
}

fn write_str(out: &mut Vec<u8>, value: &str) -> io::Result<()> {
    let bytes = value.as_bytes();
    let len = u32::try_from(bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "an index string is too long"))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn read(path: &Path, key: &str, dim: usize) -> io::Result<BTreeMap<String, Entry>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error),
    };
    let mut cursor = bytes.as_slice();
    let mut magic = [0u8; MAGIC.len()];
    cursor.read_exact(&mut magic)?;
    if &magic != MAGIC {
        return Err(invalid("the index header is not RMEMIDX1"));
    }
    let file_dim = read_u32(&mut cursor)? as usize;
    let file_key = read_str(&mut cursor)?;
    if file_dim != dim || file_key != key {
        return Err(invalid(
            "the index belongs to another model; delete it and warm again",
        ));
    }
    let count = read_u32(&mut cursor)? as usize;
    let mut entries = BTreeMap::new();
    for _ in 0..count {
        let id = read_str(&mut cursor)?;
        let updated_at = read_u64(&mut cursor)?;
        let mut hash = [0u8; HASH_LEN];
        cursor.read_exact(&mut hash)?;
        let mut vector = Vec::with_capacity(dim);
        for _ in 0..dim {
            let mut value = [0u8; 4];
            cursor.read_exact(&mut value)?;
            vector.push(f32::from_le_bytes(value));
        }
        entries.insert(
            id,
            Entry {
                updated_at,
                hash,
                vector,
            },
        );
    }
    if !cursor.is_empty() {
        return Err(invalid("the index has trailing bytes"));
    }
    Ok(entries)
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn read_u32(cursor: &mut &[u8]) -> io::Result<u32> {
    let mut bytes = [0u8; 4];
    cursor.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64(cursor: &mut &[u8]) -> io::Result<u64> {
    let mut bytes = [0u8; 8];
    cursor.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

fn read_str(cursor: &mut &[u8]) -> io::Result<String> {
    let len = read_u32(cursor)? as usize;
    let mut bytes = vec![0u8; len];
    cursor.read_exact(&mut bytes)?;
    String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "an index string is not UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> ModelId {
        ModelId::new("mock", "mock-hash", 3, "1")
    }

    #[test]
    fn entries_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let mut index = VectorIndex::open(dir.path(), &id()).unwrap();
        index.insert(
            "a".to_owned(),
            Entry {
                updated_at: 7,
                hash: [1; HASH_LEN],
                vector: vec![0.5, -0.5, 0.0],
            },
        );
        index.insert(
            "b".to_owned(),
            Entry {
                updated_at: 9,
                hash: [2; HASH_LEN],
                vector: vec![1.0, 0.0, 0.0],
            },
        );
        index.save().unwrap();

        let read_back = VectorIndex::open(dir.path(), &id()).unwrap();
        assert_eq!(read_back.get("a").unwrap().updated_at, 7);
        assert_eq!(read_back.get("b").unwrap().vector, vec![1.0, 0.0, 0.0]);
        assert_eq!(read_back.get("a").unwrap().hash, [1; HASH_LEN]);
    }

    #[test]
    fn another_model_key_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut index = VectorIndex::open(dir.path(), &id()).unwrap();
        index.insert(
            "a".to_owned(),
            Entry {
                updated_at: 1,
                hash: [0; HASH_LEN],
                vector: vec![1.0, 0.0, 0.0],
            },
        );
        index.save().unwrap();

        let other = ModelId::new("mock", "mock-hash", 3, "2");
        let empty = VectorIndex::open(dir.path(), &other).unwrap();
        assert!(empty.get("a").is_none(), "a new key is a new file");

        let path = dir.path().join(format!("{}.bin", id().key()));
        std::fs::rename(&path, dir.path().join(format!("{}.bin", other.key()))).unwrap();
        assert_eq!(
            VectorIndex::open(dir.path(), &other).err().unwrap().kind(),
            io::ErrorKind::InvalidData,
            "a file whose header names another model is refused"
        );
    }

    #[test]
    fn trailing_bytes_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut index = VectorIndex::open(dir.path(), &id()).unwrap();
        index.insert(
            "a".to_owned(),
            Entry {
                updated_at: 1,
                hash: [0; HASH_LEN],
                vector: vec![1.0, 0.0, 0.0],
            },
        );
        index.save().unwrap();
        let path = dir.path().join(format!("{}.bin", id().key()));
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend_from_slice(b"junk");
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(
            VectorIndex::open(dir.path(), &id()).err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
