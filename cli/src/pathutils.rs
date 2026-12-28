//! Helpers for files and their paths.

use std::fs::File;
use std::path::{Component, Path, PathBuf};

/// Resolve the `.` and `..` in `path` by its text alone.
///
/// The filesystem is not asked, so a `..` behind a symlink leads to the folder
/// that holds the link. A `..` with nothing before it is dropped.
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Open the regular file at `path` for reading.
///
/// # Returns
///
/// `None` for anything else, such as a folder or a pipe, and for a file that
/// cannot be opened.
pub fn open_regular(path: &Path) -> Option<File> {
    // Asked before the open too: opening a device can set something off.
    if !path.metadata().ok()?.is_file() {
        return None;
    }
    let mut options = File::options();
    options.read(true);
    // The file may have been swapped since. A FIFO would make the open wait
    // for a writer.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}
