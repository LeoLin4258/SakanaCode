//! Pasted images that get a file of the session, because they come from the
//! clipboard or from a place where the agent may not read.
//!
//! The files are in `<cwd>/.sakana/sessions/<id>.images/`, which the core
//! removes and relocates with every other `<id>.*` entry. A message names them
//! relative to the workspace: such a path has no space to split it, and it
//! holds after the session is relocated.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::{Context, Result};
use sakanacode_core::transcript::{new_session_id, sessions_dir};

use crate::agent_image::AgentImage;

/// How many hex digits of an image's SHA-256 name its file.
const NAME_DIGITS: usize = 16;

/// A pasted image and the path its file gets when a message names it.
#[derive(Clone, Debug)]
pub struct SessionImage {
    path: String,
    image: AgentImage,
}

impl SessionImage {
    /// Give `image` its path in the session `session_id`.
    ///
    /// Nothing is written. The same image gets the same path.
    pub fn new(session_id: &str, image: AgentImage) -> Self {
        let name = &image.sha256()[..NAME_DIGITS];
        Self {
            path: format!("{}/{name}.{}", dir(session_id), image.extension()),
            image,
        }
    }

    /// The path of the file, relative to the workspace.
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// The folder of a session's images, relative to the workspace.
fn dir(session_id: &str) -> String {
    let sessions = sessions_dir(Path::new(""));
    format!("{}/{session_id}.images", sessions.display())
}

/// Write the files of `images` in the workspace `cwd`, all or none.
///
/// A file that already holds its image stays as it is.
///
/// # Errors
///
/// When a file cannot be written. Those that this call wrote are gone again.
pub fn save(cwd: &Path, images: &[&SessionImage]) -> Result<()> {
    let mut written = Vec::new();
    let saved = images.iter().try_for_each(|image| {
        let file = cwd.join(&image.path);
        let bytes = image.image.bytes();
        if fs::read(&file).is_ok_and(|there| there == bytes) {
            return Ok(());
        }
        write_whole(&file, bytes).with_context(|| format!("write {}", image.path))?;
        written.push(file);
        Ok(())
    });
    if saved.is_err() {
        for file in &written {
            let _ = fs::remove_file(file);
        }
        // The folder goes only when nothing else is in it.
        for image in images {
            if let Some(dir) = cwd.join(&image.path).parent() {
                let _ = fs::remove_dir(dir);
            }
        }
    }
    saved
}

/// Write `file` under a name of its own and rename it into place, so that
/// nobody sees half of it.
fn write_whole(file: &Path, bytes: &[u8]) -> Result<()> {
    fs::create_dir_all(file.parent().context("the path has no folder")?)?;
    let partial = file.with_extension(format!("{}.partial", new_session_id()));
    let written = fs::File::create_new(&partial)
        .and_then(|mut out| {
            out.write_all(bytes)?;
            out.sync_all()
        })
        .and_then(|()| fs::rename(&partial, file));
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    Ok(written?)
}

/// Give `text`, copied from a message of the session `source_id` in the
/// workspace `cwd`, its own copies of the images it names, in the session
/// `id`, and point it at them.
///
/// # Errors
///
/// When the images of the source cannot be listed, or one that `text` names
/// cannot be copied.
pub fn fork(cwd: &Path, source_id: &str, id: &str, text: &mut String) -> Result<()> {
    let (from, to) = (dir(source_id), dir(id));
    if !text.contains(&from) {
        return Ok(());
    }
    let images = match fs::read_dir(cwd.join(&from)) {
        Ok(images) => images,
        // The files are gone, so there is nothing to point the text at.
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("read {from}")),
    };
    // Each file is looked for in the text, since nothing in a sentence says
    // where a path ends. What else is in the folder, such as the file of a
    // write that was cut off, stays behind.
    for image in images {
        let image = image?;
        let name = image.file_name();
        let is_named = |name: &str| text.contains(&format!("{from}/{name}"));
        if name.to_str().is_some_and(is_named) && image.file_type()?.is_file() {
            fs::create_dir_all(cwd.join(&to))?;
            fs::copy(image.path(), cwd.join(&to).join(&name))
                .with_context(|| format!("copy {}", image.path().display()))?;
        }
    }
    *text = text.replace(&format!("{from}/"), &format!("{to}/"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_image::fixture;

    /// `bytes` as an image of the session `s`.
    fn image(bytes: Vec<u8>) -> SessionImage {
        SessionImage::new("s", AgentImage::new(bytes).unwrap())
    }

    #[test]
    fn a_path_is_told_by_the_session_and_the_content() {
        for (bytes, extension) in [
            (fixture::png("a"), "png"),
            (fixture::jpeg(), "jpg"),
            (fixture::webp(), "webp"),
        ] {
            let path = image(bytes.clone()).path().to_owned();
            let name = path.strip_prefix(".sakana/sessions/s.images/");
            let name = name.unwrap().strip_suffix(extension).unwrap();
            let digits = name.strip_suffix('.').unwrap();
            assert!(digits.len() == 16 && digits.bytes().all(|b| b.is_ascii_hexdigit()));
            assert_eq!(image(bytes).path(), path);
        }
        assert_ne!(
            image(fixture::png("a")).path(),
            image(fixture::png("b")).path()
        );
    }

    /// An earlier message may name a file that is there already, so it stays
    /// when a later image cannot be written.
    #[test]
    fn a_failed_save_leaves_the_files_that_were_there_before() {
        let ws = tempfile::tempdir().unwrap();
        let [a, b, c] = ["a", "b", "c"].map(|tag| image(fixture::png(tag)));
        save(ws.path(), &[&a]).unwrap();
        fs::create_dir(ws.path().join(c.path())).unwrap();
        assert!(save(ws.path(), &[&a, &b, &c]).is_err());
        assert!(ws.path().join(a.path()).is_file());
        assert!(!ws.path().join(b.path()).exists());

        fs::remove_dir(ws.path().join(c.path())).unwrap();
        save(ws.path(), &[&a, &b, &c]).unwrap();
        let folder = ws.path().join(a.path());
        let names = fs::read_dir(folder.parent().unwrap()).unwrap();
        assert_eq!(names.count(), 3, "no file of a write is left");
    }
}
