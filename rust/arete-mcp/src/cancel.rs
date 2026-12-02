//! Stopping a cancelled tool call, up to its point of no return.
//!
//! A tool call whose request is cancelled (`notifications/cancelled`) is
//! dropped where it waits, as soon as the cancellation is read: the request
//! it has in flight is dropped with it, which closes its connection, and its
//! task ends. No reply is written for it either way.
//!
//! A call that changes something may not be dropped once it has sent the
//! change: a transaction submitted, a sandbox action run, a dev environment
//! changed. Dropped there, the change might still be made while the call's
//! answer, the record of it, is lost; and a dev environment request cut off
//! part way could be left half done. Code that is about to send such a
//! request calls [`point_of_no_return`] first, once nothing is left to
//! wait for but the send itself (a token it needs is minted before). From
//! there the call runs to its end whatever is cancelled, under its own
//! bounds (see [`crate::deadline`]), and only its reply is dropped. A
//! cancellation read before that point still drops the call, so the change
//! is never sent. The same goes for a change to the server's own state that
//! must not be left half made: `subscribe` and `disconnect` mark their point
//! at their first change to a stream connection (see
//! [`crate::connections`]).
//!
//! The point is marked on the call's task: [`unless_cancelled`] polls the
//! call, and before each poll looks for the cancellation, so a call that
//! marks its point has not been cancelled as far as this task could tell.
//! A cancellation that arrives while the call is being polled is acted on
//! at the next poll, before the call runs on, unless the call marked its
//! point in that poll. Work a call has handed to a task of its own is
//! stopped with it where that can be done, as when the tool's deadline
//! cuts the call off. The stream connection `read_view` opens runs in a
//! task the SDK spawns, which the read aborts when it is dropped
//! ([`crate::oneshot`]); a `connect` dropped before it connects does the
//! same. `describe_sdk` reads its reference on a blocking thread, which
//! cannot be interrupted: a job still queued for one is aborted, one that
//! has started runs to its end, and at most
//! [`crate::server::MAX_RUNNING_DESCRIPTIONS`] such jobs are queued or
//! running at once.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

tokio::task_local! {
    /// Whether the call being polled has passed its point of no return.
    static PAST_POINT_OF_NO_RETURN: Arc<AtomicBool>;
}

/// Mark the call being run as past its point of no return: a cancellation
/// read after this no longer drops it; see the module docs. Called just
/// before a request that changes something is sent. Outside a call run by
/// [`unless_cancelled`] (as from the CLI) it does nothing.
pub(crate) fn point_of_no_return() {
    let _ = PAST_POINT_OF_NO_RETURN.try_with(|past| past.store(true, Ordering::SeqCst));
}

/// `call`, or `None` once `cancelled` completes while the call has not
/// passed its point of no return; then the call is dropped at once. Past
/// that point the call is run to its end, and its output returned.
pub(crate) async fn unless_cancelled<T>(
    cancelled: impl Future<Output = ()>,
    call: impl Future<Output = T>,
) -> Option<T> {
    let past = Arc::new(AtomicBool::new(false));
    let call = PAST_POINT_OF_NO_RETURN.scope(Arc::clone(&past), call);
    tokio::select! {
        // The cancellation is looked for before each poll of the call.
        biased;
        () = async {
            cancelled.await;
            if past.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
        } => None,
        output = call => Some(output),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use tokio::sync::{watch, Notify};

    use super::*;

    /// Counts the calls dropped before they finished.
    struct Dropped(Arc<AtomicUsize>, bool);

    impl Drop for Dropped {
        fn drop(&mut self) {
            if !self.1 {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    /// A call that waits for `go` to reach step 1, then marks its point of
    /// no return if `commit`, waits for step 2 and answers `done`; counted
    /// in `dropped` if it is dropped before that.
    async fn call(
        dropped: Arc<AtomicUsize>,
        mut go: watch::Receiver<u32>,
        commit: bool,
        started: Arc<Notify>,
    ) -> &'static str {
        let mut guard = Dropped(dropped, false);
        started.notify_one();
        let _ = go.wait_for(|step| *step >= 1).await;
        if commit {
            point_of_no_return();
        }
        let _ = go.wait_for(|step| *step >= 2).await;
        guard.1 = true;
        "done"
    }

    /// Run [`call`], cancelled at step `cancel_at` (0: before it reaches
    /// its point of no return), and then let it finish: what it answered,
    /// and how many times it was dropped part way.
    async fn run(commit: bool, cancel_at: u32) -> (Option<&'static str>, usize) {
        let dropped = Arc::new(AtomicUsize::new(0));
        let (go, gone) = watch::channel(0);
        let cancel = Arc::new(Notify::new());
        let started = Arc::new(Notify::new());
        let task = tokio::spawn({
            let cancel = Arc::clone(&cancel);
            let call = call(Arc::clone(&dropped), gone, commit, Arc::clone(&started));
            async move { unless_cancelled(cancel.notified(), call).await }
        });
        started.notified().await;
        if cancel_at >= 1 {
            go.send_replace(1);
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        cancel.notify_one();
        tokio::time::sleep(Duration::from_millis(20)).await;
        go.send_replace(2);
        let output = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the call ends")
            .unwrap();
        (output, dropped.load(Ordering::SeqCst))
    }

    #[tokio::test]
    async fn a_call_cancelled_before_its_point_of_no_return_is_dropped() {
        // Cancelled while it waits, before it gets to its point.
        assert_eq!(run(true, 0).await, (None, 1));
        // A call that never marks one is dropped wherever it waits.
        assert_eq!(run(false, 0).await, (None, 1));
        assert_eq!(run(false, 1).await, (None, 1));
    }

    #[tokio::test]
    async fn a_call_cancelled_past_its_point_of_no_return_runs_to_its_end() {
        assert_eq!(run(true, 1).await, (Some("done"), 0));
    }

    #[tokio::test]
    async fn a_call_that_is_not_cancelled_answers() {
        let output = unless_cancelled(std::future::pending(), async { 7 }).await;
        assert_eq!(output, Some(7));
    }

    #[test]
    fn the_point_of_no_return_outside_a_call_does_nothing() {
        point_of_no_return();
    }
}
