//! The image files a paste names.
//!
//! A terminal hands over a dropped file by pasting its path, and each has its
//! own way to write one: as it is, escaped or quoted for a shell, or as a
//! `file://` URL.

use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::path::{Path, PathBuf};

use reqwest::Url;

/// Where `text` names an image file, in order.
///
/// Empty unless `text` is nothing but absolute paths of images that the
/// agent's `read_image` tool knows. A range covers a path as it is written,
/// with its quotes and escapes, and what separates two paths is in none.
pub(super) fn find(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut start = 0;
    for line in text.split('\n') {
        let Some(paths) = images_of_line(line) else {
            return Vec::new();
        };
        found.extend(paths.into_iter().map(|r| start + r.start..start + r.end));
        start += line.len() + 1;
    }
    found
}

/// Where `line` names an image file, or `None` when it holds anything else.
fn images_of_line(line: &str) -> Option<Vec<Range<usize>>> {
    readings(line, !cfg!(windows))
        .into_iter()
        .find_map(|words| {
            words
                .into_iter()
                .map(|word| is_image(&absolute_path(&word.text)?).then_some(word.range))
                .collect()
        })
}

/// A word of a line: where it is written, and what it reads as.
#[derive(Clone, Debug, PartialEq)]
struct Word {
    range: Range<usize>,
    text: String,
}

/// The lists of paths `line` can mean, likeliest first: one path as it is,
/// spaces included, or the words a shell would split it into.
fn readings(line: &str, escapes: bool) -> Vec<Vec<Word>> {
    // ASCII only: other whitespace, such as the U+202F in the name of a macOS
    // screenshot, belongs to the path.
    let whole = line.trim_ascii();
    let start = line.len() - line.trim_ascii_start().len();
    let whole = (!whole.is_empty()).then(|| Word {
        range: start..start + whole.len(),
        text: whole.to_owned(),
    });
    [
        Some(whole.into_iter().collect()),
        shell_words(line, escapes),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// `line` split at ASCII whitespace outside quotes. The words read without
/// their quotes, and without backslashes when those are `escapes`. `None` when
/// a quote or an escape is left open.
fn shell_words(line: &str, escapes: bool) -> Option<Vec<Word>> {
    let mut words = Vec::new();
    let mut word: Option<Word> = None;
    let mut quote = None;
    let mut chars = line.char_indices();
    while let Some((at, c)) = chars.next() {
        if quote.is_none() && c.is_ascii_whitespace() {
            words.extend(word.take());
            continue;
        }
        let word = word.get_or_insert_with(|| Word {
            range: at..at,
            text: String::new(),
        });
        match c {
            _ if quote == Some(c) => quote = None,
            '\'' | '"' if quote.is_none() => quote = Some(c),
            '\\' if escapes && quote != Some('\'') => word.text.push(chars.next()?.1),
            _ => word.text.push(c),
        }
        word.range.end = chars.offset();
    }
    words.extend(word);
    quote.is_none().then_some(words)
}

/// The absolute path `name` stands for: itself, or the path of a `file://`
/// URL on this machine. `None` for a relative path.
fn absolute_path(name: &str) -> Option<PathBuf> {
    let path = if name.starts_with("file://") {
        // Parsing drops a `localhost` host. A `?` or `#` is one the terminal
        // left unencoded, and the path would stop short of it.
        let url = Url::parse(name).ok()?;
        if url.has_host() || url.query().is_some() || url.fragment().is_some() {
            return None;
        }
        url.to_file_path().ok()?
    } else {
        PathBuf::from(name)
    };
    path.is_absolute().then_some(path)
}

/// Whether the file at `path` starts as a PNG, JPEG or WebP image does.
fn is_image(path: &Path) -> bool {
    // Opening a FIFO would wait for its writer.
    if !path.metadata().is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let mut head = Vec::new();
    let read = File::open(path).and_then(|file| file.take(12).read_to_end(&mut head));
    read.is_ok()
        && (head.starts_with(b"\x89PNG\r\n\x1a\n")
            || head.starts_with(b"\xff\xd8\xff")
            || (head.starts_with(b"RIFF") && head.get(8..) == Some(b"WEBP")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    const SHOT: &str = "Screen Shot at 9.41.00\u{202f}PM.png";

    /// A folder of images, and of files that are none.
    fn folder() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in [
            (SHOT, PNG),
            ("b.jpg", b"\xff\xd8\xff\xe0"),
            ("c.webp", b"RIFF\x04\0\0\0WEBPVP8 "),
            ("Bob's.png", PNG),
            ("png.txt", PNG),
            ("text.png", b"just text"),
            ("d.gif", b"GIF89a"),
            ("e.wav", b"RIFF\x04\0\0\0WAVEfmt "),
            ("empty.png", b""),
        ] {
            std::fs::write(dir.path().join(name), content).unwrap();
        }
        dir
    }

    /// What `text` holds where it names an image.
    fn found(text: &str) -> Vec<&str> {
        find(text).into_iter().map(|range| &text[range]).collect()
    }

    /// Each path is found as it is written, and nothing around it.
    #[test]
    fn every_form_a_terminal_pastes_names_the_image() {
        let folder = folder();
        let dir = folder.path().display().to_string();
        let url = Url::from_directory_path(folder.path()).unwrap();
        let shot_url = "Screen%20Shot%20at%209.41.00%E2%80%AFPM.png";
        let mut paths = vec![
            format!("{dir}/{SHOT}"),
            format!("'{dir}/{SHOT}'"),
            format!("\"{dir}/{SHOT}\""),
            format!("{url}{shot_url}"),
            format!("{url}{shot_url}").replacen("file://", "file://localhost", 1),
            format!("{dir}/Bob's.png"),
            format!("{dir}/png.txt"),
            format!("{dir}/c.webp"),
        ];
        if cfg!(unix) {
            paths.push(format!("{dir}/{}", SHOT.replace(' ', "\\ ")));
            paths.push(format!("'{dir}/Bob'\\''s.png'"));
        }
        for path in &paths {
            assert_eq!(found(path), [path]);
            assert_eq!(found(&format!("  {path} \n")), [path]);
            assert_eq!(
                found(&format!("{path}\n\n{dir}/b.jpg\n")),
                [path, &format!("{dir}/b.jpg")]
            );
        }
        // A plain path with a space or a quote cannot share its line.
        for path in paths
            .iter()
            .filter(|p| !p.ends_with(SHOT) && !p.ends_with("/Bob's.png"))
        {
            let b = format!("{dir}/b.jpg");
            assert_eq!(found(&format!("{b} {path}\t{b} ")), [&b, path, &b]);
        }
    }

    #[test]
    fn anything_else_names_no_image() {
        let folder = folder();
        let dir = folder.path().display().to_string();
        let mut cases = vec![
            String::new(),
            " \n".to_owned(),
            dir.clone(),
            format!("{dir}/missing.png"),
            format!("{dir}/text.png"),
            format!("{dir}/empty.png"),
            format!("{dir}/d.gif"),
            format!("{dir}/e.wav"),
            format!("look at {dir}/b.jpg"),
            format!("{dir}/b.jpg {dir}/text.png"),
            format!("{dir}/b.jpg\nand more"),
            format!("'{dir}/b.jpg"),
            format!("{dir}/b.jpg\\"),
            format!("file://example.com{dir}/b.jpg"),
            format!("file://{dir}/b.jpg#1"),
            format!("https://example.com{dir}/b.jpg"),
        ];
        if cfg!(unix) {
            cases.push("/dev/zero".to_owned());
        }
        for text in cases {
            assert_eq!(found(&text), [""; 0], "{text:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_is_not_waited_for() {
        let folder = folder();
        let path = folder.path().join("fifo.png");
        let made = std::process::Command::new("mkfifo").arg(&path).status();
        assert!(made.unwrap().success());
        assert_eq!(found(path.to_str().unwrap()), [""; 0]);
    }

    /// On Windows a backslash separates directories.
    #[test]
    fn a_backslash_is_kept_where_it_is_no_escape() {
        let read = |line: &str, escapes| -> Vec<String> {
            let words = shell_words(line, escapes).unwrap();
            words.into_iter().map(|word| word.text).collect()
        };
        assert_eq!(
            read(r#""C:\My Pics\a.png" C:\b.png"#, false),
            [r"C:\My Pics\a.png", r"C:\b.png"]
        );
        assert_eq!(read(r"a\ b.png", true), ["a b.png"]);
    }
}
