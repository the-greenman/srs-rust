//! Filesystem seam for [`crate::store::FileStore`] (ADR-038).
//!
//! A [`Vfs`] speaks **repo-relative, forward-slash** paths. `DiskVfs` resolves
//! them against a root directory on the real filesystem (the CLI path);
//! `MemVfs` serves them from an in-memory `BTreeMap` (the WASM/tree-session
//! path). One `FileStore` implementation runs over either, which is what makes
//! the in-memory file tree the primary operational model: untouched entries in
//! a `MemVfs` are never rewritten, so a tree session round-trips byte-identically.
//!
//! Error contract: read/metadata failures wrap a `std::io::Error` whose
//! `ErrorKind::NotFound` is preserved, so `RepositoryError::is_not_found()`
//! (and the relations-filename fallback built on it) behaves identically for
//! both backends.

use crate::error::RepositoryError;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The repository marker directory. Single source for the literal — referenced
/// by `FileStore::repository_exists`/`initialize_repository` and `tree_session`.
pub(crate) const SRS_MARKER_DIR: &str = ".srs";

/// Directory of the derived, non-authoritative cache (ADR-056). Disk only.
pub(crate) const SRS_CACHE_DIR: &str = ".srs/cache";

/// Path of the default orientation file inside the marker directory.
pub(crate) const SRS_MARKER_README_PATH: &str = ".srs/README.md";

/// The default "About SRS" orientation text (srs-rust#1066). Non-normative:
/// it points at the authoritative sources and never is one (RFC-038 [R5]).
pub(crate) const SRS_MARKER_README: &str = include_str!("marker_readme.md");

/// A direct child of a directory, as returned by [`Vfs::list_dir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VfsEntry {
    pub name: String,
    pub is_dir: bool,
}

/// Result of [`Vfs::check_dir_within_root`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirCheck {
    /// Directory exists and resolves inside the root.
    Ok,
    /// Path does not resolve to an existing directory.
    Missing,
    /// Path resolves outside the repository root.
    OutsideRoot,
}

/// Cheap identity of a file on disk (size + modification time), the key the
/// derived catalog cache (ADR-056) validates a cached classification against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub size: u64,
    pub mtime_ns: u128,
}

/// Minimal filesystem surface consumed by `FileStore`.
///
/// All paths are repo-relative with forward slashes. Implementations own path
/// resolution and must keep `ErrorKind::NotFound` observable through
/// `RepositoryError::is_not_found()`.
pub trait Vfs: std::fmt::Debug {
    fn read_to_string(&self, rel: &str) -> Result<String, RepositoryError>;
    fn read_bytes(&self, rel: &str) -> Result<Vec<u8>, RepositoryError>;
    /// Plain write — parent directories must already exist (callers that need
    /// them call [`Vfs::create_dir_all`] first, mirroring pre-Vfs `FileStore`).
    fn write(&self, rel: &str, bytes: &[u8]) -> Result<(), RepositoryError>;
    /// Idempotent delete: removing a missing path is `Ok(())`. A file is removed; a
    /// directory is removed only when it is empty (never recursively).
    fn remove(&self, rel: &str) -> Result<(), RepositoryError>;
    fn exists(&self, rel: &str) -> bool;
    fn is_dir(&self, rel: &str) -> bool;
    fn is_file(&self, rel: &str) -> bool;
    /// True when any component of `rel` (below the root) is a symbolic link.
    /// Memory-backed trees have none (RFC-045 [R6]).
    fn has_symlink_component(&self, _rel: &str) -> bool {
        false
    }
    fn byte_len(&self, rel: &str) -> Result<u64, RepositoryError>;
    /// Direct children of `rel`. A missing directory yields an empty list.
    fn list_dir(&self, rel: &str) -> Result<Vec<VfsEntry>, RepositoryError>;
    /// All file paths under `rel` (repo-relative, forward-slash), recursively.
    /// `""` lists the whole tree. A missing directory yields an empty list.
    fn list_recursive(&self, rel: &str) -> Vec<String>;
    fn create_dir_all(&self, rel: &str) -> Result<(), RepositoryError>;
    /// Escape check for directory references (sub-package roots): does `rel`
    /// name an existing directory that resolves inside the root?
    fn check_dir_within_root(&self, rel: &str) -> Result<DirCheck, RepositoryError>;
    /// `Some(map)` for memory-backed implementations: a snapshot of every file.
    /// The Mem/Disk discriminator used by `tree_session::export_tree` and the
    /// archive pack branch (ADR-038/038) — no `Any` downcasting.
    fn as_mem_snapshot(&self) -> Option<BTreeMap<String, Vec<u8>>>;

    /// Size and mtime of a file, for the derived catalog cache (ADR-056).
    /// `None` (the default) means this backend has no stable file identity and
    /// must not be cached: memory-backed trees and WASM.
    fn stamp(&self, _rel: &str) -> Option<FileStamp> {
        None
    }

    /// Read a derived-cache file by name. Disk-only (ADR-056); the default has
    /// no cache.
    fn cache_read(&self, _name: &str) -> Option<Vec<u8>> {
        None
    }

    /// Best-effort write of a derived-cache file by name. A failure is
    /// swallowed: a cache that cannot be written is simply absent next time.
    fn cache_write(&self, _name: &str, _bytes: &[u8]) {}
}

/// Lexically normalize a repo-relative path; `None` if it escapes the root.
///
/// The shared definition of "inside the repository" for every path that
/// arrives from outside the process — `.srsj` `data` keys, `.srs` archive entry
/// names, a fetched git tree. A path is contained when it is relative and every
/// `..` it contains is matched by a preceding segment.
pub(crate) fn normalize_relative(rel: &str) -> Option<String> {
    // Absolute, or a Windows drive prefix (`C:...`) — which `Path::join` would
    // treat as absolute and escape the root with. A `:` anywhere else is an
    // ordinary filename character (`meeting 10:00.md`) and stays legal.
    if rel.starts_with('/') || rel.starts_with('\\') || has_drive_prefix(rel) {
        return None;
    }
    // Split on both separators: the tree's contract is forward slashes, but
    // `Path::join` honours `\` on Windows, so `..\evil` must not slip past.
    let mut parts: Vec<&str> = Vec::new();
    for seg in rel.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

/// A leading `X:` — which `Path::join` treats as drive-relative on Windows and
/// escapes the root with, whether or not a separator follows.
///
/// Deliberately over-broad by exactly two characters: a POSIX file literally
/// named `A:notes.md` **at the repository root** is refused, and because
/// containment is checked over the whole entry set before anything is written,
/// one such file refuses the entire snapshot rather than being skipped. That is
/// the trade — this is a containment boundary, and a false accept is worse than
/// a false reject. A colon anywhere else in a path (`meeting 10:00.md`, or any
/// file below the root) is unaffected.
fn has_drive_prefix(rel: &str) -> bool {
    let mut chars = rel.chars();
    matches!((chars.next(), chars.next()), (Some(c), Some(':')) if c.is_ascii_alphabetic())
}

/// Reject any tree path that would escape the repository root.
///
/// Untrusted carriers name their own paths, so a hostile `.srsj` key or archive
/// entry (`../../etc/passwd`, `/etc/passwd`) must be refused **at ingestion** —
/// before it reaches a store that will one day materialise onto a real
/// filesystem. Returns the **normalized** path, so a merely untidy spelling
/// another tool produced (`./manifest.json`, `a//b.json`) is accepted and
/// canonicalised rather than refused — only an escape is refused. A literal
/// backslash is normalised to a separator: the tree's separator is the forward
/// slash and `Path::join` reads `\` as one on Windows, so such a name has no
/// other unambiguous spelling here. Ordinary filename characters that only
/// *look* dangerous (`meeting 10:00.md`) stay legal.
pub(crate) fn ensure_contained(rel: &str) -> Result<String, RepositoryError> {
    normalize_relative(rel)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| RepositoryError::InvalidSnapshotData {
            message: format!(
                "path '{rel}' does not resolve inside the repository root — \
                 a snapshot must not name a path outside the tree it describes"
            ),
        })
}

/// Join a repo-relative prefix and a child path with a forward slash.
pub(crate) fn vfs_join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

// ---------------------------------------------------------------------------
// DiskVfs
// ---------------------------------------------------------------------------

/// Real-filesystem backend: resolves repo-relative paths against `root`.
#[derive(Debug, Clone)]
pub struct DiskVfs {
    root: PathBuf,
}

/// Distinguishes temp files of concurrent writes within one process.
static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Write `bytes` to `path` so a crash leaves the old file or the new one,
/// never a truncated one (ADR-058). The temp name does not end in `.json`, so
/// a leftover from a crash is never read as an instance.
fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // A read-only target stays refused, as it was with a plain write: a rename
    // would otherwise replace it silently.
    if std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly()) {
        return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
    }
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.tmp-{}-{seq}", std::process::id()));
    let result = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        // Keep the mode of the file being replaced.
        if let Ok(meta) = std::fs::metadata(path) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return result;
    }
    // Best effort: persist the rename itself.
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

impl DiskVfs {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn abs(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn io_err(path: PathBuf, source: std::io::Error) -> RepositoryError {
        RepositoryError::Io { path, source }
    }
}

impl Vfs for DiskVfs {
    fn read_to_string(&self, rel: &str) -> Result<String, RepositoryError> {
        let path = self.abs(rel);
        std::fs::read_to_string(&path).map_err(|source| Self::io_err(path, source))
    }

    fn read_bytes(&self, rel: &str) -> Result<Vec<u8>, RepositoryError> {
        let path = self.abs(rel);
        std::fs::read(&path).map_err(|source| Self::io_err(path, source))
    }

    fn write(&self, rel: &str, bytes: &[u8]) -> Result<(), RepositoryError> {
        // ADR-058: crash-safe single-file write. The target is either its old
        // content or the new, never truncated: temp file in the same
        // directory, fsync, rename over the target.
        let path = self.abs(rel);
        atomic_write(&path, bytes).map_err(|source| Self::io_err(path, source))
    }

    fn remove(&self, rel: &str) -> Result<(), RepositoryError> {
        let path = self.abs(rel);
        if path.is_dir() {
            // Empty directories go; a populated one stays, as in `MemVfs` (never recursive).
            if std::fs::read_dir(&path).is_ok_and(|mut d| d.next().is_none()) {
                std::fs::remove_dir(&path).map_err(|source| Self::io_err(path, source))?;
            }
        } else if path.exists() {
            std::fs::remove_file(&path).map_err(|source| Self::io_err(path, source))?;
        }
        Ok(())
    }

    fn exists(&self, rel: &str) -> bool {
        self.abs(rel).exists()
    }

    fn is_dir(&self, rel: &str) -> bool {
        self.abs(rel).is_dir()
    }

    fn is_file(&self, rel: &str) -> bool {
        self.abs(rel).is_file()
    }

    fn has_symlink_component(&self, rel: &str) -> bool {
        let mut cur = self.root.clone();
        for seg in rel.split('/').filter(|s| !s.is_empty()) {
            cur.push(seg);
            if std::fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink()) {
                return true;
            }
        }
        false
    }

    fn byte_len(&self, rel: &str) -> Result<u64, RepositoryError> {
        let path = self.abs(rel);
        std::fs::metadata(&path)
            .map(|m| m.len())
            .map_err(|source| Self::io_err(path, source))
    }

    fn list_dir(&self, rel: &str) -> Result<Vec<VfsEntry>, RepositoryError> {
        let dir = self.abs(rel);
        if !dir.exists() {
            return Ok(vec![]);
        }
        let mut entries = Vec::new();
        let read = std::fs::read_dir(&dir).map_err(|source| Self::io_err(dir.clone(), source))?;
        for entry in read {
            let entry = entry.map_err(|source| Self::io_err(dir.clone(), source))?;
            entries.push(VfsEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                is_dir: entry.path().is_dir(),
            });
        }
        Ok(entries)
    }

    fn list_recursive(&self, rel: &str) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, result: &mut Vec<String>) {
            let entries = match std::fs::read_dir(dir) {
                Ok(e) => e,
                Err(_) => return,
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    // The derived cache (ADR-056) is not part of the tree.
                    if path == root.join(SRS_CACHE_DIR) {
                        continue;
                    }
                    walk(root, &path, result);
                } else {
                    let relative = path
                        .strip_prefix(root)
                        .unwrap_or(&path)
                        .to_string_lossy()
                        .replace('\\', "/");
                    result.push(relative);
                }
            }
        }
        let mut result = Vec::new();
        walk(&self.root, &self.abs(rel), &mut result);
        result
    }

    fn create_dir_all(&self, rel: &str) -> Result<(), RepositoryError> {
        let path = self.abs(rel);
        std::fs::create_dir_all(&path).map_err(|source| Self::io_err(path, source))
    }

    fn check_dir_within_root(&self, rel: &str) -> Result<DirCheck, RepositoryError> {
        let root_canonical = self
            .root
            .canonicalize()
            .map_err(|source| Self::io_err(self.root.clone(), source))?;
        let candidate = self.abs(rel);
        let candidate_canonical = match candidate.canonicalize() {
            Ok(p) => p,
            Err(_) => return Ok(DirCheck::Missing),
        };
        if !candidate_canonical.starts_with(&root_canonical) {
            return Ok(DirCheck::OutsideRoot);
        }
        if !candidate_canonical.is_dir() {
            return Ok(DirCheck::Missing);
        }
        Ok(DirCheck::Ok)
    }

    fn stamp(&self, rel: &str) -> Option<FileStamp> {
        let meta = std::fs::metadata(self.abs(rel)).ok()?;
        let mtime_ns = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos();
        Some(FileStamp {
            size: meta.len(),
            mtime_ns,
        })
    }

    fn cache_read(&self, name: &str) -> Option<Vec<u8>> {
        std::fs::read(self.abs(SRS_CACHE_DIR).join(name)).ok()
    }

    fn cache_write(&self, name: &str, bytes: &[u8]) {
        // Only inside an initialised repository: the cache never creates the
        // marker directory itself.
        if !self.abs(SRS_MARKER_DIR).is_dir() {
            return;
        }
        let dir = self.abs(SRS_CACHE_DIR);
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let ignore = dir.join(".gitignore");
        if !ignore.exists() {
            let _ = std::fs::write(&ignore, "*\n");
        }
        // Write then rename so a concurrent reader never sees a torn file.
        let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, dir.join(name)).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    fn as_mem_snapshot(&self) -> Option<BTreeMap<String, Vec<u8>>> {
        None
    }
}

// ---------------------------------------------------------------------------
// MemVfs
// ---------------------------------------------------------------------------

/// In-memory backend: a `BTreeMap` of file paths plus an explicit-directory
/// set (for directories that exist without containing files, e.g. `.srs/`).
/// `BTreeMap` keeps iteration deterministic (ADR-017 reasoning). Interior
/// mutability via `RefCell` follows the `FileStore` precedent — single-threaded
/// use only (CLI and WASM are both single-threaded).
#[derive(Debug, Default)]
pub struct MemVfs {
    files: RefCell<BTreeMap<String, Vec<u8>>>,
    dirs: RefCell<BTreeSet<String>>,
}

impl MemVfs {
    pub fn new() -> Self {
        Self::default()
    }

    /// Build from an existing path→bytes map (tree session open).
    pub fn from_map(files: BTreeMap<String, Vec<u8>>) -> Self {
        Self {
            files: RefCell::new(files),
            dirs: RefCell::new(BTreeSet::new()),
        }
    }

    fn not_found(rel: &str) -> RepositoryError {
        RepositoryError::Io {
            path: PathBuf::from(rel),
            source: std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("no such file in memory tree: {rel}"),
            ),
        }
    }

    /// Lexically normalize `rel`; `None` if it escapes the root via `..`.
    fn normalize(rel: &str) -> Option<String> {
        normalize_relative(rel)
    }
}

impl Vfs for MemVfs {
    fn read_to_string(&self, rel: &str) -> Result<String, RepositoryError> {
        let bytes = self.read_bytes(rel)?;
        String::from_utf8(bytes).map_err(|e| RepositoryError::Io {
            path: PathBuf::from(rel),
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, e),
        })
    }

    fn read_bytes(&self, rel: &str) -> Result<Vec<u8>, RepositoryError> {
        self.files
            .borrow()
            .get(rel)
            .cloned()
            .ok_or_else(|| Self::not_found(rel))
    }

    fn write(&self, rel: &str, bytes: &[u8]) -> Result<(), RepositoryError> {
        self.files
            .borrow_mut()
            .insert(rel.to_string(), bytes.to_vec());
        Ok(())
    }

    fn remove(&self, rel: &str) -> Result<(), RepositoryError> {
        if self.files.borrow_mut().remove(rel).is_none() {
            // Not a file: an empty explicit directory goes, a populated one stays.
            let prefix = format!("{rel}/");
            let populated = self.files.borrow().keys().any(|k| k.starts_with(&prefix))
                || self.dirs.borrow().iter().any(|d| d.starts_with(&prefix));
            if !populated {
                self.dirs.borrow_mut().remove(rel);
            }
        }
        Ok(())
    }

    fn exists(&self, rel: &str) -> bool {
        self.is_file(rel) || self.is_dir(rel)
    }

    fn is_dir(&self, rel: &str) -> bool {
        if rel.is_empty() {
            return true;
        }
        if self.dirs.borrow().contains(rel) {
            return true;
        }
        let prefix = format!("{rel}/");
        self.files
            .borrow()
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(k, _)| k.starts_with(&prefix))
            || self
                .dirs
                .borrow()
                .range(prefix.clone()..)
                .next()
                .is_some_and(|k| k.starts_with(&prefix))
    }

    fn is_file(&self, rel: &str) -> bool {
        self.files.borrow().contains_key(rel)
    }

    fn byte_len(&self, rel: &str) -> Result<u64, RepositoryError> {
        self.files
            .borrow()
            .get(rel)
            .map(|b| b.len() as u64)
            .ok_or_else(|| Self::not_found(rel))
    }

    fn list_dir(&self, rel: &str) -> Result<Vec<VfsEntry>, RepositoryError> {
        let prefix = if rel.is_empty() {
            String::new()
        } else {
            format!("{rel}/")
        };
        let mut names: BTreeMap<String, bool> = BTreeMap::new();
        for key in self.files.borrow().keys() {
            if let Some(rest) = key.strip_prefix(&prefix) {
                if rest.is_empty() {
                    continue;
                }
                match rest.split_once('/') {
                    Some((first, _)) => {
                        names.insert(first.to_string(), true);
                    }
                    None => {
                        names.insert(rest.to_string(), false);
                    }
                }
            }
        }
        for dir in self.dirs.borrow().iter() {
            if let Some(rest) = dir.strip_prefix(&prefix) {
                if rest.is_empty() {
                    continue;
                }
                let first = rest.split('/').next().unwrap_or(rest);
                names.insert(first.to_string(), true);
            }
        }
        Ok(names
            .into_iter()
            .map(|(name, is_dir)| VfsEntry { name, is_dir })
            .collect())
    }

    fn list_recursive(&self, rel: &str) -> Vec<String> {
        if rel.is_empty() {
            return self.files.borrow().keys().cloned().collect();
        }
        let prefix = format!("{rel}/");
        self.files
            .borrow()
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect()
    }

    fn create_dir_all(&self, rel: &str) -> Result<(), RepositoryError> {
        if rel.is_empty() {
            return Ok(());
        }
        let mut dirs = self.dirs.borrow_mut();
        let mut acc = String::new();
        for seg in rel.split('/').filter(|s| !s.is_empty()) {
            if acc.is_empty() {
                acc = seg.to_string();
            } else {
                acc = format!("{acc}/{seg}");
            }
            dirs.insert(acc.clone());
        }
        Ok(())
    }

    fn check_dir_within_root(&self, rel: &str) -> Result<DirCheck, RepositoryError> {
        match Self::normalize(rel) {
            None => Ok(DirCheck::OutsideRoot),
            Some(normalized) => {
                if self.is_dir(&normalized) {
                    Ok(DirCheck::Ok)
                } else {
                    Ok(DirCheck::Missing)
                }
            }
        }
    }

    fn as_mem_snapshot(&self) -> Option<BTreeMap<String, Vec<u8>>> {
        Some(self.files.borrow().clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem_vfs_roundtrip() {
        let vfs = MemVfs::new();
        assert!(!vfs.exists("a/b.json"));
        vfs.write("a/b.json", b"{}").unwrap();
        assert!(vfs.exists("a/b.json"));
        assert!(vfs.is_file("a/b.json"));
        assert!(vfs.is_dir("a"));
        assert_eq!(vfs.read_to_string("a/b.json").unwrap(), "{}");
        assert_eq!(vfs.byte_len("a/b.json").unwrap(), 2);
        vfs.remove("a/b.json").unwrap();
        assert!(!vfs.exists("a/b.json"));
        // Idempotent remove
        vfs.remove("a/b.json").unwrap();
    }

    /// srs-rust#1468: `remove` takes an empty directory, leaves a populated one, and is
    /// idempotent, the same on both backends.
    #[test]
    fn remove_takes_empty_directories_only() {
        let tmp = tempfile::tempdir().unwrap();
        let disk = DiskVfs::new(tmp.path());
        let mem = MemVfs::new();
        for vfs in [&disk as &dyn Vfs, &mem as &dyn Vfs] {
            vfs.create_dir_all("d/e").unwrap();
            vfs.write("d/e/f.json", b"{}").unwrap();
            vfs.remove("d/e").unwrap();
            assert!(vfs.is_dir("d/e"), "populated directory stays");
            vfs.remove("d/e/f.json").unwrap();
            vfs.remove("d/e").unwrap();
            assert!(!vfs.exists("d/e"), "empty directory goes");
            assert!(vfs.is_dir("d"));
            vfs.remove("d").unwrap();
            vfs.remove("d").unwrap();
            assert!(!vfs.exists("d"));
        }
    }

    #[test]
    fn mem_vfs_not_found_kind() {
        let vfs = MemVfs::new();
        let err = vfs.read_to_string("missing.json").unwrap_err();
        assert!(err.is_not_found(), "expected is_not_found(), got {err:?}");
        let err = vfs.read_bytes("missing.bin").unwrap_err();
        assert!(err.is_not_found());
        let err = vfs.byte_len("missing.bin").unwrap_err();
        assert!(err.is_not_found());
    }

    #[test]
    fn mem_vfs_list_dir_and_recursive() {
        let vfs = MemVfs::new();
        vfs.write("records/tier-2/a.json", b"1").unwrap();
        vfs.write("records/tier-2/b.json", b"2").unwrap();
        vfs.write("records/notes/n.json", b"3").unwrap();
        vfs.write("manifest.json", b"4").unwrap();
        vfs.create_dir_all(".srs").unwrap();

        let root = vfs.list_dir("").unwrap();
        let names: Vec<(String, bool)> = root.into_iter().map(|e| (e.name, e.is_dir)).collect();
        assert_eq!(
            names,
            vec![
                (".srs".to_string(), true),
                ("manifest.json".to_string(), false),
                ("records".to_string(), true),
            ]
        );

        let tier2 = vfs.list_dir("records/tier-2").unwrap();
        assert_eq!(tier2.len(), 2);
        assert!(tier2.iter().all(|e| !e.is_dir));

        let mut all = vfs.list_recursive("records");
        all.sort();
        assert_eq!(
            all,
            vec![
                "records/notes/n.json".to_string(),
                "records/tier-2/a.json".to_string(),
                "records/tier-2/b.json".to_string(),
            ]
        );
        assert_eq!(vfs.list_recursive("").len(), 4);
        assert!(vfs.list_recursive("missing").is_empty());
        assert!(vfs.list_dir("missing").unwrap().is_empty());
    }

    #[test]
    fn mem_vfs_escape_rejected() {
        let vfs = MemVfs::new();
        vfs.write("package/package.json", b"{}").unwrap();
        assert_eq!(
            vfs.check_dir_within_root("../outside").unwrap(),
            DirCheck::OutsideRoot
        );
        assert_eq!(
            vfs.check_dir_within_root("package/../../escape").unwrap(),
            DirCheck::OutsideRoot
        );
        assert_eq!(vfs.check_dir_within_root("package").unwrap(), DirCheck::Ok);
        assert_eq!(
            vfs.check_dir_within_root("nope").unwrap(),
            DirCheck::Missing
        );
    }

    #[test]
    fn disk_vfs_escape_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(root.join("package")).unwrap();
        std::fs::create_dir_all(tmp.path().join("outside")).unwrap();
        let vfs = DiskVfs::new(&root);
        assert_eq!(
            vfs.check_dir_within_root("../outside").unwrap(),
            DirCheck::OutsideRoot
        );
        assert_eq!(vfs.check_dir_within_root("package").unwrap(), DirCheck::Ok);
        assert_eq!(
            vfs.check_dir_within_root("missing").unwrap(),
            DirCheck::Missing
        );
    }

    #[test]
    fn as_mem_snapshot_discriminates() {
        let mem = MemVfs::new();
        mem.write("manifest.json", b"{}").unwrap();
        let snap = mem.as_mem_snapshot().expect("MemVfs snapshots");
        assert_eq!(snap.len(), 1);

        let tmp = tempfile::tempdir().unwrap();
        let disk = DiskVfs::new(tmp.path());
        assert!(disk.as_mem_snapshot().is_none());
    }

    #[test]
    fn disk_write_replaces_atomically_and_leaves_no_temp() {
        let tmp = tempfile::tempdir().unwrap();
        let disk = DiskVfs::new(tmp.path());
        disk.write("a.json", b"old").unwrap();
        disk.write("a.json", b"new content").unwrap();
        assert_eq!(disk.read_bytes("a.json").unwrap(), b"new content");
        let names: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["a.json".to_string()]);
    }

    #[test]
    fn disk_write_failure_keeps_old_content_and_leaves_no_temp() {
        let tmp = tempfile::tempdir().unwrap();
        let disk = DiskVfs::new(tmp.path());
        disk.write("a.json", b"old").unwrap();
        // The target is a directory: the rename fails after the temp is written.
        std::fs::create_dir(tmp.path().join("d.json")).unwrap();
        assert!(disk.write("d.json", b"new").is_err());
        assert_eq!(disk.read_bytes("a.json").unwrap(), b"old");
        let stray: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp-"))
            .collect();
        assert!(stray.is_empty(), "stray temp files: {stray:?}");
    }

    #[test]
    fn disk_write_ignores_stale_truncated_temp_file() {
        // A crash mid-write leaves only a hidden temp; the target stays whole
        // and the next write succeeds with no manual cleanup.
        let tmp = tempfile::tempdir().unwrap();
        let disk = DiskVfs::new(tmp.path());
        disk.write("m.json", b"{\"ok\":1}").unwrap();
        std::fs::write(tmp.path().join(".m.json.tmp-1-0"), b"{\"tru").unwrap();
        assert_eq!(disk.read_bytes("m.json").unwrap(), b"{\"ok\":1}");
        disk.write("m.json", b"{\"ok\":2}").unwrap();
        assert_eq!(disk.read_bytes("m.json").unwrap(), b"{\"ok\":2}");
    }
}
