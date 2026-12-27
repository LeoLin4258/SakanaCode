//! The image on the system clipboard: read as a PNG, then kept with the
//! session when its message is sent.

use std::fmt;
use std::io;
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
// or nothing when it holds none. A file counts as none: one copied in Finder
// may carry its icon as picture data, and the icon is not the image.
const SCRIPT: &str = include_str!("clipboard_image.js");

// Programs that read a Linux clipboard, in the order they are asked. The types
// are listed first: asked for a PNG, `xclip` hands over text or a copied file's
// path as if it were one.
const LINUX_READERS: [Reader; 2] = [
    Reader {
        program: "wl-paste",
        list: &["--list-types"],
        fetch: &["--type", "image/png"],
    },
    Reader {
        program: "xclip",
        list: &["-selection", "clipboard", "-t", "TARGETS", "-o"],
        fetch: &["-selection", "clipboard", "-t", "image/png", "-o"],
    },
];

/// A program that reads the clipboard, and its arguments to list the types on
/// it, one a line, and to write the PNG to stdout.
#[derive(Clone, Debug)]
struct Reader {
    program: &'static str,
    list: &'static [&'static str],
    fetch: &'static [&'static str],
}

/// One image of a draft.
#[derive(Clone, Debug, PartialEq)]
pub enum Image {
    /// Read from the clipboard and not sent yet.
    Pasted(Png),
    /// The file a session kept of an image that was sent before.
    Kept(PathBuf),
}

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
        // `core` refuses an animated PNG from a tool too
        // (`tools::media::validate`), and a session keeps what it was sent.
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

/// Whether `file` still holds an image that can be sent.
pub(super) fn is_kept(file: &Path) -> bool {
    std::fs::read(file).is_ok_and(|bytes| Png::new(bytes).is_ok())
}

/// The image on the system clipboard, or `None` when it holds none. The error
/// is a notice for the user.
pub(super) fn read() -> Result<Option<Png>, String> {
    read_on(std::env::consts::OS, |program, args| {
        Command::new(program).args(args).output()
    })
}

/// [`read`] on the system `os`, with `run` to run a program with its arguments.
fn read_on(
    os: &str,
    mut run: impl FnMut(&str, &[&str]) -> io::Result<Output>,
) -> Result<Option<Png>, String> {
    let mut ask = |program: &str, args: &[&str]| stdout_of(program, run(program, args));
    match os {
        "macos" => match ask("osascript", &["-l", "JavaScript", "-e", SCRIPT]) {
            Ok(bytes) if bytes.is_empty() => Ok(None),
            Ok(bytes) => Png::new(bytes).map(Some),
            Err(reason) => Err(format!("Could not read the clipboard: {reason}")),
        },
        "linux" => {
            let mut failures = Vec::new();
            for reader in &LINUX_READERS {
                let read = ask(reader.program, reader.list).and_then(|types| {
                    let types = String::from_utf8_lossy(&types);
                    if !types.lines().any(|kind| kind.trim() == "image/png") {
                        return Ok(None);
                    }
                    ask(reader.program, reader.fetch).map(Some)
                });
                match read {
                    Ok(None) => return Ok(None),
                    Ok(Some(bytes)) => return Png::new(bytes).map(Some),
                    Err(reason) => failures.push(reason),
                }
            }
            Err(format!(
                "Could not read the clipboard: {}",
                failures.join("; ")
            ))
        }
        _ => Err("Pasting an image works on macOS and Linux only for now".to_owned()),
    }
}

/// What `program` wrote to stdout, or why it failed, under its name.
fn stdout_of(program: &str, ran: io::Result<Output>) -> Result<Vec<u8>, String> {
    let output = ran.map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => format!("{program} is not installed"),
        _ => format!("{program}: {e}"),
    })?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(match stderr.trim() {
        "" => format!("{program} exited with {}", output.status),
        reason => format!("{program}: {reason}"),
    })
}

/// Keep `images` with the session, named `image-1.png`, `image-2.png`
/// and so on in their order, and return the records of the copies. What it
/// writes to the folder `temp` on the way is gone when it returns.
pub(super) fn keep(
    images: &[Image],
    temp: &Path,
    cwd: &Path,
    session_id: &str,
) -> Result<Vec<Attachment>> {
    if images.is_empty() {
        return Ok(Vec::new());
    }
    // `attachments::keep` takes files, and a pasted image is none yet.
    let dir = Staging::create_new(temp.join(format!("sakana-clipboard-{}", new_session_id())))?;
    let mut files = Vec::new();
    for (i, image) in images.iter().enumerate() {
        let name = format!("image-{}.png", i + 1);
        let path = match image {
            Image::Pasted(png) => {
                let path = dir.0.join(&name);
                std::fs::write(&path, &png.0)
                    .with_context(|| format!("write {}", path.display()))?;
                path
            }
            Image::Kept(file) => file.clone(),
        };
        files.push(Attachment {
            name,
            ..attachments::inspect(&path)?
        });
    }
    attachments::keep(cwd, session_id, files)
}

/// The folder the images pass through on their way to the session, removed
/// with its content on drop. On Unix only its owner can open it.
#[derive(Debug)]
struct Staging(PathBuf);

impl Staging {
    /// Create the folder at `path`, where nothing may exist yet.
    fn create_new(path: PathBuf) -> Result<Self> {
        #[cfg(unix)]
        let made = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&path)
        };
        #[cfg(not(unix))]
        let made = std::fs::create_dir(&path);
        made.with_context(|| format!("create {}", path.display()))?;
        Ok(Self(path))
    }
}

impl Drop for Staging {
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

    /// A shell script that writes [`png`] of `tag`.
    #[cfg(unix)]
    fn puts_png(tag: &str) -> String {
        let zeros = r"\000".repeat(17);
        format!(r"printf '\211PNG\r\n\032\n\000\000\000\015IHDR{zeros}{tag}'")
    }

    /// Read the clipboard on `os`, where a shell script stands in for each
    /// command line in `scripts` and no other program is installed. Returns
    /// what was read, and the command lines that were asked.
    #[cfg(unix)]
    fn read_with(os: &str, scripts: &[(&str, &str)]) -> (Result<Option<Png>, String>, Vec<String>) {
        let mut asked = Vec::new();
        let read = read_on(os, |program, args| {
            let line = [&[program], args].concat().join(" ");
            let script = scripts.iter().find(|(start, _)| line.starts_with(start));
            asked.push(line);
            let (_, script) = script.ok_or(io::ErrorKind::NotFound)?;
            Command::new("sh").args(["-c", script]).output()
        });
        (read, asked)
    }

    #[cfg(unix)]
    #[test]
    fn what_osascript_puts_out_is_an_image_none_or_an_error() {
        let read = |script: &str| read_with("macos", &[("osascript -l JavaScript -e", script)]).0;
        assert_eq!(read(&puts_png("shot")), Ok(Some(png("shot"))));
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

    #[cfg(unix)]
    const WL_LIST: &str = "wl-paste --list-types";
    #[cfg(unix)]
    const WL_FETCH: &str = "wl-paste --type image/png";
    #[cfg(unix)]
    const X_LIST: &str = "xclip -selection clipboard -t TARGETS -o";
    #[cfg(unix)]
    const X_FETCH: &str = "xclip -selection clipboard -t image/png -o";

    #[cfg(unix)]
    #[test]
    fn linux_takes_the_png_of_the_first_tool_that_answers() {
        let shot = puts_png("shot");
        let listed = "printf 'TARGETS\nimage/png\n'";
        let no_display = "echo 'Failed to connect to a Wayland server' >&2; exit 1";

        let both = [
            (WL_LIST, "echo image/png"),
            (WL_FETCH, &shot),
            (X_LIST, "echo image/png"),
            (X_FETCH, "echo other"),
        ];
        let (read, asked) = read_with("linux", &both);
        assert_eq!(read, Ok(Some(png("shot"))));
        assert_eq!(asked, [WL_LIST, WL_FETCH]);

        // Not installed, or no Wayland, or no answer to the second question.
        for wayland in [
            &[][..],
            &[(WL_LIST, no_display)],
            &[(WL_LIST, "echo image/png"), (WL_FETCH, "exit 1")],
        ] {
            let scripts = [wayland, &[(X_LIST, listed), (X_FETCH, &shot)]].concat();
            let (read, asked) = read_with("linux", &scripts);
            assert_eq!(read, Ok(Some(png("shot"))), "{wayland:?}");
            assert_eq!(asked[asked.len() - 2..], [X_LIST, X_FETCH]);
        }
    }

    /// `xclip` answers a request for a PNG with whatever it has, so only the
    /// list tells that there is none. A list is an answer: nobody else is asked.
    #[cfg(unix)]
    #[test]
    fn linux_takes_no_image_from_a_clipboard_that_lists_no_png() {
        let shot = puts_png("shot");
        let x = [(X_LIST, "echo image/png"), (X_FETCH, &*shot)];
        let text = "printf 'text/plain\nimage/pngx\nUTF8_STRING\n'";
        let wayland = [&[(WL_LIST, text), (WL_FETCH, &*shot)], &x[..]].concat();
        assert_eq!(
            read_with("linux", &wayland),
            (Ok(None), vec![WL_LIST.to_owned()])
        );

        let copied_file = "printf 'TARGETS\nx-special/gnome-copied-files\n'";
        let (read, asked) = read_with("linux", &[(X_LIST, copied_file), x[1]]);
        assert_eq!(read, Ok(None));
        assert_eq!(asked, [WL_LIST, X_LIST]);
    }

    #[cfg(unix)]
    #[test]
    fn linux_names_every_tool_that_failed_and_why() {
        assert_eq!(
            read_with("linux", &[]).0,
            Err(
                "Could not read the clipboard: wl-paste is not installed; xclip is not installed"
                    .to_owned()
            )
        );
        let x = "echo \"Error: Can't open display: :77\" >&2; exit 1";
        assert_eq!(
            read_with("linux", &[(WL_LIST, "echo No selection >&2; exit 1"), (X_LIST, x)]).0,
            Err("Could not read the clipboard: wl-paste: No selection; xclip: Error: Can't open display: :77".to_owned())
        );
    }

    #[test]
    fn windows_says_where_pasting_an_image_works() {
        assert_eq!(
            read_on("windows", |program, _| panic!("{program} was run")),
            Err("Pasting an image works on macOS and Linux only for now".to_owned())
        );
    }

    fn entries(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn keeping_images_leaves_no_temporary_file() {
        let temp = tempfile::tempdir().unwrap();
        let images = [Image::Pasted(png("a")), Image::Pasted(png("b"))];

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
        assert!(keep(&[Image::Pasted(png("a"))], &missing, ws.path(), "s").is_err());
        assert_eq!(keep(&[], &missing, ws.path(), "s").unwrap(), []);
    }

    #[cfg(unix)]
    #[test]
    fn the_staging_folder_is_new_and_closed_to_others() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("dir");
        let dir = Staging::create_new(path.clone()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);

        assert!(Staging::create_new(path.clone()).is_err());
        assert!(path.exists(), "the folder that was there first stays");
        drop(dir);
        assert!(!path.exists());
    }
}
