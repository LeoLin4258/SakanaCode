//! The image on the system clipboard: read as a PNG, then kept with the
//! session when its message is sent.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use anyhow::{Context, Result};
use sakanacode_core::attachments;
use sakanacode_core::protocol::Attachment;
use sakanacode_core::transcript::new_session_id;

const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

// JavaScript for `osascript`: write the clipboard's image to stdout as a PNG,
// or nothing when it holds none. A file copied in Finder carries its icon as
// picture data, and the icon is not the image, so a file counts as none.
const SCRIPT: &str = include_str!("clipboard_image.js");

/// One PNG image, held in memory. A clone shares the bytes.
#[derive(Clone, PartialEq)]
pub struct Png(Arc<[u8]>);

impl Png {
    /// Take `bytes` as a PNG image.
    ///
    /// # Errors
    ///
    /// When they do not start as a PNG does, or are over [`MAX_IMAGE_BYTES`].
    /// The error is a notice for the user.
    pub fn new(bytes: Vec<u8>) -> Result<Self, String> {
        if !bytes.starts_with(PNG_SIGNATURE) {
            return Err("The clipboard did not give a PNG image".to_owned());
        }
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(format!(
                "The image on the clipboard is larger than {} MiB",
                MAX_IMAGE_BYTES / (1024 * 1024)
            ));
        }
        Ok(Self(bytes.into()))
    }
}

// By hand: a derived one would print every byte.
impl fmt::Debug for Png {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Png({} bytes)", self.0.len())
    }
}

/// The image on the system clipboard, or `None` when it holds none. The error
/// is a notice for the user.
pub(super) fn read() -> Result<Option<Png>, String> {
    if !cfg!(target_os = "macos") {
        return Err("Pasting an image works on macOS only for now".to_owned());
    }
    Command::new("osascript")
        .args(["-l", "JavaScript", "-e", SCRIPT])
        .output()
        .map_err(|e| format!("Could not read the clipboard: osascript: {e}"))
        .and_then(image_in)
}

/// The image in what [`SCRIPT`] put out.
fn image_in(output: Output) -> Result<Option<Png>, String> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(match stderr.trim() {
            "" => format!(
                "Could not read the clipboard: osascript exited with {}",
                output.status
            ),
            reason => format!("Could not read the clipboard: osascript: {reason}"),
        });
    }
    if output.stdout.is_empty() {
        return Ok(None);
    }
    Png::new(output.stdout).map(Some)
}

/// Keep `images` with the session, named `image-1.png`, `image-2.png`
/// and so on in their order. What it writes to the folder `temp` on the way
/// is gone when it returns.
pub(super) fn keep(
    images: &[Png],
    temp: &Path,
    cwd: &Path,
    session_id: &str,
) -> Result<Vec<Attachment>> {
    if images.is_empty() {
        return Ok(Vec::new());
    }
    // `attachments::keep` takes files, and these images are none yet.
    let dir = PrivateDir::create_new(temp.join(format!("sakana-clipboard-{}", new_session_id())))?;
    let mut files = Vec::new();
    for (i, image) in images.iter().enumerate() {
        let path = dir.0.join(format!("image-{}.png", i + 1));
        std::fs::write(&path, &image.0).with_context(|| format!("write {}", path.display()))?;
        let file = attachments::inspect(&path)?;
        // `core` types a file by its content, and an animated PNG is another
        // type to it, one it does not take from a tool either
        // (`tools::media::validate`). Once sent, a session keeps its images.
        // Counted along the message, as the sent text numbers its markers.
        // The draft numbers them in the order they were pasted.
        anyhow::ensure!(
            file.mime == "image/png",
            "image {} of {} in the message is {}, not image/png",
            i + 1,
            images.len(),
            file.mime
        );
        files.push(file);
    }
    attachments::keep(cwd, session_id, files)
}

/// A folder only this user can open, removed with its content on drop.
#[derive(Debug)]
struct PrivateDir(PathBuf);

impl PrivateDir {
    /// Create the folder at `path`, where nothing may exist yet.
    fn create_new(path: PathBuf) -> Result<Self> {
        create_private_dir(&path).with_context(|| format!("create {}", path.display()))?;
        Ok(Self(path))
    }
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    // The temporary folder is already the user's own there.
    std::fs::create_dir(path)
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            log::warn!("could not remove {}: {e}", self.0.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::app::test_support::png;
    use super::*;

    #[test]
    fn only_a_png_within_the_limit_is_taken() {
        let of_len = |len: usize| {
            let mut bytes = PNG_SIGNATURE.to_vec();
            bytes.resize(len, 0);
            bytes
        };
        assert!(Png::new(of_len(MAX_IMAGE_BYTES)).is_ok());
        assert!(Png::new(of_len(MAX_IMAGE_BYTES + 1)).is_err());
        for bytes in [b"".as_slice(), b"\x89PNG", b"\xff\xd8\xff\xe0", b"GIF89a"] {
            assert!(Png::new(bytes.to_vec()).is_err(), "{bytes:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn what_the_reader_puts_out_is_an_image_none_or_an_error() {
        let read = |script: &str| {
            let output = Command::new("sh").args(["-c", script]).output();
            image_in(output.unwrap())
        };
        assert_eq!(
            read(r"printf '\211PNG\r\n\032\nshot'"),
            Ok(Some(png("shot")))
        );
        assert_eq!(read("true"), Ok(None));
        assert!(read("echo text").is_err());
        assert_eq!(
            read("echo ' no display ' >&2; exit 1"),
            Err("Could not read the clipboard: osascript: no display".to_owned())
        );
        let silent = read("exit 3").unwrap_err();
        assert!(
            silent.contains("osascript exited") && silent.contains('3'),
            "{silent}"
        );
    }

    fn entries(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn keeping_images_leaves_no_temporary_file() {
        let temp = tempfile::tempdir().unwrap();
        let images = [png("a"), png("b")];

        let ws = tempfile::tempdir().unwrap();
        let kept = keep(&images, temp.path(), ws.path(), "s").unwrap();
        let names: Vec<&str> = kept.iter().map(|file| file.name.as_str()).collect();
        assert_eq!(names, ["image-1.png", "image-2.png"]);
        assert_eq!(entries(temp.path()), 0);

        let ws = tempfile::tempdir().unwrap();
        std::fs::write(ws.path().join(".sakana"), "").unwrap();
        assert!(keep(&images, temp.path(), ws.path(), "s").is_err());
        assert_eq!(entries(temp.path()), 0);
    }

    #[test]
    fn an_animated_png_is_not_kept() {
        let temp = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let mut animated = PNG_SIGNATURE.to_vec();
        animated.resize(37, 0);
        animated.extend_from_slice(b"acTL");
        let animated = Png::new(animated).unwrap();

        let refused = keep(&[png("a"), animated], temp.path(), ws.path(), "s").unwrap_err();
        assert_eq!(
            refused.to_string(),
            "image 2 of 2 in the message is image/apng, not image/png"
        );
        assert_eq!(entries(temp.path()), 0);
        assert!(!ws.path().join(".sakana").exists());
    }

    #[test]
    fn only_images_need_the_temporary_folder() {
        let ws = tempfile::tempdir().unwrap();
        let missing = ws.path().join("missing");
        assert!(keep(&[png("a")], &missing, ws.path(), "s").is_err());
        assert_eq!(keep(&[], &missing, ws.path(), "s").unwrap(), []);
    }

    #[cfg(unix)]
    #[test]
    fn a_private_dir_is_new_and_closed_to_others() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("dir");
        let dir = PrivateDir::create_new(path.clone()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);

        assert!(PrivateDir::create_new(path.clone()).is_err());
        assert!(path.exists(), "the folder that was there first stays");
        drop(dir);
        assert!(!path.exists());
    }
}
