//! Pasted images that get a file of the session, because they come from the
//! clipboard or from a place where the agent may not read.
//!
//! The files are in `<cwd>/.sakana/sessions/<id>.images/`, which the core
//! removes and relocates with every other `<id>.*` entry. A message names them
//! relative to the workspace: such a path has no space to split it, and it
//! holds after the session is relocated.

use std::fs;
use std::io::Write;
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
/// A file that is there already stays as it is.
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

/// Copy the images of the session `source_id` in the workspace `cwd` to the
/// session `id`.
///
/// # Errors
///
/// When the images are there but cannot be copied.
pub fn fork(cwd: &Path, source_id: &str, id: &str) -> Result<()> {
    let (source, target) = (cwd.join(dir(source_id)), cwd.join(dir(id)));
    if !source.exists() {
        return Ok(());
    }
    fs::create_dir_all(&target)?;
    for entry in fs::read_dir(&source)? {
        let entry = entry?;
        fs::copy(entry.path(), target.join(entry.file_name()))
            .with_context(|| format!("copy {}", entry.path().display()))?;
    }
    Ok(())
}

/// `text` with the paths into the images of `source_id` pointed at the copies
/// that [`fork`] made for `id`.
pub fn fork_paths(text: &str, source_id: &str, id: &str) -> String {
    text.replace(&dir(source_id), &dir(id))
}
