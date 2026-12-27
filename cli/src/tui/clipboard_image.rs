//! The image on the system clipboard: read as a PNG, then kept with the
//! session when its message is sent.

use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use sakanacode_core::attachments;
use sakanacode_core::protocol::Attachment;
use sakanacode_core::transcript::new_session_id;

const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
// The start of the chunk every PNG begins with: 13 bytes of `IHDR`.
const PNG_HEADER: &[u8] = b"\0\0\0\x0dIHDR";

// How long reading the clipboard may take. A reader waits for the program that
// owns the clipboard, which may hang, and the UI waits with it.
const READ_LIMIT: Duration = Duration::from_secs(5);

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
        // Up to 2.1, and from 2.2 on.
        nothing_copied: &["No selection", "Nothing is copied"],
    },
    Reader {
        program: "xclip",
        list: &["-selection", "clipboard", "-t", "TARGETS", "-o"],
        fetch: &["-selection", "clipboard", "-t", "image/png", "-o"],
        nothing_copied: &["Error: target TARGETS not available"],
    },
];

/// A program that reads the clipboard: its arguments to list the types on it,
/// one a line, and to write the PNG to stdout, and the errors by which it says
/// that nothing was copied yet.
#[derive(Clone, Debug)]
struct Reader {
    program: &'static str,
    list: &'static [&'static str],
    fetch: &'static [&'static str],
    nothing_copied: &'static [&'static str],
}

/// Why a program gave no answer.
#[derive(Clone, Debug)]
enum Failure {
    NotInstalled,
    TimedOut,
    /// It exited with an error and did not say why.
    Exited(ExitStatus),
    /// The reason it gave, or the system did.
    Said(String),
}

impl Failure {
    /// The notice for the user that `program` failed this way.
    fn notice(&self, program: &str) -> String {
        match self {
            Self::NotInstalled => format!("{program} is not installed"),
            Self::TimedOut => format!(
                "{program} took longer than {} seconds",
                READ_LIMIT.as_secs()
            ),
            Self::Exited(status) => format!("{program} exited with {status}"),
            Self::Said(reason) => format!("{program}: {reason}"),
        }
    }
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
    // One limit for all of it: a read on Linux runs up to four programs.
    let deadline = Instant::now() + READ_LIMIT;
    read_on(std::env::consts::OS, |program, args| {
        let left = deadline.saturating_duration_since(Instant::now());
        output_within(Command::new(program).args(args), left)
    })
}

/// Run `command` for at most `limit` and return its output.
///
/// When the time is up it stops the program, on Unix with its process group,
/// and fails with [`io::ErrorKind::TimedOut`].
fn output_within(command: &mut Command, limit: Duration) -> io::Result<Output> {
    let deadline = Instant::now() + limit;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    let mut child = command.spawn()?;
    let output = output_by(&mut child, deadline);
    if output.is_err() {
        // `wl-paste` leaves the copying to a `cat`, which would go on waiting.
        // The group goes first: its number is only sure to be ours until the
        // program is reaped.
        #[cfg(unix)]
        if let Ok(group) = libc::pid_t::try_from(child.id()) {
            // SAFETY: a plain syscall. ESRCH means the group is already empty.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    output
}

/// The output of `child` once it exited, or an error at the `deadline`.
fn output_by(child: &mut Child, deadline: Instant) -> io::Result<Output> {
    let stdout = read_aside(child.stdout.take())?;
    let stderr = read_aside(child.stderr.take())?;
    // The threads are not joined: a program that left the group could hold a
    // pipe open for good.
    let read = |pipe: Receiver<io::Result<Vec<u8>>>| {
        pipe.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| io::ErrorKind::TimedOut)?
    };
    let (stdout, stderr) = (read(stdout)?, read(stderr)?);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Output {
                status,
                stdout,
                stderr,
            });
        }
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        // Its pipes are closed, so it is about to exit.
        thread::sleep(Duration::from_millis(1));
    }
}

/// Read `pipe` to its end on a thread, which sends what it read.
fn read_aside(
    pipe: Option<impl Read + Send + 'static>,
) -> io::Result<Receiver<io::Result<Vec<u8>>>> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        let read = pipe.map_or(Ok(0), |mut pipe| pipe.read_to_end(&mut bytes));
        // Nobody listens any more after the deadline.
        let _ = tx.send(read.map(|_| bytes));
    })?;
    Ok(rx)
}

/// [`read`] on the system `os`, with `run` to run a program with its arguments.
fn read_on(
    os: &str,
    mut run: impl FnMut(&str, &[&str]) -> io::Result<Output>,
) -> Result<Option<Png>, String> {
    let mut ask = |program: &str, args: &[&str]| stdout_of(run(program, args));
    match os {
        "macos" => match ask("osascript", &["-l", "JavaScript", "-e", SCRIPT]) {
            Ok(bytes) if bytes.is_empty() => Ok(None),
            Ok(bytes) => Png::new(bytes).map(Some),
            Err(failure) => Err(could_not_read(&failure.notice("osascript"))),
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
                    Err(Failure::Said(words))
                        if reader.nothing_copied.contains(&words.as_str()) =>
                    {
                        return Ok(None);
                    }
                    Err(failure) => {
                        failures.push(failure.notice(reader.program));
                        // The next program would wait for the same owner of
                        // the clipboard, and double the freeze.
                        if matches!(failure, Failure::TimedOut) {
                            break;
                        }
                    }
                }
            }
            Err(could_not_read(&failures.join("; ")))
        }
        _ => Err("Pasting an image works on macOS and Linux only for now".to_owned()),
    }
}

/// The notice for the user that the clipboard could not be read.
fn could_not_read(reason: &str) -> String {
    format!("Could not read the clipboard: {reason}")
}

/// What a program that `ran` wrote to stdout, or why it failed.
fn stdout_of(ran: io::Result<Output>) -> Result<Vec<u8>, Failure> {
    let output = ran.map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => Failure::NotInstalled,
        io::ErrorKind::TimedOut => Failure::TimedOut,
        _ => Failure::Said(e.to_string()),
    })?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(match stderr.trim() {
        "" => Failure::Exited(output.status),
        reason => Failure::Said(reason.to_owned()),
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

    /// The script of a program that hangs.
    #[cfg(unix)]
    const HANGS: &str = "sleep 60";
    // The limit of a program that hangs, and of one that answers, which a busy
    // machine may slow down.
    #[cfg(unix)]
    const SHORT: Duration = Duration::from_millis(200);
    #[cfg(unix)]
    const LONG: Duration = Duration::from_secs(120);

    /// Read the clipboard on `os`, where a shell script stands in for each
    /// command line in `scripts` and no other program is installed. Only
    /// [`HANGS`] runs out of time. Returns what was read, and the command
    /// lines that were asked.
    #[cfg(unix)]
    fn read_with(os: &str, scripts: &[(&str, &str)]) -> (Result<Option<Png>, String>, Vec<String>) {
        let mut asked = Vec::new();
        let read = read_on(os, |program, args| {
            let line = [&[program], args].concat().join(" ");
            let script = scripts.iter().find(|(start, _)| line.starts_with(start));
            asked.push(line);
            let (_, script) = script.ok_or(io::ErrorKind::NotFound)?;
            let limit = if *script == HANGS { SHORT } else { LONG };
            output_within(Command::new("sh").args(["-c", script]), limit)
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
            read_with("linux", &[(WL_LIST, "echo No such seat >&2; exit 1"), (X_LIST, x)]).0,
            Err("Could not read the clipboard: wl-paste: No such seat; xclip: Error: Can't open display: :77".to_owned())
        );
    }

    #[cfg(unix)]
    #[test]
    fn linux_takes_no_image_from_a_clipboard_that_was_never_filled() {
        let x = (
            X_LIST,
            "echo 'Error: target TARGETS not available' >&2; exit 1",
        );
        for words in ["No selection", "Nothing is copied"] {
            let wayland = format!("echo {words} >&2; exit 1");
            assert_eq!(
                read_with("linux", &[(WL_LIST, &wayland), x]),
                (Ok(None), vec![WL_LIST.to_owned()])
            );
        }
        let (read, asked) = read_with("linux", &[x]);
        assert_eq!(read, Ok(None));
        assert_eq!(asked, [WL_LIST, X_LIST]);
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_hangs_ends_the_read() {
        let note = |program: &str| {
            Err(format!(
                "Could not read the clipboard: {program} took longer than 5 seconds"
            ))
        };
        let shot = puts_png("shot");
        let x = [(X_LIST, "echo image/png"), (X_FETCH, &*shot)];
        let listed = (WL_LIST, "echo image/png");
        assert_eq!(
            read_with("linux", &[&[(WL_LIST, HANGS)], &x[..]].concat()),
            (note("wl-paste"), vec![WL_LIST.to_owned()])
        );
        assert_eq!(
            read_with("linux", &[&[listed, (WL_FETCH, HANGS)], &x[..]].concat()),
            (
                note("wl-paste"),
                vec![WL_LIST.to_owned(), WL_FETCH.to_owned()]
            )
        );
        assert_eq!(
            read_with("macos", &[("osascript", HANGS)]).0,
            note("osascript")
        );
    }

    /// The programs hold the write end of a pipe, so it ends when the last of
    /// them is gone.
    #[cfg(unix)]
    #[test]
    fn a_program_that_is_out_of_time_is_stopped_with_what_it_started() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;

        for script in [HANGS, "sleep 60 & wait", "exec >&- 2>&-; sleep 60"] {
            let (mut alive, mut held) = std::io::pipe().unwrap();
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            // SAFETY: only `getpid`, `write` and `fcntl` run in the child.
            unsafe {
                command.pre_exec(move || {
                    held.write_all(&std::process::id().to_ne_bytes())?;
                    match libc::fcntl(held.as_raw_fd(), libc::F_SETFD, 0) {
                        -1 => Err(io::Error::last_os_error()),
                        _ => Ok(()),
                    }
                });
            }

            let start = Instant::now();
            let ran = output_within(&mut command, SHORT);
            assert_eq!(ran.unwrap_err().kind(), io::ErrorKind::TimedOut);
            drop(command);
            let mut pid = Vec::new();
            alive.read_to_end(&mut pid).unwrap();
            assert!(start.elapsed() < Duration::from_secs(30), "{script}");

            let pid = u32::from_ne_bytes(pid.try_into().unwrap());
            let found = unsafe { libc::kill(pid as libc::pid_t, 0) };
            assert_eq!(found, -1, "{script}: {pid} was not reaped");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_program_may_put_out_more_than_a_pipe_holds() {
        let script = "head -c 3000000 /dev/zero >&2; head -c 5000000 /dev/zero; exit 3";
        let output = output_within(Command::new("sh").args(["-c", script]), LONG).unwrap();
        assert_eq!(output.stdout.len(), 5_000_000);
        assert_eq!(output.stderr.len(), 3_000_000);
        assert_eq!(output.status.code(), Some(3));
    }

    #[test]
    fn a_program_that_is_not_installed_reads_as_such() {
        let read = read_on("macos", |_, args| {
            output_within(
                Command::new("sakana-no-such-program").args(args),
                READ_LIMIT,
            )
        });
        assert_eq!(
            read,
            Err("Could not read the clipboard: osascript is not installed".to_owned())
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
