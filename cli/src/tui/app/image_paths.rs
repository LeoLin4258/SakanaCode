//! The image files a paste names.
//!
//! A dropped file arrives as a paste of its path, and each terminal has its own
//! way to write one: as it is, or escaped or quoted for a shell. A path copied
//! by hand arrives the same way.

use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::agent_image::is_image_file;
use crate::pathutils::normalize_path;

/// The most paths in one paste that markers stand for.
// The UI waits while every image that gets a marker is read whole.
const MAX_PATHS: usize = 10;

/// The longest text, in bytes, that is searched for paths.
///
/// It has room for [`MAX_PATHS`] of the longest paths that Linux opens, each
/// 4096 bytes with the one byte that separates it from the next. Quotes and
/// escapes take part of that room.
// Megabytes of blank space around a path would make every frame slow.
const MAX_BYTES: usize = MAX_PATHS * 4096;

/// A path in a pasted text.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PastedPath {
    /// The bytes of the text it is written at, with its quotes and escapes.
    at: Range<usize>,
    /// What it reads as, without them.
    path: String,
}

/// The image files that `text` names, in order.
///
/// Each is the bytes of the text that it is written at, and its absolute path
/// without `.` and `..`.
///
/// Empty unless `text` is nothing but absolute paths, at most [`MAX_PATHS`],
/// each of a file of a type that the agent opens as an image. Empty as well when
/// `text` is longer than [`MAX_BYTES`].
pub(super) fn find(text: &str) -> Vec<(Range<usize>, PathBuf)> {
    find_by(text, is_image_file)
}

/// [`find`], with `is_image` to tell whether the file at a path is an image.
fn find_by(text: &str, is_image: impl Fn(&Path) -> bool) -> Vec<(Range<usize>, PathBuf)> {
    if text.len() > MAX_BYTES {
        return Vec::new();
    }
    let mut images = Vec::new();
    let mut start = 0;
    for line in text.split('\n') {
        let left = MAX_PATHS - images.len();
        let named = readings(line, !cfg!(windows))
            .into_iter()
            .filter(|paths| paths.len() <= left)
            .find_map(|paths| {
                let named = paths.into_iter().map(|path| image(path, &is_image));
                named.collect::<Option<Vec<_>>>()
            });
        let Some(named) = named else {
            return Vec::new();
        };
        images.extend(
            named
                .into_iter()
                .map(|(at, file)| (start + at.start..start + at.end, file)),
        );
        start += line.len() + 1;
    }
    images
}

/// Where `pasted` is written and the file it names, or `None` unless it is an
/// absolute path and `is_image` holds for that file.
fn image(pasted: PastedPath, is_image: impl Fn(&Path) -> bool) -> Option<(Range<usize>, PathBuf)> {
    // The agent's tool resolves a `..` by the text as well. Behind a symlink
    // the system may open another file.
    let file = normalize_path(Path::new(&pasted.path));
    // A relative path is more often a file to work on than a picture to look
    // at.
    (file.is_absolute() && is_image(&file)).then_some((pasted.at, file))
}

/// The lists of paths `line` can mean, likeliest first: one path as it is,
/// spaces included, or the words a shell would split it into.
fn readings(line: &str, escapes: bool) -> Vec<Vec<PastedPath>> {
    // ASCII only: other whitespace, such as the U+202F in the name of a macOS
    // screenshot, belongs to the path.
    let whole = line.trim_ascii();
    if whole.is_empty() {
        return vec![Vec::new()];
    }
    let start = line.len() - line.trim_ascii_start().len();
    let mut readings = vec![vec![PastedPath {
        at: start..start + whole.len(),
        path: whole.to_owned(),
    }]];
    readings.extend(shell_words(line, escapes));
    readings
}

/// `line` split at ASCII whitespace that is neither quoted nor escaped. The
/// words read without their quotes, and without backslashes when those are
/// `escapes`. `None` when a quote or an escape is left open.
fn shell_words(line: &str, escapes: bool) -> Option<Vec<PastedPath>> {
    let mut words = Vec::new();
    let mut word: Option<PastedPath> = None;
    let mut quote = None;
    let mut chars = line.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if quote.is_none() && c.is_ascii_whitespace() {
            words.extend(word.take());
            continue;
        }
        let word = word.get_or_insert_with(|| PastedPath {
            at: at..at,
            path: String::new(),
        });
        match c {
            _ if quote == Some(c) => quote = None,
            '\'' | '"' if quote.is_none() => quote = Some(c),
            '\\' if escapes && quote.is_none() => word.path.push(chars.next()?.1),
            // Between double quotes a backslash escapes only these, and
            // stands for itself before anything else.
            '\\' if escapes && quote == Some('"') => {
                let escaped = chars.next_if(|(_, next)| matches!(next, '"' | '\\' | '$' | '`'));
                word.path.push(escaped.map_or(c, |(_, next)| next));
            }
            _ => word.path.push(c),
        }
        word.at.end = chars.peek().map_or(line.len(), |(next, _)| *next);
    }
    words.extend(word);
    quote.is_none().then_some(words)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::agent_image::fixture;

    const SHOT: &str = "Screen Shot at 9.41.00\u{202f}PM.png";

    /// A folder of images, and of files that are none.
    fn folder() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in [
            (SHOT, fixture::png("shot")),
            ("b.jpg", fixture::jpeg()),
            ("c.webp", fixture::webp()),
            ("Bob's.png", fixture::png("Bob")),
            ("png.txt", fixture::png("txt")),
            ("text.png", b"just text".to_vec()),
            ("d.gif", b"GIF89a".to_vec()),
        ] {
            std::fs::write(dir.path().join(name), content).unwrap();
        }
        // A backslash cannot be part of a name on Windows.
        #[cfg(unix)]
        std::fs::write(dir.path().join("a\\b.png"), fixture::png("backslash")).unwrap();
        dir
    }

    /// What `text` holds where it names an image.
    fn found(text: &str) -> Vec<&str> {
        find(text).into_iter().map(|(at, _)| &text[at]).collect()
    }

    #[test]
    fn every_form_a_terminal_pastes_names_the_image() {
        let folder = folder();
        let dir = folder.path().display().to_string();
        let mut paths = vec![
            format!("{dir}/{SHOT}"),
            format!("'{dir}/{SHOT}'"),
            format!("\"{dir}/{SHOT}\""),
            format!("{dir}/Bob's.png"),
            format!("{dir}/png.txt"),
            format!("{dir}/c.webp"),
        ];
        if cfg!(unix) {
            paths.push(format!("{dir}/{}", SHOT.replace(' ', "\\ ")));
            paths.push(format!("'{dir}/Bob'\\''s.png'"));
            // Between double quotes only some backslashes are escapes.
            paths.push(format!("\"{dir}/a\\b.png\""));
            paths.push(format!("\"{dir}/a\\\\b.png\""));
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
            format!("{dir}/d.gif"),
            format!("look at {dir}/b.jpg"),
            format!("{dir}/b.jpg {dir}/text.png"),
            format!("{dir}/b.jpg\nand more"),
            format!("'{dir}/b.jpg"),
            format!("{dir}/b.jpg\\"),
            format!("file://{dir}/b.jpg"),
        ];
        if cfg!(unix) {
            // A relative path that leads to the image, by way of the root.
            let depth = std::env::current_dir().unwrap().components().count();
            let relative = format!("{}{}/b.jpg", "../".repeat(depth), &dir[1..]);
            assert!(Path::new(&relative).is_file(), "{relative}");
            cases.push(relative);
        }
        for text in cases {
            assert_eq!(found(&text), [""; 0], "{text:?}");
        }
    }

    /// The files that are looked at to find that `text` names no images.
    fn looked_at(text: &str) -> Vec<PathBuf> {
        let looked_at = RefCell::new(Vec::new());
        let found = find_by(text, |file| {
            looked_at.borrow_mut().push(file.to_owned());
            is_image_file(file)
        });
        assert_eq!(found, []);
        looked_at.into_inner()
    }

    #[test]
    fn no_image_of_a_line_of_eleven_and_a_word_is_looked_at() {
        let folder = folder();
        let line = format!("{}/b.jpg ", folder.path().display()).repeat(11) + "word";
        // The line can still be one path with spaces in it.
        assert_eq!(looked_at(&line), [Path::new(&line)]);
    }

    #[test]
    fn no_image_of_a_line_of_twenty_thousand_and_a_word_is_looked_at() {
        let folder = folder();
        let line = format!("{}/b.jpg ", folder.path().display()).repeat(20_000) + "word";
        let looked_at = looked_at(&line).len();
        assert!(looked_at <= 1, "{looked_at} files are looked at");
    }

    #[test]
    fn ten_of_the_longest_paths_are_found_and_not_in_a_longer_text() {
        let dir = std::env::temp_dir().display().to_string();
        // With the line break after it, a path takes 4096 bytes.
        let path = format!("{dir}/{}\n", "x".repeat(4094 - dir.len()));
        let mut text = path.repeat(10);
        assert_eq!(find_by(&text, |_| true).len(), 10);
        text.push(' ');
        assert_eq!(find_by(&text, |_| true).len(), 0);
    }

    #[test]
    fn a_word_reads_without_its_quotes_and_escapes() {
        let read = |line: &str, escapes| -> Vec<String> {
            let words = shell_words(line, escapes).unwrap();
            words.into_iter().map(|word| word.path).collect()
        };
        assert_eq!(read(r"a\ b.png", true), ["a b.png"]);
        assert_eq!(read(r#""a\b\"c\\d" 'a\b'"#, true), [r#"a\b"c\d"#, r"a\b"]);
        // On Windows a backslash separates directories.
        assert_eq!(
            read(r#""C:\My Pics\a.png" C:\b.png"#, false),
            [r"C:\My Pics\a.png", r"C:\b.png"]
        );
    }
}
