//! Attachments, stored outside the database as files named by the BLAKE3 hash of their
//! bytes (docs/architecture/event-log.md#attachments).

use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;

use hame_proto::conversation::Attachment;

/// The attachment files under one folder.
#[derive(Debug, Clone)]
pub struct Blobs {
    dir: PathBuf,
}

impl Blobs {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Stores `bytes` and returns their reference. The file is written under a temporary
    /// name, synced and renamed into place, so a file under its hash is always complete;
    /// content already stored isn't written again.
    pub fn put(
        &self,
        bytes: &[u8],
        media_type: &str,
        dimensions: Option<(u32, u32)>,
    ) -> std::io::Result<Attachment> {
        let hash = blake3::hash(bytes).to_hex().to_string();
        let path = self.path(&hash);

        if !path.exists() {
            let dir = path.parent().expect("blob paths have a parent folder");
            std::fs::create_dir_all(dir)?;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            file.write_all(bytes)?;
            file.as_file().sync_all()?;
            file.persist(&path).map_err(|e| e.error)?;
        }

        Ok(Attachment {
            hash,
            media_type: media_type.to_string(),
            size: bytes.len() as u64,
            dimensions,
        })
    }

    /// The stored bytes for `hash`, or `None` if nothing is stored under it. Anything but a
    /// well-formed hash is `None`, so a hash from a client can't name another file.
    pub fn get(&self, hash: &str) -> std::io::Result<Option<Vec<u8>>> {
        if !well_formed(hash) {
            return Ok(None);
        }

        match std::fs::read(self.path(hash)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Whether anything is stored under `hash`.
    pub fn contains(&self, hash: &str) -> bool {
        well_formed(hash) && self.path(hash).exists()
    }

    /// Deletes every file whose hash isn't in `referenced`, and returns how many. Run while
    /// nothing is writing: a file is written before the event that refers to it.
    pub fn sweep(&self, referenced: &HashSet<String>) -> std::io::Result<usize> {
        let mut removed = 0;
        let shards = match std::fs::read_dir(&self.dir) {
            Ok(shards) => shards,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e),
        };

        for shard in shards {
            let shard = shard?;
            let prefix = shard.file_name().to_string_lossy().into_owned();
            for file in std::fs::read_dir(shard.path())? {
                let file = file?;
                let hash = format!("{prefix}{}", file.file_name().to_string_lossy());
                if !referenced.contains(&hash) {
                    std::fs::remove_file(file.path())?;
                    removed += 1;
                }
            }
        }

        Ok(removed)
    }

    /// `blobs/3f/a2c1…`: the first two hex digits shard the folder.
    fn path(&self, hash: &str) -> PathBuf {
        self.dir.join(&hash[..2]).join(&hash[2..])
    }
}

/// Whether `hash` is a lowercase hex BLAKE3 hash, the only names blob files have.
fn well_formed(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
