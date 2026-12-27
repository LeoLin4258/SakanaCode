//! The run's writes, and how long a stopped run waits for them and its turn.

use std::future::Future;
use std::time::Duration;

use tokio::io::{AsyncWriteExt, Stdout};
use tokio::sync::watch;
use tokio::time::{sleep, sleep_until, Instant};

/// How long a stopped run waits for a write to finish, and for its turn to end.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// Where a run writes: stdout, stderr, and the `-o` file.
///
/// A write waits as long as its reader takes. Once a stop signal has arrived,
/// a write that has not finished within a grace period is given up, even one
/// that is still progressing, and every write after it is skipped.
#[derive(Debug)]
pub struct Output {
    stdout: Stdout,
    stop: watch::Receiver<Option<Instant>>,
    lost: bool,
}

impl Output {
    /// Create the output of a run. `stop` holds the time at which a stop signal
    /// arrived.
    pub fn new(stop: watch::Receiver<Option<Instant>>) -> Self {
        Self {
            stdout: tokio::io::stdout(),
            stop,
            lost: false,
        }
    }

    /// Write `bytes` to stdout, if stdout still takes them.
    pub async fn write(&mut self, bytes: &[u8]) {
        let stdout = &mut self.stdout;
        let write = async {
            let _ = stdout.write_all(bytes).await;
            let _ = stdout.flush().await;
        };
        limited(&mut self.stop, &mut self.lost, STOP_GRACE, write).await;
    }

    /// Write a line to stderr, if stderr still takes it.
    pub async fn note(&mut self, line: &str) {
        // `eprintln!` would panic once the terminal is gone. While nobody reads
        // stderr it would also block this thread, which waits for the signals.
        self.wait(async {
            let mut stderr = tokio::io::stderr();
            let _ = stderr.write_all(format!("{line}\n").as_bytes()).await;
            let _ = stderr.flush().await;
        })
        .await;
    }

    /// Wait for a write to somewhere else.
    ///
    /// # Returns
    ///
    /// What `write` returns, or `None` if it was given up or skipped.
    pub async fn wait<T>(&mut self, write: impl Future<Output = T>) -> Option<T> {
        limited(&mut self.stop, &mut self.lost, STOP_GRACE, write).await
    }

    /// Wait for the turn's next event.
    ///
    /// Once a stop signal is a grace period old, only an event that is already
    /// there is taken.
    ///
    /// # Returns
    ///
    /// What `event` returns, or `None` if it was given up.
    pub async fn next_event<T>(&mut self, event: impl Future<Output = Option<T>>) -> Option<T> {
        unless_stopped(&mut self.stop, STOP_GRACE, event).await
    }

    /// Whether a stop signal has arrived.
    pub fn stopped(&self) -> bool {
        self.stop.borrow().is_some()
    }

    /// Whether a write was given up.
    pub fn lost(&self) -> bool {
        self.lost
    }
}

/// Wait for `write`, but no longer than `grace` once `stop` holds a time.
///
/// Sets `lost` and returns `None` when that time runs out. With `lost` already
/// set, returns `None` without starting `write`.
async fn limited<T>(
    stop: &mut watch::Receiver<Option<Instant>>,
    lost: &mut bool,
    grace: Duration,
    write: impl Future<Output = T>,
) -> Option<T> {
    if *lost {
        return None;
    }
    let expired = async {
        stop.wait_for(Option::is_some).await.ok()?;
        sleep(grace).await;
        Some(())
    };
    tokio::select! {
        // A write that did finish counts, however late this task is polled.
        biased;
        written = write => Some(written),
        Some(()) = expired => {
            *lost = true;
            None
        }
    }
}

/// Wait for `event`, but not past `grace` after the time that `stop` holds.
///
/// Returns `None` when that time runs out. An event that is ready is returned
/// even then.
async fn unless_stopped<T>(
    stop: &mut watch::Receiver<Option<Instant>>,
    grace: Duration,
    event: impl Future<Output = Option<T>>,
) -> Option<T> {
    let expired = async {
        let stopped_at = (*stop.wait_for(Option::is_some).await.ok()?)?;
        sleep_until(stopped_at + grace).await;
        Some(())
    };
    tokio::select! {
        // A slow reader can still have events queued when the time is up. They
        // are part of the run's output, so only an empty queue ends the wait.
        biased;
        event = event => event,
        Some(()) = expired => None,
    }
}

#[cfg(test)]
mod tests {
    use std::future::pending;

    use tokio::sync::mpsc;
    use tokio::time::timeout;

    use super::*;

    /// Far longer than any wait below needs, so that a busy machine cannot
    /// fail a test.
    const GENEROUS: Duration = Duration::from_secs(60);

    #[tokio::test]
    async fn a_blocked_write_waits_while_no_stop_has_arrived() {
        let (_stop, mut stopped) = watch::channel(None);
        let mut lost = false;

        let write = limited(&mut stopped, &mut lost, Duration::ZERO, pending::<()>());

        assert!(timeout(Duration::from_millis(200), write).await.is_err());
        assert!(!lost);
    }

    #[tokio::test]
    async fn a_write_blocked_since_the_stop_is_given_up_and_the_next_is_skipped() {
        let (stop, mut stopped) = watch::channel(None);
        let mut lost = false;
        let grace = Duration::from_millis(50);

        let blocked = limited(&mut stopped, &mut lost, grace, pending::<()>());
        let (given_up, stopped_at) = tokio::join!(timeout(GENEROUS, blocked), async {
            let now = Instant::now();
            stop.send(Some(now)).unwrap();
            now
        });
        assert_eq!(given_up, Ok(None));
        assert!(stopped_at.elapsed() >= grace);
        assert!(lost);

        let mut started = false;
        let next = limited(&mut stopped, &mut lost, GENEROUS, async { started = true });
        assert_eq!(next.await, None);
        assert!(!started);
    }

    #[tokio::test]
    async fn a_write_that_finishes_after_the_stop_is_kept() {
        let (_stop, mut stopped) = watch::channel(Some(Instant::now()));
        let mut lost = false;

        let write = limited(&mut stopped, &mut lost, GENEROUS, async {
            sleep(Duration::from_millis(10)).await;
            "written"
        });

        assert_eq!(write.await, Some("written"));
        assert!(!lost);
    }

    #[tokio::test]
    async fn an_event_is_awaited_until_a_stop_is_a_grace_period_old() {
        for (stop, grace) in [(None, Duration::ZERO), (Some(Instant::now()), GENEROUS)] {
            let (_stop, mut stopped) = watch::channel(stop);

            let wait = unless_stopped(&mut stopped, grace, pending::<Option<()>>());

            assert!(timeout(Duration::from_millis(200), wait).await.is_err());
        }
    }

    #[tokio::test]
    async fn the_wait_for_an_event_is_given_up_a_grace_period_after_the_stop() {
        let (_stop, mut stopped) = watch::channel(Some(Instant::now() - GENEROUS));

        let wait = unless_stopped(&mut stopped, GENEROUS, pending::<Option<()>>());

        // Too short for a grace period that starts with the wait.
        assert_eq!(timeout(GENEROUS / 2, wait).await, Ok(None));
    }

    #[tokio::test]
    async fn queued_events_are_all_taken_however_old_the_stop_is() {
        let (_stop, mut stopped) = watch::channel(Some(Instant::now()));
        let (queue, mut events) = mpsc::unbounded_channel();
        // More than tokio lets a task receive before it has to yield.
        let queued = 0..1000;
        for event in queued.clone() {
            queue.send(event).unwrap();
        }

        for event in queued {
            let next = unless_stopped(&mut stopped, Duration::ZERO, events.recv());
            assert_eq!(next.await, Some(event));
        }
        let next = unless_stopped(&mut stopped, Duration::ZERO, events.recv());
        assert_eq!(timeout(GENEROUS, next).await, Ok(None));
    }
}
