//! Cache entry layout and metadata.
//!
//! Every entry is two files in a two-character shard directory under the cache root:
//! `<root>/3a/<file-key>.<ext>` (the downloaded bytes, untouched) and
//! `<root>/3a/<file-key>.json` (the metadata). The JSON file is written last and is what makes
//! an entry valid, so an interrupted download can never look like a complete one.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Metadata format version; entries with another version are discarded.
pub const FORMAT_VERSION: u32 = 1;
const META_SUFFIX: &str = "json";

/// File name stem for a source key: the hex SHA-256 of the key. Providers can use any
/// characters in their keys and the resulting name is always safe for the file system.
pub fn file_key(source_key: &str) -> String {
    hex::encode(Sha256::digest(source_key.as_bytes()))
}

/// Current time in milliseconds since the Unix epoch (0 if the clock is before 1970).
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Reduce a provider's container hint to lower-case letters and digits (`m4a`, `webm`).
pub fn sanitize_extension(extension: &str) -> String {
    let cleaned: String = extension
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>()
        .to_ascii_lowercase();
    if cleaned.is_empty() {
        "bin".to_string()
    } else {
        cleaned
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryMeta {
    pub version: u32,
    /// Provider identity of the track, e.g. `youtube:dQw4w9WgXcQ:itag140`.
    pub source_key: String,
    pub provider: String,
    pub title: Option<String>,
    pub extension: String,
    pub bytes: u64,
    /// SHA-256 of the data file in hex, computed while downloading.
    pub sha256: String,
    pub created: u64,
    pub last_access: u64,
}

/// The two files of one entry.
#[derive(Debug, Clone, PartialEq)]
pub struct EntryPaths {
    pub dir: PathBuf,
    pub data: PathBuf,
    pub meta: PathBuf,
}

impl EntryPaths {
    pub fn new(root: &Path, key: &str, extension: &str) -> Self {
        let dir = root.join(&key[..2.min(key.len())]);
        Self {
            dir: dir.clone(),
            data: dir.join(format!("{key}.{extension}")),
            meta: dir.join(format!("{key}.{META_SUFFIX}")),
        }
    }

    /// Data and metadata paths for a metadata file found while scanning.
    pub fn from_meta_path(meta: &Path, extension: &str) -> Option<Self> {
        let dir = meta.parent()?.to_path_buf();
        let key = meta.file_stem()?.to_str()?;
        Some(Self {
            data: dir.join(format!("{key}.{extension}")),
            meta: meta.to_path_buf(),
            dir,
        })
    }

    pub fn remove(&self) {
        let _ = std::fs::remove_file(&self.data);
        let _ = std::fs::remove_file(&self.meta);
    }
}

pub fn read_meta(path: &Path) -> Option<EntryMeta> {
    let text = std::fs::read_to_string(path).ok()?;
    let meta: EntryMeta = serde_json::from_str(&text).ok()?;
    (meta.version == FORMAT_VERSION
        && !meta.source_key.is_empty()
        && meta.extension.chars().all(|c| c.is_ascii_alphanumeric())
        && !meta.extension.is_empty())
    .then_some(meta)
}

/// Write the metadata next to the data file, replacing any previous version atomically.
pub fn write_meta(paths: &EntryPaths, meta: &EntryMeta) -> std::io::Result<()> {
    std::fs::create_dir_all(&paths.dir)?;
    let text = serde_json::to_vec_pretty(meta)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = paths.meta.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    replace_file(&tmp, &paths.meta)
}

/// Rename `from` onto `to`, replacing an existing file.
pub fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists || to.exists() => {
            // Windows refuses to rename onto an existing file.
            std::fs::remove_file(to)?;
            std::fs::rename(from, to)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_key_is_a_stable_hex_digest() {
        assert_eq!(file_key("youtube:dQw4w9WgXcQ:itag140").len(), 64);
        assert_eq!(file_key("a"), file_key("a"));
        assert_ne!(file_key("a"), file_key("b"));
        assert!(file_key("track/with:odd chars")
            .chars()
            .all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn extension_is_reduced_to_letters_and_digits() {
        assert_eq!(sanitize_extension("M4A"), "m4a");
        assert_eq!(sanitize_extension("../../etc/passwd"), "etcpassw");
        assert_eq!(sanitize_extension(""), "bin");
    }

    #[test]
    fn entry_paths_share_a_shard() {
        let paths = EntryPaths::new(Path::new("/cache"), "abcdef12", "webm");
        assert_eq!(paths.dir, Path::new("/cache/ab"));
        assert_eq!(paths.data, Path::new("/cache/ab/abcdef12.webm"));
        assert_eq!(paths.meta, Path::new("/cache/ab/abcdef12.json"));
        let again = EntryPaths::from_meta_path(&paths.meta, "webm").unwrap();
        assert_eq!(again, paths);
    }
}
