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
// The start of the chunk every PNG begins with: 13 bytes of `IHDR`.
const PNG_HEADER: &[u8] = b"\0\0\0\x0dIHDR";

// JavaScript for `osascript`: write the clipboard's image to stdout as a PNG,
// or nothing when it holds none. A file copied in Finder carries its icon as
// picture data, and the icon is not the image, so a file counts as none.
const SCRIPT: &str = include_str!("clipboard_image.js");

/// One still PNG image, held in memory. A clone shares the bytes.
#[derive(Clone, PartialEq)]
pub struct Png(Arc<[u8]>);

impl Png {
    /// Take `bytes` as a PNG image.
    ///
    /// # Errors
    ///
    /// When they are no PNG, are over [`MAX_IMAGE_BYTES`], or are an animated
    /// PNG. The error is a notice for the user.
    pub fn new(bytes: Vec<u8>) -> Result<Self, String> {
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(format!(
                "The image on the clipboard is larger than {} MiB",
                MAX_IMAGE_BYTES / (1024 * 1024)
            ));
        }
        let chunks = bytes
            .strip_prefix(PNG_SIGNATURE)
            .filter(|chunks| chunks.starts_with(PNG_HEADER))
            .ok_or("The clipboard did not give a PNG image")?;
        // `core` names a file's type from its content and sends an animated
        // PNG under a type of its own, which it does not take from a tool
        // either (`tools::media::validate`). A session keeps what it was sent.
        if is_animated(chunks) {
            return Err(
                "The image on the clipboard is an animated PNG, which cannot be sent".to_owned(),
            );
        }
        Ok(Self(bytes.into()))
    }
}

/// Whether the chunks of a PNG hold an animation: an `acTL` chunk ahead of the
/// image data.
fn is_animated(mut chunks: &[u8]) -> bool {
    // A chunk is the length of its data, its type, the data, and a checksum.
    while let Some((head, rest)) = chunks.split_first_chunk::<8>() {
        match &head[4..] {
            b"acTL" => return true,
            b"IDAT" => return false,
            _ => {}
        }
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let Some(next) = rest.get(len.saturating_add(4)..) else {
            return false;
        };
        chunks = next;
    }
    false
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
        files.push(attachments::inspect(&path)?);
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
    // No mode to set there: the folder takes the access rules of the one it
    // is made in.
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
    fn only_a_still_png_within_the_limit_is_taken() {
        let header = [PNG_SIGNATURE, PNG_HEADER, &[0; 17]].concat();
        let of_len = |len: usize| {
            let mut bytes = header.clone();
            bytes.resize(len, 0);
            bytes
        };
        assert!(Png::new(of_len(MAX_IMAGE_BYTES)).is_ok());
        assert!(Png::new(of_len(MAX_IMAGE_BYTES + 1)).is_err());
        for bytes in [
            b"".as_slice(),
            b"\x89PNG",
            PNG_SIGNATURE,
            b"\xff\xd8\xff\xe0",
            b"GIF89a",
        ] {
            assert!(Png::new(bytes.to_vec()).is_err(), "{bytes:?}");
        }

        let chunk = |kind: &[u8; 4], data: &[u8]| {
            let len = (data.len() as u32).to_be_bytes();
            [len.as_slice(), kind, data, &[0; 4]].concat()
        };
        let still = [
            header.clone(),
            chunk(b"pHYs", &[0; 9]),
            chunk(b"IDAT", b"acTL"),
        ]
        .concat();
        assert!(Png::new(still).is_ok());
        let animated = [header, chunk(b"pHYs", &[0; 9]), chunk(b"acTL", &[0; 8])].concat();
        assert_eq!(
            Png::new(animated),
            Err("The image on the clipboard is an animated PNG, which cannot be sent".to_owned())
        );
    }

    #[cfg(unix)]
    #[test]
    fn what_the_reader_puts_out_is_an_image_none_or_an_error() {
        let read = |script: &str| {
            let output = Command::new("sh").args(["-c", script]).output();
            image_in(output.unwrap())
        };
        let header = format!(
            r"\211PNG\r\n\032\n\000\000\000\015IHDR{}",
            r"\000".repeat(17)
        );
        assert_eq!(
            read(&format!("printf '{header}shot'")),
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
