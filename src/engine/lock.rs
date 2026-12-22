//! One engine for each database. The engine holds a lock file next to the
//! database, with its process ID and port. The operating system releases the
//! lock when the process ends, also after a crash.

use std::fs::{File, OpenOptions};
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};

/// Who holds the lock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Holder {
    pub process: u32,
    /// 0 while there is no dashboard, for example during `palinex scan`.
    pub port: u16,
}

pub struct EngineLock {
    file: File,
}

fn lock_path(database: &Path) -> PathBuf {
    database.with_extension("lock")
}

/// Other processes can read the file, but only one can open it for writing.
#[cfg(windows)]
fn open(path: &Path) -> Option<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .ok()
}

#[cfg(not(windows))]
fn open(path: &Path) -> Option<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

impl EngineLock {
    /// `None` when another process holds the lock.
    pub fn take(database: &Path) -> Option<Self> {
        let mut lock = Self {
            file: open(&lock_path(database))?,
        };
        lock.set_port(0);
        Some(lock)
    }

    pub fn set_port(&mut self, port: u16) {
        let text = format!("{} {port}\n", std::process::id());
        let _ = self.file.rewind();
        let _ = self.file.set_len(0);
        let _ = self.file.write_all(text.as_bytes());
        let _ = self.file.flush();
    }
}

/// The process that holds the lock of a database, if there is one.
pub fn holder(database: &Path) -> Option<Holder> {
    let path = lock_path(database);
    if !path.is_file() || open(&path).is_some() {
        return None;
    }
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let mut words = text.split_whitespace();
    let process = words.next().and_then(|w| w.parse().ok()).unwrap_or(0);
    let port = words.next().and_then(|w| w.parse().ok()).unwrap_or(0);
    Some(Holder { process, port })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_holder_at_a_time() {
        let database = std::env::temp_dir().join(format!("palinex_lock_{}.db", std::process::id()));
        assert_eq!(holder(&database), None);
        let mut lock = EngineLock::take(&database).unwrap();
        assert!(EngineLock::take(&database).is_none());
        lock.set_port(8473);
        let process = std::process::id();
        let port = 8473;
        assert_eq!(holder(&database), Some(Holder { process, port }));
        drop(lock);
        assert_eq!(holder(&database), None);
        assert!(EngineLock::take(&database).is_some());
        let _ = std::fs::remove_file(lock_path(&database));
    }
}
