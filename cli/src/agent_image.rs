//! Images that the agent can open.
//!
//! The model gets the path of an image as text, and opens the file with the
//! `read_image` tool. `core` drops what the tool read when the image breaks one
//! of its rules, and tells only the model. So an image is checked against the
//! same rules here, before the composer shows a marker for it.

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use sakanacode_core::tools::media::{self, Reject};

/// The longest image that is checked. A longer one is refused unread.
// It only keeps a huge file out of memory, and refuses no image that the agent
// can open. `core` keeps its own limit private, as
// `constants::tool::image::MAX_DECODED_BYTES`, and it is a fraction of this.
const MAX_CHECKED_BYTES: u64 = 32 * MIB;
const MIB: u64 = 1024 * 1024;

/// How much of a file [`type_of`] looks at.
const HEAD_BYTES: u64 = 12;

/// An image that the agent's `read_image` tool opens and the model gets to see.
#[derive(Clone)]
pub struct AgentImage {
    bytes: Vec<u8>,
    sha256: String,
    extension: &'static str,
}

impl fmt::Debug for AgentImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Not the bytes: there are millions, and what they show is private.
        f.debug_struct("AgentImage")
            .field("bytes", &self.bytes.len())
            .field("sha256", &self.sha256)
            .field("extension", &self.extension)
            .finish()
    }
}

impl AgentImage {
    /// Check that the agent can open the image `bytes`.
    ///
    /// # Errors
    ///
    /// Why it cannot, for a notice to the user.
    pub fn new(bytes: Vec<u8>) -> Result<Self, String> {
        let len = bytes.len() as u64;
        if len > MAX_CHECKED_BYTES {
            return Err(too_large(len));
        }
        let (mime, extension) = type_of(&bytes).ok_or("it is not a PNG, JPEG or WebP image")?;
        match media::validate(&format!("data:{mime};base64,{}", BASE64.encode(&bytes))) {
            Ok(valid) => Ok(Self {
                bytes,
                sha256: valid.meta.sha256,
                extension,
            }),
            Err(reject) => Err(match reject {
                Reject::TooLargeEncoded | Reject::TooLargeDecoded => too_large(len),
                Reject::TooManyPixels { width, height } => {
                    format!("{width}x{height} is too many pixels")
                }
                Reject::TooLargeDimensions { width, height } => {
                    format!("{width}x{height} pixels is too wide or too high")
                }
                Reject::Animated => "it is an animated PNG".to_owned(),
                Reject::Undecodable => "it is damaged".to_owned(),
                // The other rules hold for a URL that is built here. `core` may
                // add one.
                _ => "its read_image tool refuses it".to_owned(),
            }),
        }
    }

    /// Read the file at `path` and check that the agent can open the image in it.
    ///
    /// # Errors
    ///
    /// Why it cannot, for a notice to the user.
    pub fn read(path: &Path) -> Result<Self, String> {
        let file = open_regular(path).ok_or("it could not be read")?;
        let len = file.metadata().map_or(0, |meta| meta.len());
        if len > MAX_CHECKED_BYTES {
            return Err(too_large(len));
        }
        let mut bytes = Vec::new();
        // The file may have grown since.
        file.take(MAX_CHECKED_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("it could not be read: {e}"))?;
        Self::new(bytes)
    }

    /// The bytes of the image, as its file holds them.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The SHA-256 of the bytes, in lowercase hex.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// The file extension for the type of the image, without the dot.
    pub fn extension(&self) -> &'static str {
        self.extension
    }
}

/// Whether `path` is a file of a type that the agent's `read_image` tool opens.
///
/// The tool may still refuse the image, see [`AgentImage::read`].
pub fn is_image_file(path: &Path) -> bool {
    let mut head = Vec::new();
    let read = open_regular(path).map(|file| file.take(HEAD_BYTES).read_to_end(&mut head));
    matches!(read, Some(Ok(_))) && type_of(&head).is_some()
}

/// The MIME type and the file extension of the image that starts with `head`,
/// or `None` when the tool does not open its type.
fn type_of(head: &[u8]) -> Option<(&'static str, &'static str)> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("image/png", "png"))
    } else if head.starts_with(b"\xff\xd8\xff") {
        Some(("image/jpeg", "jpg"))
    } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
        Some(("image/webp", "webp"))
    } else {
        None
    }
}

/// The reason to refuse an image of `len` bytes for its size.
fn too_large(len: u64) -> String {
    format!("{:.1} MiB is too large", len as f64 / MIB as f64)
}

/// Open the regular file at `path`. `None` for anything else, and for a file
/// that cannot be opened.
fn open_regular(path: &Path) -> Option<File> {
    // Asked before the open too: opening a device can set something off.
    if !path.metadata().ok()?.is_file() {
        return None;
    }
    let mut options = File::options();
    options.read(true);
    // The file may have been swapped since. A FIFO would make the open wait
    // for a writer, and the UI with it.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

/// Images for tests across this crate.
#[cfg(test)]
pub(crate) mod fixture {
    use std::io::Write;

    use base64::engine::general_purpose::STANDARD as BASE64;
    use base64::Engine;

    /// A PNG of one pixel, with `tag` as its comment to tell it from others.
    pub(crate) fn png(tag: &str) -> Vec<u8> {
        png_with(1, 1, b"tEXt", format!("Comment\0{tag}").as_bytes())
    }

    /// A PNG of a few bytes that says it is `width` x `height` pixels large.
    pub(crate) fn png_sized(width: u32, height: u32) -> Vec<u8> {
        png_with(width, height, b"tEXt", b"Comment\0sized")
    }

    /// A PNG of one pixel that says it is an animation.
    pub(crate) fn animated_png() -> Vec<u8> {
        png_with(1, 1, b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0])
    }

    /// A JPEG of one pixel.
    pub(crate) fn jpeg() -> Vec<u8> {
        let base64 = concat!(
            "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAP////////////////////////////////////////////",
            "//////////////////////////////////////////wAALCAABAAEBAREA/8QAFAABAAAAAAAAAAAA",
            "AAAAAAAAAv/EABQQAQAAAAAAAAAAAAAAAAAAAAD/2gAIAQEAAD8AT//Z"
        );
        BASE64.decode(base64).unwrap()
    }

    /// A WebP of one pixel.
    pub(crate) fn webp() -> Vec<u8> {
        let base64 = "UklGRh4AAABXRUJQVlA4TBEAAAAvAAAAAAdQ5CIXuf+BiOh/AAA=";
        BASE64.decode(base64).unwrap()
    }

    /// A PNG with the data of one pixel, and `chunk` with `data` before it.
    fn png_with(width: u32, height: u32, chunk: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut pixel = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        // A row starts with its filter. Then red, green and blue.
        pixel.write_all(&[0, 255, 0, 0]).unwrap();
        let pixel = pixel.finish().unwrap();

        let mut header = [width.to_be_bytes(), height.to_be_bytes()].concat();
        // 8 bits a color, RGB, and the only values there are for the rest.
        header.extend([8, 2, 0, 0, 0]);

        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        for (kind, data) in [
            (b"IHDR", &*header),
            (chunk, data),
            (b"IDAT", &*pixel),
            (b"IEND", &[]),
        ] {
            let mut crc = flate2::Crc::new();
            crc.update(kind);
            crc.update(data);
            png.extend((data.len() as u32).to_be_bytes());
            png.extend(kind);
            png.extend(data);
            png.extend(crc.sum().to_be_bytes());
        }
        png
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reason that `bytes` are refused, from memory and from a file alike.
    fn refused(bytes: &[u8]) -> String {
        let why = AgentImage::new(bytes.to_vec()).expect_err("the image is taken");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image");
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(AgentImage::read(&path).unwrap_err(), why);
        why
    }

    #[test]
    fn an_image_of_each_type_is_taken_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        // The type is told by the content.
        let path = dir.path().join("image.txt");
        for (bytes, extension) in [
            (fixture::png("a"), "png"),
            (fixture::png_sized(2560, 1440), "png"),
            (fixture::jpeg(), "jpg"),
            (fixture::webp(), "webp"),
        ] {
            std::fs::write(&path, &bytes).unwrap();
            assert!(is_image_file(&path));
            let image = AgentImage::read(&path).unwrap();
            assert_eq!(image.bytes(), bytes);
            assert_eq!(image.extension(), extension);
        }
    }

    /// The numbers in the reason are what the user can act on.
    #[test]
    fn an_image_that_the_tool_refuses_is_refused_with_the_reason() {
        let mut large = fixture::png("a");
        large.resize(5 * MIB as usize, 0);
        for (bytes, why) in [
            // A whole screen of a 14 inch MacBook Pro.
            (
                fixture::png_sized(3024, 1964),
                "3024x1964 is too many pixels",
            ),
            (
                fixture::png_sized(20_000, 10),
                "20000x10 pixels is too wide or too high",
            ),
            (large, "5.0 MiB is too large"),
            (fixture::animated_png(), "it is an animated PNG"),
            (fixture::png("a")[..20].to_vec(), "it is damaged"),
            (b"GIF89a".to_vec(), "it is not a PNG, JPEG or WebP image"),
            (Vec::new(), "it is not a PNG, JPEG or WebP image"),
        ] {
            assert_eq!(refused(&bytes), why);
        }
    }

    #[test]
    fn a_huge_file_is_an_image_and_is_refused_for_its_length() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("huge.png");
        std::fs::write(&path, fixture::png("a")).unwrap();
        // A hole, so nothing of this size is on disk.
        let file = File::options().write(true).open(&path).unwrap();
        file.set_len(2048 * MIB).unwrap();
        assert!(is_image_file(&path));
        assert_eq!(
            AgentImage::read(&path).unwrap_err(),
            "2048.0 MiB is too large"
        );
    }

    #[test]
    fn a_file_of_another_type_is_no_image() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.png");
        for bytes in [
            &b""[..],
            b"just text",
            b"GIF89a",
            b"\x89PNG",
            b"RIFF",
            b"RIFF\x04\0\0\0WAVEfmt ",
        ] {
            std::fs::write(&path, bytes).unwrap();
            assert!(!is_image_file(&path), "{bytes:?}");
        }
        assert!(!is_image_file(dir.path()));
        assert!(!is_image_file(&dir.path().join("missing.png")));
        #[cfg(unix)]
        assert!(!is_image_file(Path::new("/dev/zero")));
    }

    /// A pipe that nobody writes to would hold an open for good.
    #[cfg(unix)]
    #[test]
    fn a_pipe_is_not_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("pipe.png");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        assert!(!is_image_file(&pipe));
        assert!(AgentImage::read(&pipe).is_err());
    }

    #[test]
    fn the_debug_form_tells_the_length_and_not_the_bytes() {
        let bytes = fixture::png(&"x".repeat(1000));
        let len = bytes.len().to_string();
        let shown = format!("{:?}", AgentImage::new(bytes).unwrap());
        assert!(shown.contains(&len) && shown.len() < 200, "{shown}");
    }
}
