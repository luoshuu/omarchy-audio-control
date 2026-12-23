//! Shared locking and atomic JSON storage. Lock names remain compatible with
//! the Bluetooth companion and the legacy helpers during migration.
use crate::protocol::{Failure, OptExt, ResExt, Result, fail};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) fn io_fail<T>(kind: io::ErrorKind, message: &'static str) -> io::Result<T> {
    Err(io::Error::new(kind, message))
}

pub fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

pub async fn blocking<T: Send + 'static>(
    err: &'static str,
    is_unknown: bool,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|_| {
        if is_unknown {
            Failure::unknown(err)
        } else {
            Failure::new("internal_error", err)
        }
    })?
}

pub(crate) fn open_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
}

pub struct FileLock {
    _file: File,
}
pub struct MutationLocks {
    _legacy: FileLock,
    _current: FileLock,
}

fn same_private_regular(meta: &fs::Metadata, linked: &fs::Metadata, uid: u32) -> bool {
    meta.is_file()
        && meta.uid() == uid
        && meta.nlink() == 1
        && !linked.file_type().is_symlink()
        && (linked.ino(), linked.dev()) == (meta.ino(), meta.dev())
}

impl FileLock {
    pub async fn mutation() -> Result<MutationLocks> {
        let legacy = Self::runtime(format!("omarchy-audio-mutation-{}.lock", euid())).await?;
        let current = Self::runtime("omarchy-audio-mutation.lock".into()).await?;
        Ok(MutationLocks {
            _legacy: legacy,
            _current: current,
        })
    }
    pub async fn settings() -> Result<Self> {
        Self::runtime("omarchy-audio-settings.lock".into()).await
    }
    async fn runtime(name: String) -> Result<Self> {
        let path = runtime_directory()?.join(name);
        blocking("Could not acquire audio lock", false, move || {
            Self::acquire(&path)
        })
        .await
    }
    pub fn acquire(path: &Path) -> Result<Self> {
        let path = resolve_parent(path)?;
        let parent = path
            .parent()
            .or_fail("unsafe_path", "Lock needs a parent directory")?;
        let uid = euid();
        let dir = fs::symlink_metadata(parent)?;
        if !dir.is_dir()
            || (dir.mode() & 0o022 != 0 && !(dir.uid() == 0 && dir.mode() & 0o1000 != 0))
        {
            return fail("unsafe_path", "Lock directory is writable by other users");
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let file = open_private_file(&path)?;
            if !same_private_regular(&file.metadata()?, &fs::symlink_metadata(&path)?, uid) {
                return fail("unsafe_path", "Lock is not a private regular file");
            }
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            // SAFETY: file owns this valid descriptor throughout flock.
            while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::WouldBlock {
                    return Err(err.into());
                }
                if Instant::now() >= deadline {
                    return fail("busy", "Audio configuration is busy");
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let post = file.metadata()?;
            if fs::symlink_metadata(&path).is_ok_and(|l| same_private_regular(&post, &l, uid)) {
                return Ok(Self { _file: file });
            }
            if Instant::now() >= deadline {
                return fail("busy", "Audio configuration is busy");
            }
        }
    }
}

pub(crate) fn private_directory(path: &Path, forbidden: u32) -> io::Result<bool> {
    let meta = fs::symlink_metadata(path)?;
    Ok(meta.is_dir() && meta.uid() == euid() && meta.mode() & forbidden == 0)
}
pub(crate) fn xdg_runtime() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
}

pub fn runtime_directory() -> Result<PathBuf> {
    let runtime = std::env::var_os("AUDIO_CONTROL_PRIVATE_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(xdg_runtime)
        .filter(|p| !p.as_os_str().is_empty())
        .or_fail("unsafe_path", "Private audio runtime is unavailable")?;
    if !private_directory(&runtime, 0o022)? || !runtime.is_absolute() {
        return fail("unsafe_path", "Audio runtime is not private");
    }
    Ok(runtime)
}

pub fn resolve_parent(path: &Path) -> Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .or_fail("unsafe_path", "Path needs a parent directory")?;
    let name = path
        .file_name()
        .or_fail("unsafe_path", "Path needs a file name")?;
    Ok(fs::canonicalize(parent)?.join(name))
}

pub enum JsonFile {
    Missing,
    Empty,
    Value(Value),
}

pub fn read_json_file(path: &Path, limit: usize) -> Result<JsonFile> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(JsonFile::Missing),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != euid() {
        return fail(
            "invalid_store",
            "Audio configuration is not a private regular file",
        );
    }
    if meta.len() > limit as u64 {
        return fail("invalid_store", "Audio configuration is too large");
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return fail("invalid_store", "Audio configuration is too large");
    }
    if bytes.is_empty() {
        return Ok(JsonFile::Empty);
    }
    let value: Value = serde_json::from_slice(&bytes).map_fail(
        "invalid_store",
        "Audio configuration contains invalid JSON; refusing to overwrite it",
    )?;
    if !value.is_object() {
        return fail("invalid_store", "Audio configuration must be an object");
    }
    if value.get("version").is_some_and(|v| v != 1) {
        return fail(
            "unsupported_schema",
            "Audio configuration uses an unsupported version; refusing to overwrite it",
        );
    }
    Ok(JsonFile::Value(value))
}

pub fn read_json(path: &Path, limit: usize) -> Result<Option<Value>> {
    Ok(match read_json_file(path, limit)? {
        JsonFile::Missing | JsonFile::Empty => None,
        JsonFile::Value(v) => Some(v),
    })
}

pub fn write_json(path: &Path, value: &Value, limit: usize) -> Result<()> {
    let mut data = serde_json::to_vec(value)
        .map_fail("invalid_store", "Could not encode audio configuration")?;
    data.push(b'\n');
    if data.len() > limit {
        return fail("invalid_store", "Audio configuration is too large");
    }
    let parent = path
        .parent()
        .or_fail("unsafe_path", "Configuration needs a parent directory")?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temp.write_all(&data)?;
    temp.as_file().sync_all()?;
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file() || m.file_type().is_symlink()) {
        return fail("unsafe_path", "Configuration path was replaced");
    }
    temp.persist(path).map_err(|e| Failure::from(e.error))?;
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(parent)
        .and_then(|dir| dir.sync_all())
        .map_unknown("Configuration was saved but directory durability could not be confirmed")
}

pub fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn linked_directories_do_not_allow_unsafe_lock_files() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("real");
        fs::create_dir(&target).unwrap();
        let link = directory.path().join("linked");
        symlink(&target, &link).unwrap();
        let lock = link.join("lock");
        let other = target.join("other");
        symlink(&other, &lock).unwrap();
        assert!(FileLock::acquire(&lock).is_err());
        assert!(!other.exists());
        fs::remove_file(&lock).unwrap();
        fs::write(&other, b"untouched").unwrap();
        fs::hard_link(&other, &lock).unwrap();
        assert!(FileLock::acquire(&lock).is_err());
        assert_eq!(fs::read(&other).unwrap(), b"untouched");
        fs::remove_file(&lock).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&lock)
                .status()
                .unwrap()
                .success()
        );
        assert!(FileLock::acquire(&lock).is_err());
    }
}
