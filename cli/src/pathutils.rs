//! Helpers for file paths.

use std::path::{Component, Path, PathBuf};

/// Resolve the `.` and `..` in `path` by its text alone.
///
/// The filesystem is not asked, so a `..` behind a symlink leads to the folder
/// that holds the link.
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
