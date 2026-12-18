use crate::error::MtdError;
use fs2::FileExt;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

/// Application data root (logs, lock registry, and desktop settings live under
/// sibling directories). `MTD_DATA_DIR` makes the root injectable for tests
/// and portable installs.
pub fn data_root() -> PathBuf {
    if let Ok(value) = std::env::var("MTD_DATA_DIR") {
        if !value.trim().is_empty() {
            return PathBuf::from(value);
        }
    }
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("MultithreadDownload")
}

fn normalized_target_key(final_path: &Path) -> String {
    let absolute = if final_path.is_absolute() {
        final_path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(final_path)
    };
    let mut absolute = absolute;
    if let (Some(parent), Some(name)) = (absolute.parent(), absolute.file_name()) {
        if let Ok(canonical_parent) = fs::canonicalize(parent) {
            absolute = canonical_parent.join(name);
        }
    }
    let text = absolute.to_string_lossy();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text.into_owned()
    }
}

fn lock_registry_path(final_path: &Path, root: &Path) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(normalized_target_key(final_path).as_bytes());
    let digest = hex::encode(hasher.finalize());
    root.join(if cfg!(windows) { "locks-win" } else { "locks" }).join(format!("{digest}.lock"))
}

/// Exclusive local-machine lock for a target. Ownership is the live OS file
/// lock, never a PID written in JSON. Releasing the handle releases the lock;
/// the registry file itself is intentionally retained so unlinking cannot
/// create two lockable inodes for the same target.
#[derive(Debug)]
pub struct TargetLock {
    file: File,
}

impl TargetLock {
    pub fn acquire(final_path: &Path) -> Result<Self, MtdError> {
        Self::acquire_in(final_path, &data_root())
    }

    pub fn acquire_in(final_path: &Path, root: &Path) -> Result<Self, MtdError> {
        let path = lock_registry_path(final_path, root);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| MtdError::io("create lock directory", error))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| MtdError::io("open target lock", error))?;
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => Ok(Self { file }),
            Err(error) if lock_is_held(&error) => Err(MtdError::hinted(
                "locked",
                format!("another process is already downloading {}", final_path.display()),
                "wait for that download to finish or pause it; --no-lock bypasses this safety check",
            )),
            Err(error) => Err(MtdError::io("acquire target lock", error)),
        }
    }

    pub fn release(self) {
        let _ = FileExt::unlock(&self.file);
    }
}

fn lock_is_held(error: &std::io::Error) -> bool {
    // Windows LockFileEx reports ERROR_LOCK_VIOLATION (33); Unix file locks
    // report WouldBlock. Treat both as contention, never as a disk failure.
    error.kind() == std::io::ErrorKind::WouldBlock
        || (cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33)))
}

impl Drop for TargetLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_holder_is_rejected_until_first_releases() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("dir").join("file.bin");
        let first = TargetLock::acquire_in(&target, root.path()).unwrap();
        let second = TargetLock::acquire_in(&target, root.path()).unwrap_err();
        assert_eq!(second.code, "locked");
        first.release();
        let third = TargetLock::acquire_in(&target, root.path()).unwrap();
        third.release();
    }
}
