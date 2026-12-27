//! `sessions` subcommands: delete one past session of the workspace.

use std::io::{IsTerminal, Write};
use std::path::Path;

use anyhow::{Context, Result};
use sakanacode_core::session::store::SessionStore;

use crate::sessions::{self, Match};
use crate::spawn;

/// `sessions delete`: delete the session of `cwd` that `needle` names.
///
/// Shows the session and asks first. `yes` skips the question, and `needle`
/// must then be the full id, or an exact name that only one session has.
///
/// # Errors
///
/// When `needle` names no single session, when the user declines or cannot be
/// asked, and when the session is open or cannot be removed. Success therefore
/// always means that the session is gone.
pub fn delete(cwd: &Path, needle: &str, yes: bool) -> Result<()> {
    // No in-memory fallback, unlike the commands that only list or record
    // sessions: with one the files would go while the title stayed in the
    // real index.
    let path = SessionStore::default_path().context("no home folder for $SAKANA_HOME")?;
    let store = SessionStore::open(&path)?;
    let (session, matched) = sessions::find_deletable(&store, cwd, needle)?;
    let id = &session.transcript.id;
    // Pasted text or model output: an escape sequence would reach the terminal.
    let label = session.label().replace(char::is_control, " ");
    // Every error is written to the log file, where a name or the first
    // prompt of an unnamed session would outlive the session. So the errors
    // name the session by its id alone and do not repeat the argument.
    if yes {
        // A script that runs the same command twice must not go on to delete
        // a session with a similar name.
        anyhow::ensure!(
            matched == Match::Exact,
            "`--yes` does not take this argument for session {id}: it needs the full id \
             or an exact name, and the argument must name no other session. \
             Without `--yes` the command asks first, in a terminal."
        );
    } else {
        anyhow::ensure!(
            std::io::stdin().is_terminal(),
            "cannot ask before deleting session {id}: stdin is not a terminal. \
             Pass `--yes` with the full id, or an exact name that only one session has, \
             to delete without asking."
        );
        let mut stderr = std::io::stderr().lock();
        write!(
            stderr,
            "Session:       {label}\n\
             ID:            {id}\n\
             User messages: {}\n\
             Delete it? This cannot be undone. [y/N] ",
            session.transcript.turns
        )?;
        stderr.flush()?;
        drop(stderr);

        let mut answer = String::new();
        std::io::stdin()
            .read_line(&mut answer)
            .context("read the answer")?;
        anyhow::ensure!(
            spawn::is_yes(&answer),
            "cancelled; session {id} was not deleted"
        );
    }
    sessions::delete_session(&store, cwd, id)?;
    eprintln!("Deleted session \"{label}\" ({id}).");
    Ok(())
}
